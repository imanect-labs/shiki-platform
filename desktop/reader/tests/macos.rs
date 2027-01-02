//! 本物の AX で読む。許可の無い機械では、`Error::PermissionRequired` になることだけを確かめる。
#![cfg(target_os = "macos")]
#![allow(unsafe_code, clippy::unwrap_used, clippy::panic)]

use std::process::Command;
use std::time::{Duration, Instant};

use objc2_application_services::AXIsProcessTrusted;
use shiki_desktop_reader::{
    Blocklist, Depth, Error, Kind, Limits, Options, Reader, Update, Window,
};

#[path = "support/macos.rs"]
mod support;

fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = ready() {
            return found;
        }
        assert!(Instant::now() < end, "待ちきれなかった: {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// 結果を書く場所と、することの段。これがあるときは、許可の無い読み手として動く。
const REPORT: &str = "READER_TEST_REPORT";
const STEP: &str = "READER_TEST_STEP";

#[test]
#[ignore = "次のテストが、別のプロセスとして呼ぶ"]
fn act_without_permission() {
    let Ok(report) = std::env::var(REPORT) else {
        return;
    };
    let result = match std::env::var(STEP).unwrap().as_str() {
        "ask" => format!("{}", unsafe { AXIsProcessTrusted() }),
        _ => {
            let mut reader = Reader::new(Blocklist::default());
            let window = Window::from_window_id(1);
            let read = reader.read(window, &Options::new(Depth::Names)).err();
            format!("{read:?} {:?}", reader.watch(window).err())
        }
    };
    std::fs::write(report, result).unwrap();
}

/// 許可を求める画面が出ているか。
fn asking() -> bool {
    let windows = support::windows_of("universalAccessAuthWarn");
    !windows.unwrap().is_empty()
}

/// CI の機械は、端末から動かしたものに許可を与えている。launchd から直接動かすと、その許可は及ばない。
fn without_permission(step: &str) -> String {
    let label = format!("reader-test-{}-{step}", std::process::id());
    let report = std::env::temp_dir().join(&label);
    let mut submit = Command::new("launchctl");
    submit.args(["submit", "-l", &label, "--", "/usr/bin/env"]);
    submit.arg(format!("{REPORT}={}", report.display()));
    submit.arg(format!("{STEP}={step}"));
    submit.arg(std::env::current_exe().unwrap());
    submit.args(["--exact", "act_without_permission", "--ignored"]);
    assert!(submit.status().unwrap().success());
    let got = wait("許可の無い読み手の結果", || {
        std::fs::read_to_string(&report)
            .ok()
            .filter(|s| !s.is_empty())
    });
    // 許可を求める画面は、OS の別のプロセスが出す。
    std::thread::sleep(Duration::from_secs(3));
    Command::new("launchctl")
        .args(["remove", &label])
        .status()
        .ok();
    got
}

#[test]
fn without_permission_the_reason_is_clear_and_nothing_is_asked() {
    // 許可を確かめる OS の関数だけでも、許可を求めるプロセスは裏で動き出す（macOS 26 で確認）。画面は出さない。
    // それと同じであることを、プロセスの有無ではなく、窓が出ていないことで見る。
    assert_eq!(without_permission("ask"), "false");
    assert!(!asking(), "確かめるだけで画面が出た");
    let read = without_permission("read");
    assert_eq!(read, "Some(PermissionRequired) Some(PermissionRequired)");
    assert!(!asking(), "読んだら画面が出た");
}

#[test]
fn textedit_can_be_read_with_permission() {
    if !unsafe { AXIsProcessTrusted() } {
        println!("この機械には許可が無いので、読む確認はしない");
        return;
    }
    let id = open_document("TITLE-MARK.txt", "BODY-MARK");
    let window = Window::from_window_id(id);
    let options = |depth| Options {
        limits: Limits {
            time: Duration::from_secs(20),
            ..Limits::default()
        },
        ..Options::new(depth)
    };
    let mut reader = Reader::new(Blocklist::default());
    // 開く動きの間は、窓の位置が定まらない。
    let names = wait("窓の用意", || {
        reader.read(window, &options(Depth::Names)).ok()
    });
    assert!(!names.text().contains("MARK"), "{}", names.text());
    assert!(names.elements.iter().any(|e| e.kind == Kind::Button));
    let all = reader.read(window, &options(Depth::Contents)).unwrap();
    assert!(all.text().contains("TITLE-MARK"));
    assert!(all.text().contains("BODY-MARK"));
    let close = names.elements.iter().find(|e| e.name.contains("close"));
    assert!(close.is_some_and(|e| e.actions.press), "{}", names.text());

    // 開いた直後は、OS が窓の飾りを変えることがある。落ち着いて、変化が無くなるまで待つ。
    let since = reader.read(window, &options(Depth::Names)).unwrap();
    let mut latest = since.generation;
    wait("変化の無い読み直し", || {
        let Update::Changes(changes) = reader.changes(latest).unwrap() else {
            panic!("全部が返った");
        };
        latest = changes.generation;
        changes.is_empty().then_some(())
    });
    assert_eq!(reader.check(since.elements[0].id), Err(Error::Stale));
    assert!(!reader.watch(window).unwrap().wait(Duration::ZERO));
}

/// TextEdit で開いた窓の番号。題名で探す。
fn open_document(name: &str, body: &str) -> u32 {
    let file = std::env::temp_dir().join(name);
    std::fs::write(&file, body).unwrap();
    let mut open = Command::new("open");
    open.args(["-a", "TextEdit"]).arg(&file);
    assert!(open.status().unwrap().success());
    let mut reader = Reader::new(Blocklist::default());
    wait(name, || {
        let windows = support::windows_of("TextEdit")?;
        windows.into_iter().map(|(id, _)| id).find(|id| {
            let got = reader.read(Window::from_window_id(*id), &Options::new(Depth::Contents));
            got.is_ok_and(|got| got.title.is_some_and(|title| title.contains(name)))
        })
    })
}

#[test]
fn a_watch_hears_only_its_own_window() {
    if !unsafe { AXIsProcessTrusted() } {
        println!("この機械には許可が無いので、知らせの確認はしない");
        return;
    }
    let watched = open_document("watched.txt", "before");
    open_document("other.txt", "before");
    let reader = Reader::new(Blocklist::default());
    let watch = reader.watch(Window::from_window_id(watched)).unwrap();
    // 窓を開いたことによる知らせが収まるのを待つ。
    while watch.wait(Duration::from_secs(1)) {}
    support::write_text("TextEdit", "other.txt", "changed");
    assert!(
        !watch.wait(Duration::from_secs(3)),
        "ほかの窓の変化で鳴った"
    );
    support::write_text("TextEdit", "watched.txt", "changed");
    assert!(
        watch.wait(Duration::from_secs(10)),
        "見ている窓の変化で鳴らない"
    );
}

#[test]
fn a_short_read_does_not_shorten_another_reader() {
    use std::sync::atomic::{AtomicBool, Ordering};
    if !unsafe { AXIsProcessTrusted() } {
        println!("この機械には許可が無いので、並行して読む確認はしない");
        return;
    }
    let window = Window::from_window_id(open_document("parallel.txt", "before"));
    let options = |time| Options {
        limits: Limits {
            time,
            ..Limits::default()
        },
        ..Options::new(Depth::Contents)
    };
    let mut long = Reader::new(Blocklist::default());
    let mut last = None;
    wait("窓が落ち着く", || {
        let got = long.read(window, &options(Duration::from_secs(20))).ok()?;
        let same = last.as_ref().is_some_and(|last| got.same_content(last));
        last = Some(got);
        same.then_some(())
    });

    // 相手をときどき止めて、答えが返るまでを、短い読み取りの締め切りよりずっと長くする。
    let pid = support::owner_pid("TextEdit").unwrap().to_string();
    let signal = |name: &str| Command::new("kill").args([name, &pid]).status().unwrap();
    let done = AtomicBool::new(false);
    let results: Vec<_> = std::thread::scope(|scope| {
        scope.spawn(|| {
            // 結果は問わない。見捨てたスレッドの上限に当たったときは、少し待つ。
            let mut short = Reader::new(Blocklist::default());
            while !done.load(Ordering::Relaxed) {
                if short.read(window, &options(Duration::from_millis(30))) == Err(Error::Busy) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                signal("-STOP");
                std::thread::sleep(Duration::from_millis(150));
                signal("-CONT");
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let results = (0..12)
            .map(|_| long.read(window, &options(Duration::from_secs(20))))
            .collect();
        done.store(true, Ordering::Relaxed);
        results
    });
    for got in results {
        let got = got.unwrap();
        assert!(!got.incomplete.any(), "{got:?}");
    }
}
