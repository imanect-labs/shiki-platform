//! 公開の口と、読む仕事をするスレッド。
//!
//! 相手のアプリが応答しないと、OS の呼び出しは戻ってこないことがある。読む仕事は専用のスレッドに任せ、
//! 呼ぶ側は上限の時間で必ず戻る。戻らないスレッドは見捨てて（OS の呼び出しが終わりしだい自分で終わる）、
//! 次からは新しいスレッドを使う。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::diff::{compare, Changes, Update};
use crate::os::{Backend, Native};
use crate::stuck::{self, Ticket};
use crate::tree::{element, fingerprint, Finished, Picked, Queue, StepError, Tree};
use crate::{Blocklist, Depth, Element, Error, RefId, Snapshot, Window};

/// 世代はプロセスで 1 つの続き番号にする。別の `Reader` の番号を渡されても、必ず古いと分かる。
static GENERATION: AtomicU32 = AtomicU32::new(1);

/// 1 回に読む量の上限。超えた分は切り、`Snapshot::incomplete` に理由を立てる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub elements: usize,
    /// `Snapshot::text` の文字数。題名の行も含む。「途中まで」の行（7 字）だけは、これより短くても出す。
    pub chars: usize,
    pub depth: usize,
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            elements: 500,
            chars: 12_000,
            depth: 64,
            time: Duration::from_secs(1),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub depth: Depth,
    pub limits: Limits,
}

impl Options {
    #[must_use]
    pub fn new(depth: Depth) -> Self {
        Self {
            depth,
            limits: Limits::default(),
        }
    }
}

/// 部品を読む口。番号が使えるのは、最後に読んだ 1 つの窓の、最後の世代だけ。
pub struct Reader {
    core: Core<Native>,
}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader").finish_non_exhaustive()
    }
}

impl Reader {
    /// OS の読み取りの準備（数十ミリ秒かかる）を裏で始めておく。
    #[must_use]
    pub fn new(blocklist: Blocklist) -> Self {
        Self {
            core: Core::new(blocklist),
        }
    }

    pub(crate) fn blocklist(&self) -> &Blocklist {
        &self.core.blocklist
    }

    /// 窓の中の部品を読む。前の世代の番号は使えなくなる。
    ///
    /// # Errors
    /// 読まない相手・閉じた窓・許可が無いなど。上限に達しただけなら、エラーにせず読めた分を返す。
    pub fn read(&mut self, window: Window, options: &Options) -> Result<Snapshot, Error> {
        self.core.read(window, *options)
    }

    /// 前に読んだ窓を同じ条件で読み直し、`since` の世代から変わった所だけを返す。
    ///
    /// # Errors
    /// `since` が最後に読んだ世代でなければ `Error::Stale`。ほかは `read` と同じ。
    pub fn changes(&mut self, since: u32) -> Result<Update, Error> {
        self.core.changes(since)
    }

    /// 番号の部品がまだあるかを確かめ、今の状態と位置を返す。
    ///
    /// # Errors
    /// 番号が古い、部品が消えた・見えなくなった・別の物に変わったなら `Error::Stale`。
    pub fn check(&mut self, id: RefId) -> Result<Element, Error> {
        self.core.check(id)
    }
}

enum Job {
    Read {
        window: Window,
        options: Options,
        blocked: Blocklist,
        generation: u32,
        turn: Turn,
        reply: Sender<Result<Snapshot, Error>>,
    },
    Changes {
        since: u32,
        generation: u32,
        turn: Turn,
        reply: Sender<Result<Update, Error>>,
    },
    Check {
        id: RefId,
        reply: Sender<Result<Element, Error>>,
    },
}

/// 1 回の読み取り。読めた分は `tree` にためるので、呼ぶ側は時間切れのときにそこから取り出せる。
#[derive(Clone)]
struct Turn {
    tree: Arc<Mutex<Tree>>,
    deadline: Instant,
}

impl Turn {
    /// 片付けの時間を残すため、読む側の締め切りは少し早くする。
    fn new(time: Duration) -> Self {
        Self {
            tree: Arc::default(),
            deadline: Instant::now() + time.mul_f32(0.9),
        }
    }

    fn take(&self) -> Tree {
        let mut tree = self.tree.lock().unwrap_or_else(PoisonError::into_inner);
        // 読む側がまだ動いていても、空になった木の古い場所に足させない。
        std::mem::replace(&mut *tree, Tree::closed())
    }
}

struct Worker {
    jobs: Sender<Job>,
    ticket: Ticket,
}

struct Core<B: Backend> {
    blocklist: Blocklist,
    worker: Option<Worker>,
    /// 最後に読んだときの条件（`changes` と `check` が使う）。
    options: Options,
    backend: std::marker::PhantomData<fn() -> B>,
}

impl<B: Backend> Core<B> {
    fn new(blocklist: Blocklist) -> Self {
        Self {
            blocklist,
            // 始められなくても、読むときにもう一度試して、そこでエラーを返す。
            worker: start::<B>().ok(),
            options: Options::new(Depth::Names),
            backend: std::marker::PhantomData,
        }
    }

    fn read(&mut self, window: Window, options: Options) -> Result<Snapshot, Error> {
        self.options = options;
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        let began = Instant::now();
        let turn = Turn::new(options.limits.time);
        let (reply, result) = channel();
        self.send(Job::Read {
            window,
            options,
            blocked: self.blocklist.clone(),
            generation,
            turn: turn.clone(),
            reply,
        })?;
        match self.wait(&result, began) {
            Err(Error::NotResponding) => self.partial(&turn, generation),
            other => other,
        }
    }

    fn changes(&mut self, since: u32) -> Result<Update, Error> {
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        let began = Instant::now();
        let turn = Turn::new(self.options.limits.time);
        let (reply, result) = channel();
        self.send(Job::Changes {
            since,
            generation,
            turn: turn.clone(),
            reply,
        })?;
        match self.wait(&result, began) {
            Err(Error::NotResponding) => self.partial(&turn, generation).map(Update::Full),
            other => other,
        }
    }

    fn check(&mut self, id: RefId) -> Result<Element, Error> {
        let began = Instant::now();
        let (reply, result) = channel();
        self.send(Job::Check { id, reply })?;
        self.wait(&result, began)
    }

    fn send(&mut self, job: Job) -> Result<(), Error> {
        let worker = match self.worker.take() {
            Some(worker) => worker,
            None => start::<B>()?,
        };
        // 受け手がいないのは、読む側が落ちたときだけ。次は新しいスレッドで始める。
        worker.jobs.send(job).map_err(|_| Error::Os(0))?;
        self.worker = Some(worker);
        Ok(())
    }

    /// 上限の時間まで待つ。戻らなければ、そのスレッドを見捨てて `NotResponding` を返す。
    fn wait<T>(&mut self, result: &Receiver<Result<T, Error>>, began: Instant) -> Result<T, Error> {
        let left = self.options.limits.time.saturating_sub(began.elapsed());
        match result.recv_timeout(left) {
            Ok(result) => result,
            Err(RecvTimeoutError::Disconnected) => {
                self.worker = None;
                Err(Error::Os(0))
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(worker) = self.worker.take() {
                    worker.ticket.abandon();
                }
                Err(Error::NotResponding)
            }
        }
    }

    /// 時間切れのときに、読めていた分を返す。
    fn partial(&self, turn: &Turn, generation: u32) -> Result<Snapshot, Error> {
        let mut tree = turn.take();
        if tree.is_empty() {
            return Err(Error::NotResponding);
        }
        tree.incomplete.time = true;
        let Options { depth, limits } = self.options;
        let done = tree.finish(depth, &limits, last(generation, &limits, 0));
        Ok(done.snapshot(generation, depth))
    }
}

/// この読み取りで振るかもしれない、いちばん長い番号。
fn last(generation: u32, limits: &Limits, used: u32) -> RefId {
    RefId {
        generation,
        index: used.saturating_add(u32::try_from(limits.elements).unwrap_or(u32::MAX)),
    }
}

fn start<B: Backend>() -> Result<Worker, Error> {
    let (ticket, alive) = stuck::enter()?;
    let (jobs, inbox) = channel();
    std::thread::Builder::new()
        .name("ui-reader".into())
        .spawn(move || {
            let _alive = alive;
            work::<B>(&inbox);
        })
        .map_err(|e| Error::Os(e.raw_os_error().unwrap_or(0)))?;
    Ok(Worker { jobs, ticket })
}

/// 最後に読んだ結果と、部品ごとの OS の取っ手。
struct Current<H> {
    window: Window,
    options: Options,
    blocked: Blocklist,
    generation: u32,
    done: Finished,
    handles: Vec<Option<H>>,
    next_index: u32,
}

fn work<B: Backend>(inbox: &Receiver<Job>) {
    let mut backend = B::new();
    let mut current: Option<Current<B::Handle>> = None;
    // 返事の受け手がいなくなっていたら（見捨てられた後）、送れなくてよい。次の `recv` で終わる。
    loop {
        let job = match inbox.try_recv() {
            Ok(job) => job,
            Err(TryRecvError::Empty) if backend.as_mut().is_ok_and(B::idle) => continue,
            _ => match inbox.recv() {
                Ok(job) => job,
                Err(_) => return,
            },
        };
        // 許可は、アプリを動かしたまま後から与えられることがある。
        if backend.is_err() {
            backend = B::new();
        }
        let backend = match &mut backend {
            Ok(backend) => backend,
            Err(error) => {
                refuse(&job, *error);
                continue;
            }
        };
        match job {
            Job::Read {
                window,
                options,
                blocked,
                generation,
                turn,
                reply,
            } => {
                current = None;
                let last = last(generation, &options.limits, 0);
                let result = collect(backend, window, options, &blocked, &turn, last);
                let result = result.map(|(done, handles)| {
                    let snapshot = done.snapshot(generation, options.depth);
                    current = Some(Current {
                        window,
                        options,
                        blocked,
                        generation,
                        next_index: next_index(&done.picked),
                        done,
                        handles,
                    });
                    snapshot
                });
                reply.send(result).ok();
            }
            Job::Changes {
                since,
                generation,
                turn,
                reply,
            } => {
                let result = match current.take() {
                    Some(old) if old.generation == since => update(backend, old, generation, &turn)
                        .map(|(update, new)| {
                            current = Some(new);
                            update
                        }),
                    // 古い世代を渡されただけなら、今の世代はそのまま使える。
                    other => {
                        current = other;
                        Err(Error::Stale)
                    }
                };
                reply.send(result).ok();
            }
            Job::Check { id, reply } => {
                let result = current
                    .as_ref()
                    .filter(|current| current.generation == id.generation)
                    .ok_or(Error::Stale)
                    .and_then(|current| look_again(backend, current, id));
                reply.send(result).ok();
            }
        }
    }
}

fn refuse(job: &Job, error: Error) {
    match job {
        Job::Read { reply, .. } => drop(reply.send(Err(error))),
        Job::Changes { reply, .. } => drop(reply.send(Err(error))),
        Job::Check { reply, .. } => drop(reply.send(Err(error))),
    }
}

fn next_index(picked: &[Picked]) -> u32 {
    let last = picked.iter().map(|p| p.element.id.index).max();
    last.unwrap_or(0).saturating_add(1)
}

/// 木に足した順の、OS の取っ手。返さなかった部品の分は手放す。
type Handles<B> = Vec<Option<<B as Backend>::Handle>>;

/// 最後まで、または上限まで読む。
fn collect<B: Backend>(
    backend: &mut B,
    window: Window,
    options: Options,
    blocked: &Blocklist,
    turn: &Turn,
    last: RefId,
) -> Result<(Finished, Handles<B>), Error> {
    let Options { depth, limits } = options;
    let (title, root) = backend.open(window, depth, blocked, turn.deadline)?;
    let lock = || turn.tree.lock().unwrap_or_else(PoisonError::into_inner);
    lock().titles.push(title);
    let mut queue = Queue::new(root);
    let mut handles = Vec::new();
    while let Some((at, cursor)) = queue.pop() {
        if Instant::now() >= turn.deadline {
            lock().incomplete.time = true;
            break;
        }
        // OS を呼んでいる間は鍵を持たない（呼ぶ側が時間切れで読めた分を取り出せるように）。
        match backend.step(cursor, turn.deadline) {
            Ok(batch) => {
                let mut tree = lock();
                if tree.closed {
                    return Err(Error::NotResponding);
                }
                tree.add(at, batch, &mut queue, &mut handles, limits.depth);
                if tree.is_full(depth, &limits) {
                    tree.incomplete.elements = true;
                    break;
                }
            }
            Err(StepError::Gone) if at.is_none() && handles.is_empty() => {
                return Err(Error::WindowClosed);
            }
            // 中が分からないまま残るので、その上のタブの名前は伏せる側に倒れる。
            Err(StepError::Gone) => lock().incomplete.missing = true,
            Err(StepError::TimedOut) if handles.is_empty() => return Err(Error::NotResponding),
            Err(StepError::TimedOut) => {
                lock().incomplete.time = true;
                break;
            }
            Err(StepError::Fatal(error)) => return Err(error),
        }
    }
    // 相手への最後の問い合わせ。固まっても、呼ぶ側が読めた分を取り出せるように、木を取る前に済ませる。
    let title = backend.title();
    let mut tree = turn.take();
    if tree.closed {
        return Err(Error::NotResponding);
    }
    tree.titles.extend(title);
    backend.finished(!tree.incomplete.any());
    let done = tree.finish(depth, &limits, last);
    let mut handles: Vec<_> = handles.into_iter().map(Some).collect();
    let kept = done.picked.iter().map(|p| p.node);
    let kept: std::collections::HashSet<_> = kept.collect();
    for (n, handle) in handles.iter_mut().enumerate() {
        if !kept.contains(&n) {
            *handle = None;
        }
    }
    Ok((done, handles))
}

fn update<B: Backend>(
    backend: &mut B,
    old: Current<B::Handle>,
    generation: u32,
    turn: &Turn,
) -> Result<(Update, Current<B::Handle>), Error> {
    let mut next = old.next_index;
    let last = last(generation, &old.options.limits, next);
    let (mut done, handles) = collect(backend, old.window, old.options, &old.blocked, turn, last)?;
    let partial = old.done.incomplete.any() || done.incomplete.any();
    let update = if partial {
        next = next_index(&done.picked);
        Update::Full(done.snapshot(generation, old.options.depth))
    } else {
        let changes = compare(
            &old.done.picked,
            old.generation,
            &mut done.picked,
            generation,
            &mut next,
        );
        Update::Changes(Changes {
            title: done.title.clone(),
            omitted: done.omitted,
            ..changes
        })
    };
    let new = Current {
        generation,
        done,
        handles,
        next_index: next,
        ..old
    };
    Ok((update, new))
}

fn look_again<B: Backend>(
    backend: &mut B,
    current: &Current<B::Handle>,
    id: RefId,
) -> Result<Element, Error> {
    let picked = current.done.picked.iter().find(|p| p.element.id == id);
    let picked = picked.ok_or(Error::Stale)?;
    let handle = current.handles.get(picked.node).and_then(Option::as_ref);
    let handle = handle.ok_or(Error::Stale)?;
    let depth = current.options.depth;
    match backend.refresh(handle, depth) {
        Ok(raw) if raw.visible && fingerprint(&raw) == picked.fingerprint => {
            Ok(element(&raw, picked.element.withheld, depth, id))
        }
        Ok(_) | Err(StepError::Gone) => Err(Error::Stale),
        Err(StepError::TimedOut) => Err(Error::NotResponding),
        Err(StepError::Fatal(error)) => Err(error),
    }
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
