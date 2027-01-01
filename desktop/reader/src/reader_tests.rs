use super::*;
use crate::tree::tests::raw;
use crate::tree::{Batch, Next, Node, Raw};
use crate::watch::Bell;
use crate::Kind;
use std::sync::atomic::AtomicUsize;

/// 試験用のアプリ。窓の番号で、振る舞いが変わる。
struct Fake {
    window: u64,
}

const FLAT: u64 = 10_000;
const HANGS_LATER: u64 = 1;
const HANGS_AT_ONCE: u64 = 2;
const SLOW: u64 = 3;
const TWO_LISTS: u64 = 4;
const CLOSED: u64 = 5;
const HANGS_INSIDE: u64 = 6;
const HANGS_AT_THE_END: u64 = 7;
/// 1 回だけ、途中で固まるか、隠れる窓。その後はふつうに読める。
const HANGS_ONCE: u64 = 8;
const HIDES_ONCE: u64 = 9;
/// 100 からは、読むたびに 1 つずつ増える窓。
const GROWS: u64 = 100;

/// 固まった相手が、動き出すまでの時間。
const HANG: Duration = Duration::from_secs(3);
/// 上限（0.2 秒）で戻ったと言える時間。混んだ機械では OS が起こすのが 0.1 秒ほど遅れるので余裕を取り、
/// 相手を待ってしまったとき（2.5 秒以上）とは、はっきり離す。
const PROMPT: Duration = Duration::from_secs(1);

static HUNG: AtomicUsize = AtomicUsize::new(0);
static OPENED: AtomicUsize = AtomicUsize::new(0);
static RESUMED: AtomicUsize = AtomicUsize::new(0);
static READS: AtomicUsize = AtomicUsize::new(0);

fn node(n: usize, name: &str) -> Node<usize> {
    let mut raw = raw(Kind::Button, name);
    raw.identity = vec![i32::try_from(n).unwrap()];
    Node {
        parent: None,
        order: n,
        raw,
        handle: n,
    }
}

impl Backend for Fake {
    type Handle = usize;
    type Cursor = usize;

    fn new() -> Result<Self, Error> {
        Ok(Self { window: 0 })
    }

    fn open(
        &mut self,
        window: Window,
        _: Depth,
        _: &Blocklist,
        _: Instant,
    ) -> Result<(String, usize), Error> {
        self.window = window.raw();
        match self.window {
            CLOSED => return Err(Error::WindowClosed),
            HANGS_AT_ONCE => std::thread::sleep(HANG),
            HIDES_ONCE if OPENED.fetch_add(1, Ordering::Relaxed) == 1 => {
                return Err(Error::NotVisible);
            }
            GROWS => drop(READS.fetch_add(1, Ordering::Relaxed)),
            _ => {}
        }
        Ok((String::new(), 0))
    }

    fn title(&mut self) -> Option<String> {
        if self.window == HANGS_AT_THE_END {
            std::thread::sleep(HANG);
        }
        None
    }

    fn step(&mut self, n: usize, _: Instant) -> Result<Batch<usize, usize>, StepError> {
        let mut next = vec![Next::Beside(n + 1)];
        match self.window {
            SLOW => std::thread::sleep(Duration::from_millis(5)),
            HANGS_LATER if n == 3 => std::thread::sleep(HANG),
            HANGS_INSIDE if n == 0 => next = vec![Next::Inside(0, 1)],
            HANGS_INSIDE => {
                std::thread::sleep(Duration::from_millis(400));
                RESUMED.fetch_add(1, Ordering::Relaxed);
                next.clear();
            }
            HANGS_AT_THE_END | HIDES_ONCE => next.clear(),
            HANGS_ONCE if n == 1 => {
                if HUNG.fetch_add(1, Ordering::Relaxed) == 0 {
                    std::thread::sleep(HANG);
                }
                next.clear();
            }
            TWO_LISTS if n == 0 => next.push(Next::Inside(0, 1_000_000)),
            GROWS if n >= READS.load(Ordering::Relaxed) => next.clear(),
            _ => {}
        }
        Ok(Batch {
            nodes: vec![node(n, &format!("b{n}"))],
            next,
            late: false,
            missing: false,
        })
    }

    fn refresh(&mut self, n: &usize, _: Depth) -> Result<Raw, StepError> {
        match n {
            0 => Ok(node(0, "b0").raw),
            1 => Ok(node(1, "other").raw),
            _ => Err(StepError::Gone),
        }
    }

    fn watch(
        _: Window,
        _: &Blocklist,
        bell: &Arc<Bell>,
        ready: &Sender<Result<(), Error>>,
        stop: &Receiver<()>,
    ) {
        ready.send(Ok(())).unwrap();
        bell.ring();
        stop.recv().ok();
    }
}

fn options(time: u64) -> Options {
    Options {
        limits: Limits {
            time: Duration::from_millis(time),
            ..Limits::default()
        },
        ..Options::new(Depth::Names)
    }
}

/// 固まる試験が同時に走ると、見捨ててよいスレッドの数に当たる。そのときは空くのを待つ。
fn when_free<T>(mut run: impl FnMut() -> Result<T, Error>) -> Result<T, Error> {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        match run() {
            Err(Error::Busy) if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(50));
            }
            other => return other,
        }
    }
}

fn read(core: &mut Core<Fake>, window: u64, time: u64) -> (Result<Snapshot, Error>, Duration) {
    let mut took = Duration::ZERO;
    let result = when_free(|| {
        let began = Instant::now();
        let result = core.read(Window::fake(window), options(time));
        took = began.elapsed();
        result
    });
    (result, took)
}

#[test]
fn a_huge_window_stops_at_the_limit() {
    let mut core = Core::<Fake>::new(Blocklist::default());
    let (got, _) = read(&mut core, FLAT, 5_000);
    let got = got.unwrap();
    assert_eq!(got.elements.len(), 500);
    assert!(got.incomplete.elements && !got.incomplete.time);
}

#[test]
fn a_slow_app_gives_what_was_read_in_time() {
    let mut core = Core::<Fake>::new(Blocklist::default());
    let (got, took) = read(&mut core, SLOW, 200);
    let got = got.unwrap();
    assert!(got.incomplete.time && !got.elements.is_empty());
    assert!(took < PROMPT, "{took:?}");
}

#[test]
fn an_app_that_stops_answering_does_not_hold_the_caller() {
    let mut core = Core::<Fake>::new(Blocklist::default());
    let (got, took) = read(&mut core, HANGS_LATER, 200);
    let got = got.unwrap();
    assert!(took < PROMPT, "{took:?}");
    assert_eq!(got.elements.len(), 3);
    assert!(got.incomplete.time);
    // 見捨てたスレッドの番号は、確かめようがないので古い扱いにする。
    assert_eq!(core.check(got.elements[0].id), Err(Error::Stale));

    let (got, took) = read(&mut core, HANGS_AT_ONCE, 200);
    assert_eq!(got, Err(Error::NotResponding));
    assert!(took < PROMPT, "{took:?}");
    // 次の窓は、すぐに読める。
    assert!(read(&mut core, FLAT, 5_000).0.is_ok());
}

#[test]
fn an_app_that_answers_too_late_does_not_break_the_abandoned_thread() {
    static PANICS: AtomicUsize = AtomicUsize::new(0);
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name() == Some("ui-reader") {
            PANICS.fetch_add(1, Ordering::Relaxed);
        }
        before(info);
    }));
    let mut core = Core::<Fake>::new(Blocklist::default());
    let got = read(&mut core, HANGS_INSIDE, 200).0.unwrap();
    assert!(got.incomplete.time);
    while RESUMED.load(Ordering::Relaxed) == 0 {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(PANICS.load(Ordering::Relaxed), 0);
}

#[test]
fn an_app_that_stops_at_the_last_question_still_gives_what_was_read() {
    let mut core = Core::<Fake>::new(Blocklist::default());
    let (got, took) = read(&mut core, HANGS_AT_THE_END, 200);
    let got = got.unwrap();
    assert!(took < PROMPT, "{took:?}");
    assert_eq!(got.elements.len(), 1);
    assert!(got.incomplete.time);
}

#[test]
fn a_generation_cut_by_the_time_limit_can_be_continued() {
    let mut core = Core::<Fake>::new(Blocklist::default());
    let cut = read(&mut core, HANGS_ONCE, 200).0.unwrap();
    assert!(cut.incomplete.time);
    let Update::Full(full) = when_free(|| core.changes(cut.generation)).unwrap() else {
        panic!("差分が返った");
    };
    assert!(!full.incomplete.any());
    assert_eq!(full.elements.len(), 2);
    // そこからは、ふつうに差分が取れる。前の世代はもう使えない。
    assert!(matches!(
        core.changes(full.generation),
        Ok(Update::Changes(changes)) if changes.is_empty()
    ));
    assert_eq!(core.changes(cut.generation), Err(Error::Stale));
}

#[test]
fn a_passing_failure_keeps_the_last_generation() {
    let mut core = Core::<Fake>::new(Blocklist::default());
    let held = read(&mut core, HIDES_ONCE, 5_000).0.unwrap();
    assert_eq!(core.changes(held.generation), Err(Error::NotVisible));
    assert!(core.check(held.elements[0].id).is_ok());
    assert!(matches!(
        core.changes(held.generation),
        Ok(Update::Changes(changes)) if changes.is_empty()
    ));
}

#[test]
fn a_long_list_does_not_starve_the_other_branch() {
    let mut core = Core::<Fake>::new(Blocklist::default());
    let (got, _) = read(&mut core, TWO_LISTS, 5_000);
    let got = got.unwrap();
    let inner = got.elements.iter().filter(|e| e.name.len() > 6).count();
    assert!((200..=300).contains(&inner), "{inner}");
    // 中の部品は、親のすぐ後ろに並ぶ。
    assert_eq!(got.elements[0].name, "b0");
    assert_eq!(got.elements[1].name, "b1000000");
}

#[test]
fn old_or_changed_refs_are_refused() {
    let mut core = Core::<Fake>::new(Blocklist::default());
    let first = read(&mut core, FLAT, 5_000).0.unwrap();
    assert_eq!(core.check(first.elements[0].id).unwrap().name, "b0");
    // 名前が変わった部品と、消えた部品。
    assert_eq!(core.check(first.elements[1].id), Err(Error::Stale));
    assert_eq!(core.check(first.elements[2].id), Err(Error::Stale));

    let second = read(&mut core, FLAT, 5_000).0.unwrap();
    assert_eq!(core.check(first.elements[0].id), Err(Error::Stale));
    assert_eq!(core.changes(first.generation), Err(Error::Stale));
    assert!(core.check(second.elements[0].id).is_ok());

    // 別の口で読んだ番号も、取り違えない。
    let mut other = Core::<Fake>::new(Blocklist::default());
    read(&mut other, FLAT, 5_000).0.unwrap();
    assert_eq!(other.check(second.elements[0].id), Err(Error::Stale));
}

#[test]
fn changes_apply_on_top_of_the_last_read() {
    let mut core = Core::<Fake>::new(Blocklist::default());
    let mut held = read(&mut core, GROWS, 5_000).0.unwrap();
    for _ in 0..3 {
        let Update::Changes(changes) = core.changes(held.generation).unwrap() else {
            panic!("全部が返った");
        };
        assert_eq!(changes.added.len(), 1);
        assert!(changes.removed.is_empty() && changes.changed.is_empty());
        held.apply(&changes).unwrap();
        assert!(core.check(held.elements[0].id).is_ok());
    }
    // 途中までしか読めていないときは、全部を返す。
    let cut = read(&mut core, FLAT, 5_000).0.unwrap();
    assert!(matches!(core.changes(cut.generation), Ok(Update::Full(_))));
}

#[test]
fn a_closed_window_is_an_error() {
    let mut core = Core::<Fake>::new(Blocklist::default());
    assert_eq!(read(&mut core, CLOSED, 100).0, Err(Error::WindowClosed));
}

#[test]
fn a_watch_tells_only_that_something_changed() {
    let watch = crate::Watch::start::<Fake>(Window::fake(0), Blocklist::default()).unwrap();
    assert!(watch.wait(Duration::from_secs(5)));
    assert!(!watch.wait(Duration::from_millis(1)));
}
