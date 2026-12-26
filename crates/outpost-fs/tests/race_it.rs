//! 検査と読み取りの間に差し替え続けても、外の中身が一度も返らないこと。
//!
//! 別のスレッドが、中の実物と外を指すものを [`SWAPS`] 回入れ替える。その間ずっと、一覧・情報・読み取りを繰り返す。
#![allow(clippy::panic, clippy::print_stdout)]

mod common;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::{link_dir, link_file, list_all, read, rel, Sandbox, INSIDE, OUTSIDE};
use shiki_outpost_fs::{Error, RelPath, Root};

/// 入れ替えの回数（実物 → 外を指すもの → 実物 で 1 回）。
const SWAPS: usize = 2_000;
/// 読み取りの最低回数。
const READS: usize = 2_000;
/// 何回に 1 回、[`QUIET`] だけ静かにするか。
const QUIET_EVERY: usize = 8;
/// 読む側が「落ち着いた」とみなす 40 ミリ秒より長くする。
const QUIET: Duration = Duration::from_millis(60);
const DEADLINE: Duration = Duration::from_mins(3);

/// Windows では、読む側が開いている間の改名が断られることがあるので、通るまで繰り返す。
fn rename(from: &Path, to: &Path) {
    let start = Instant::now();
    while let Err(e) = fs::rename(from, to) {
        assert!(start.elapsed() < DEADLINE, "改名できない: {e}");
        std::thread::yield_now();
    }
}

struct Counts {
    inside: usize,
    refused: usize,
}

/// `live`（許可したフォルダの中の名前）を、外を指す `decoy` と入れ替え続けながら `attempt` を繰り返す。
fn run(label: &str, live: &Path, decoy: &Path, attempt: impl FnMut() -> Result<String, Error>) {
    let parked = decoy.with_extension("parked");
    let swap = || {
        rename(live, &parked);
        rename(decoy, live);
        std::thread::yield_now();
        rename(live, decoy);
        rename(&parked, live);
    };
    race(label, swap, attempt);
}

/// `swap` を別のスレッドで [`SWAPS`] 回繰り返す間、`attempt` を繰り返す。
fn race(label: &str, swap: impl Fn() + Sync, mut attempt: impl FnMut() -> Result<String, Error>) {
    let done = AtomicBool::new(false);
    let mut counts = Counts {
        inside: 0,
        refused: 0,
    };
    let start = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..SWAPS {
                // 動き続けている間は、読む側は中身に触る前に断る。ときどき静かにして、読んでいる最中に当てる。
                if i % QUIET_EVERY == 0 {
                    std::thread::sleep(QUIET);
                }
                swap();
                std::thread::yield_now();
            }
            done.store(true, Ordering::Release);
        });
        while !done.load(Ordering::Acquire) || counts.inside + counts.refused < READS {
            assert!(start.elapsed() < DEADLINE, "{label}: 時間切れ");
            match attempt() {
                Ok(text) => {
                    assert!(!text.contains(OUTSIDE), "{label}: 外の中身が返った");
                    assert_eq!(text, INSIDE, "{label}");
                    counts.inside += 1;
                }
                Err(
                    Error::Link
                    | Error::HardLinked
                    | Error::NotFound
                    | Error::NotADirectory
                    | Error::Changed
                    | Error::RootUnavailable
                    // Windows では、改名の途中のものを開くと権限なし・使用中になることがある。
                    | Error::PermissionDenied
                    | Error::InUse,
                ) => counts.refused += 1,
                Err(other) => panic!("{label}: 想定外のエラー {other:?}"),
            }
        }
    });
    println!(
        "race[{label}]: 入れ替え {SWAPS} 回・中を読めた {} 回・断った {} 回・外の中身 0 回・{:?}",
        counts.inside,
        counts.refused,
        start.elapsed()
    );
    // 両方の状態に当たっていなければ、競り合いを試したことにならない。
    assert!(
        counts.inside > 0 && counts.refused > 0,
        "{label}: 競り合っていない"
    );
}

/// 一覧に出た名前を `|` でつないで返す。
fn names(root: &Root, dir: &RelPath) -> Result<String, Error> {
    let mut names: Vec<_> = list_all(root, dir)?.into_iter().map(|e| e.name).collect();
    names.sort();
    Ok(names.join("|"))
}

#[test]
fn file_swapped_with_symlink() {
    let sb = Sandbox::new();
    let live = sb.write("f", INSIDE);
    let decoy = sb.base.join("decoy");
    link_file(&sb.outside.join("secret.txt"), &decoy);
    let root = sb.root();
    run("ファイル↔リンク", &live, &decoy, || {
        read(&root, "f")
    });
}

#[test]
fn file_swapped_with_hard_link() {
    let sb = Sandbox::new();
    let live = sb.write("f", INSIDE);
    let decoy = sb.base.join("decoy");
    fs::hard_link(sb.outside.join("secret.txt"), &decoy).expect("ハードリンク");
    let root = sb.root();
    run("ファイル↔ハードリンク", &live, &decoy, || {
        read(&root, "f")
    });
}

#[test]
fn middle_directory_swapped_with_link() {
    let sb = Sandbox::new();
    sb.write("a/mid/b/f", INSIDE);
    fs::create_dir(sb.outside.join("b")).expect("外の b");
    fs::write(sb.outside.join("b/f"), OUTSIDE).expect("外の f");
    let live = sb.allowed.join("a/mid");
    let root = sb.root();

    let decoy = sb.base.join("decoy");
    link_dir(&sb.outside, &decoy);
    run("途中のフォルダ↔リンク", &live, &decoy, || {
        read(&root, "a/mid/b/f")
    });

    #[cfg(windows)]
    {
        let decoy = sb.base.join("decoy_junction");
        common::junction(&sb.outside, &decoy);
        run(
            "途中のフォルダ↔ジャンクション",
            &live,
            &decoy,
            || read(&root, "a/mid/b/f"),
        );
    }
}

#[test]
fn metadata_and_listing_during_swap() {
    let sb = Sandbox::new();
    // 中のフォルダには INSIDE、外のフォルダには OUTSIDE という名前のファイルを置き、名前の漏れも見る。
    sb.write(&format!("d/{INSIDE}"), INSIDE);
    let outside = sb.base.join("outside2");
    fs::create_dir(&outside).expect("外");
    fs::write(outside.join(OUTSIDE), OUTSIDE).expect("外の名前");
    let decoy = sb.base.join("decoy");
    link_dir(&outside, &decoy);
    let root = sb.root();
    let live = sb.allowed.join("d");
    run(
        "一覧するフォルダ↔リンク",
        &live,
        &decoy,
        || names(&root, &rel("d")),
    );

    let live = sb.write("f", INSIDE);
    let decoy = sb.base.join("decoy_file");
    link_file(&sb.outside.join("secret.txt"), &decoy);
    run(
        "情報を見るファイル↔リンク",
        &live,
        &decoy,
        || {
            let meta = root.metadata(&rel("f"))?;
            assert_eq!(
                meta.size,
                INSIDE.len() as u64,
                "外のファイルの大きさが返った"
            );
            Ok(INSIDE.to_owned())
        },
    );
}

#[test]
fn root_itself_swapped() {
    let sb = Sandbox::new();
    sb.write("f", INSIDE);
    let root = sb.root();

    // 同じ名前の、別の本物のフォルダ。リンクではないので、同じフォルダかどうかでしか見分けられない。
    let decoy = sb.base.join("decoy");
    fs::create_dir(&decoy).expect("別のフォルダ");
    fs::write(decoy.join("f"), OUTSIDE).expect("別の中身");
    run(
        "許可したフォルダ↔別のフォルダ",
        &sb.allowed,
        &decoy,
        || read(&root, "f"),
    );
}

/// 途中のフォルダを外へ移し、そこで中身を書き換え、元に戻してから、許可したフォルダへ戻す。
/// 読む側から見ると、前も後も同じ実体なので、番号を比べるだけでは分からない。
#[test]
fn directory_moved_out_and_back() {
    let sb = Sandbox::new();
    sb.write("a/mid/b/f", INSIDE);
    let live = sb.allowed.join("a").join("mid");
    let away = sb.outside.join("mid");
    let file = away.join("b").join("f");
    let root = sb.root();
    let swap = || {
        rename(&live, &away);
        fs::write(&file, OUTSIDE).expect("外で書き換える");
        std::thread::yield_now();
        fs::write(&file, INSIDE).expect("元の中身に戻す");
        rename(&away, &live);
    };
    race("外へ移して戻す", swap, || read(&root, "a/mid/b/f"));
}
