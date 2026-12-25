//! コンパイルを、資源の上限を付けた使い捨ての子プロセスで行う（script.md §3・PIT-35）。
//!
//! script のソースは利用者が書くので、敵対的な入力として扱う。解析に使う資源を呼び出し側（shiki-server）から切り離し、
//! プロセスの境界で上限を掛ける（CSV の隔離ランナー〔PIT-39〕と同じ考え）。
//!
//! - 子は**同じ実行ファイル**を [`WORKER_ARG`] 付きで起動したもの（配置するバイナリは増えない）。[`isolate_compiles`] を
//!   `main` の最初に呼んだプロセスだけが子を使い、呼ばないプロセス（テスト・fuzz）は同じプロセスの中でコンパイルする。
//! - 1 回の呼び出し = 1 プロセス。環境変数（資格情報を含む）は渡さない。子は入力を読む前に CPU 時間・メモリの上限を自分に
//!   付ける。親は出力の大きさと経過時間を見張り、超えたら kill する。
//! - 受け渡しは stdin に JSON の配列（ソース）、stdout に 1 件 1 行の JSON（結果）。1 件終わるごとに書くので、途中で
//!   落ちても、どの script で落ちたかが分かる。

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::compile::{compile_in_process, CompileError, CompiledScript, SWC_VERSION};

/// コンパイルの子プロセスとして起動する引数（実行ファイルの第 1 引数）。
pub const WORKER_ARG: &str = "--script-compile-worker";

/// 子の CPU 時間の上限（秒）。普通の script は数ミリ秒、IR の大きさの上限いっぱいでも 0.1 秒ほどで終わる。経過時間ではなく CPU 時間で切るので、ホストが
/// 混んでいるだけの script を「複雑すぎる」と断らない。
const CPU_LIMIT_SECS: u64 = 1;
/// 子が確保できるメモリの上限（実行ファイルの対応付けは数えない）。ソースの大きさの上限いっぱいの普通の script でも
/// 数十 MiB で足りる。
const MEMORY_BYTES: u64 = 256 * 1024 * 1024;
/// 子のアドレス空間の上限（[`MEMORY_BYTES`] に入らない対応付けの歯止め。実行ファイルの大きさを含む）。
const ADDRESS_SPACE_BYTES: u64 = 1024 * 1024 * 1024;
/// 子がコンパイルに使うスタック。tokio のワーカーの既定より広く取り、これまで通った script を断らない。
const STACK_BYTES: usize = 8 * 1024 * 1024;
/// 親が待つ経過時間の上限（空きを待つ時間を含む）。CPU 時間の上限より先に切れるのは、ホストが混んでいるとき。
const WALL_LIMIT: Duration = Duration::from_secs(10);
/// 親が受け取る出力の上限（1 回の呼び出しの合計）。
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// 空きを待てる呼び出しの数の上限（用途ごと）。待つ間はスレッドを 1 本使うので、ランタイムのスレッド（既定 512 本）を
/// 使い切らせない。超えたら待たずに断る。
const MAX_WAITING: usize = 64;

/// 何のためのコンパイルか。空きを分け、保存・検証が混んでも実行を止めない（逆も同じ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// 実行の直前。
    Run,
    /// 保存・公開の前の検証。
    Check,
}

static INSTALLED: OnceLock<CompileWorker> = OnceLock::new();

/// このプロセスのコンパイルを子プロセスへ移す。`main` の最初（スレッドやランタイムを作る前）に 1 回呼ぶ。
///
/// 自分が子として起動されたとき（[`WORKER_ARG`]）は、コンパイルして**プロセスを終える**（戻らない）。
pub fn isolate_compiles() {
    if std::env::args_os().nth(1).is_some_and(|a| a == WORKER_ARG) {
        std::process::exit(i32::from(serve().is_err()));
    }
    // 動いている間に実行ファイルが置き換わっても、同じ版の子を起動する。
    let own = Path::new("/proc/self/exe");
    let program = if own.exists() {
        own.to_path_buf()
    } else {
        // 分からなければ空のまま（起動に失敗して Unavailable になる。同じプロセスの中での解析へは戻さない）。
        std::env::current_exe().unwrap_or_default()
    };
    let _ = INSTALLED.set(CompileWorker::new(program));
}

/// [`isolate_compiles`] 済みのプロセスの起動役。
pub(crate) fn installed() -> Option<&'static CompileWorker> {
    INSTALLED.get()
}

/// 子プロセスの起動役。
#[derive(Debug)]
pub struct CompileWorker {
    program: PathBuf,
    args: Vec<String>,
    wall_limit: Duration,
    run_slots: Slots,
    check_slots: Slots,
}

impl CompileWorker {
    /// `program` は `main` の最初で [`isolate_compiles`] を呼ぶ実行ファイル。
    pub fn new(program: impl Into<PathBuf>) -> Self {
        let cpus = std::thread::available_parallelism().map_or(2, usize::from);
        CompileWorker {
            program: program.into(),
            args: vec![WORKER_ARG.to_string()],
            wall_limit: WALL_LIMIT,
            // 重い script を並べられても、ほかの処理に使う CPU を残す（2 つの用途の合計で CPU の数の半分ほど）。
            run_slots: Slots::new((cpus / 4).max(2)),
            check_slots: Slots::new((cpus / 4).max(2)),
        }
    }

    /// `sources` を順にコンパイルする（1 つの子プロセスで。上限は合計に掛かる）。
    ///
    /// 子が落ちるか上限に達したら、その script の誤り（[`CompileError::TooComplex`]・[`CompileError::Unavailable`]）を
    /// 最後の要素にして打ち切る（結果の数が `sources` より少なくなる）。
    pub fn compile(
        &self,
        purpose: Purpose,
        sources: &[&str],
    ) -> Vec<Result<CompiledScript, CompileError>> {
        if sources.is_empty() {
            return Vec::new();
        }
        // async のハンドラから同期で呼ばれるので、待つ間にランタイムのほかのタスクを止めない。
        let on_runtime = tokio::runtime::Handle::try_current()
            .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
        if on_runtime {
            tokio::task::block_in_place(|| self.run(purpose, sources))
        } else {
            self.run(purpose, sources)
        }
    }

    fn run(&self, purpose: Purpose, sources: &[&str]) -> Vec<Result<CompiledScript, CompileError>> {
        let deadline = Instant::now() + self.wall_limit;
        let slots = match purpose {
            Purpose::Run => &self.run_slots,
            Purpose::Check => &self.check_slots,
        };
        let Some(_slot) = slots.acquire(deadline) else {
            return vec![Err(unavailable("混み合っています"))];
        };
        let ended = match self.spawn_and_read(sources, deadline) {
            Ok(ended) => ended,
            Err(e) => {
                tracing::error!(error = %e, "script のコンパイルの子プロセスを起動できない");
                return vec![Err(unavailable("処理を始められません"))];
            }
        };

        let mut results: Vec<_> = ended
            .output
            .split_inclusive(|b| *b == b'\n')
            .take(sources.len())
            .map_while(|line| serde_json::from_slice::<Reply>(line).ok())
            .map(|reply| {
                reply.map(|compiled_js| CompiledScript {
                    compiled_js,
                    swc_version: SWC_VERSION,
                })
            })
            .collect();
        if results.len() < sources.len() {
            // ソースの中身は残さない（位置と大きさだけ）。
            tracing::warn!(
                index = results.len(), bytes = sources[results.len()].len(),
                status = ?ended.status, timed_out = ended.timed_out, overflowed = ended.overflowed,
                "script のコンパイルを打ち切った"
            );
            results.push(Err(ended.failure()));
        }
        results
    }

    fn spawn_and_read(&self, sources: &[&str], deadline: Instant) -> std::io::Result<Ended> {
        let request = serde_json::to_vec(sources)?;
        let mut child = Command::new(&self.program)
            .args(&self.args)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let watchdog = Watchdog::start(child, deadline)?;

        if let Some(mut stdin) = stdin {
            // 書き切れないのは子が先に落ちたとき。理由は終了の状態で分かる。
            let _ = stdin.write_all(&request);
        }
        let mut output = Vec::new();
        if let Some(stdout) = stdout {
            // 読めた分だけ使う（途中で切れた行は結果として数えない）。
            let _ = stdout
                .take(MAX_OUTPUT_BYTES as u64 + 1)
                .read_to_end(&mut output);
        }
        let (status, timed_out) = watchdog.finish();
        Ok(Ended {
            overflowed: output.len() > MAX_OUTPUT_BYTES,
            output,
            status,
            timed_out,
        })
    }
}

/// 子が 1 件ごとに返す結果（成功なら `compiled_js`）。
type Reply = Result<String, CompileError>;

/// 終わった子の出力と終わり方。
struct Ended {
    output: Vec<u8>,
    status: Option<ExitStatus>,
    timed_out: bool,
    overflowed: bool,
}

impl Ended {
    /// 結果を返さずに終わった script の誤り。
    fn failure(&self) -> CompileError {
        // panic（終了コード 101）は解析器が扱えない入力なので、落ちたときと同じ扱いにする。
        const PANICKED: i32 = 101;
        let died = self
            .status
            .is_some_and(|s| s.signal().is_some() || s.code() == Some(PANICKED));
        if self.timed_out {
            unavailable("時間内に終わりませんでした")
        } else if self.overflowed || died {
            CompileError::TooComplex
        } else {
            unavailable("処理が途中で終わりました")
        }
    }
}

fn unavailable(why: &str) -> CompileError {
    CompileError::Unavailable(why.to_string())
}

/// 期限が来たら子を kill し、終わった子を必ず回収するスレッド。
struct Watchdog {
    finished: mpsc::Sender<()>,
    thread: std::thread::JoinHandle<(Option<ExitStatus>, bool)>,
}

impl Watchdog {
    fn start(child: Child, deadline: Instant) -> std::io::Result<Self> {
        // 出力を読み終えた後も kill する（終わった子には効かず、終わり方も変わらない。出力だけ閉じて走り続ける子を
        // 残さない）。
        let reap = |child: &Mutex<Child>| {
            let mut child = child.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = child.kill();
            child.wait().ok()
        };
        let child = Arc::new(Mutex::new(child));
        let watched = Arc::clone(&child);
        let (finished, wait) = mpsc::channel::<()>();
        let started = std::thread::Builder::new()
            .name("script-compile-watchdog".into())
            .spawn(move || {
                let left = deadline.saturating_duration_since(Instant::now());
                let timed_out = wait.recv_timeout(left) == Err(mpsc::RecvTimeoutError::Timeout);
                (reap(&watched), timed_out)
            });
        match started {
            Ok(thread) => Ok(Watchdog { finished, thread }),
            Err(e) => {
                // 見張れない子は動かさない（回収しないと終わったプロセスが残る）。
                reap(&child);
                Err(e)
            }
        }
    }

    /// 出力を読み終えたことを伝え、終わり方と、期限で切ったかを返す。
    fn finish(self) -> (Option<ExitStatus>, bool) {
        let _ = self.finished.send(());
        self.thread.join().unwrap_or((None, false))
    }
}

/// 同時に動かす子の数の上限。空きは待った順に渡す。
#[derive(Debug)]
struct Slots {
    state: Mutex<SlotState>,
    changed: Condvar,
}

#[derive(Debug)]
struct SlotState {
    free: usize,
    /// 待っている呼び出し（先頭が次）。
    waiting: VecDeque<u64>,
    next_ticket: u64,
}

struct Slot<'a>(&'a Slots);

impl Slots {
    fn new(free: usize) -> Self {
        Slots {
            state: Mutex::new(SlotState {
                free,
                waiting: VecDeque::new(),
                next_ticket: 0,
            }),
            changed: Condvar::new(),
        }
    }

    /// 空きを `deadline` まで待つ。待つ人が多すぎるとき（[`MAX_WAITING`]）は待たない。
    fn acquire(&self, deadline: Instant) -> Option<Slot<'_>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.waiting.len() >= MAX_WAITING {
            return None;
        }
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.waiting.push_back(ticket);
        let left = deadline.saturating_duration_since(Instant::now());
        let (mut state, _) = self
            .changed
            .wait_timeout_while(state, left, |s| {
                s.free == 0 || s.waiting.front() != Some(&ticket)
            })
            .unwrap_or_else(PoisonError::into_inner);
        let ready = state.free > 0 && state.waiting.front() == Some(&ticket);
        state.waiting.retain(|t| *t != ticket);
        if ready {
            state.free -= 1;
        }
        drop(state);
        // 先頭が替わったので、次の人に確かめさせる。
        self.changed.notify_all();
        ready.then_some(Slot(self))
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.free += 1;
        drop(state);
        self.0.changed.notify_all();
    }
}

/// 子の本体: 上限を付け、stdin のソースを順にコンパイルして stdout へ返す。
fn serve() -> std::io::Result<()> {
    limit_resources()?;
    let mut request = Vec::new();
    std::io::stdin().lock().read_to_end(&mut request)?;
    let compiling = std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || compile_each(&request, &mut std::io::stdout().lock()))?;
    match compiling.join() {
        Ok(done) => done,
        // panic は既定の終了コード（101）のまま親へ伝える。
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// 受け取ったソースの配列を順にコンパイルし、1 件終わるごとに 1 行で返す。
fn compile_each(request: &[u8], out: &mut impl Write) -> std::io::Result<()> {
    let sources: Vec<String> = serde_json::from_slice(request)?;
    for source in &sources {
        let reply: Reply = compile_in_process(source).map(|c| c.compiled_js);
        let mut line = serde_json::to_vec(&reply)?;
        line.push(b'\n');
        out.write_all(&line)?;
        out.flush()?;
    }
    Ok(())
}

/// このプロセスに CPU 時間・メモリの上限を付ける（超えると子だけが終わる）。core は残さない。
#[cfg(target_os = "linux")]
fn limit_resources() -> std::io::Result<()> {
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};

    for (resource, wanted) in [
        (Resource::Core, 0),
        (Resource::Cpu, CPU_LIMIT_SECS),
        (Resource::Data, MEMORY_BYTES),
        (Resource::As, ADDRESS_SPACE_BYTES),
    ] {
        // 下げるだけ（すでにもっと低い上限があればそれを使う）。
        let limit = getrlimit(resource)
            .maximum
            .map_or(wanted, |max| max.min(wanted));
        setrlimit(
            resource,
            Rlimit {
                current: Some(limit),
                maximum: Some(limit),
            },
        )?;
    }
    Ok(())
}

/// Linux 以外（開発機）では上限を付けず、親の経過時間の見張りだけにする。
#[cfg(not(target_os = "linux"))]
fn limit_resources() -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[path = "compile_worker_tests.rs"]
mod tests;
