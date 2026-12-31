//! 壊れた・版が違う・途中で落ちた・二重に開いた場合。
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{file, found, manual, put, search, Sources, A, B};
use desktop_index::{Config, DesktopIndex, IndexError, SearchTarget, SourceFile};

const TEXT: SearchTarget = SearchTarget::Text;

/// A と B に 1 ファイルずつ入れて閉じる。A には消した印も残す。
fn build(root: &Path) -> Sources {
    let index = DesktopIndex::open(root, manual()).unwrap();
    let s = Sources::new(&[A, B]);
    put(&index, &s, A, &file("gone.txt", 1, &["消える売上。"]));
    put(&index, &s, A, &file("a.txt", 1, &["東京の売上。"]));
    put(&index, &s, B, &file("b.txt", 1, &["大阪の売上。"]));
    index.commit().unwrap();
    index.remove(A, &common::path("gone.txt")).unwrap();
    index.commit().unwrap();
    s
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| !p.to_string_lossy().ends_with(".lock"))
        .collect();
    out.sort();
    out
}

#[test]
fn any_damaged_file_is_reported_or_harmless() {
    let origin = tempfile::tempdir().unwrap();
    let s = build(origin.path());
    let names: Vec<_> = files(&origin.path().join(A.to_string()))
        .iter()
        .map(|p| p.file_name().unwrap().to_owned())
        .collect();
    assert!(names.len() >= 8, "{names:?}");

    type Damage = (&'static str, fn(&Path));
    let damages: [Damage; 4] = [
        ("消す", |p| fs::remove_file(p).unwrap()),
        ("空にする", |p| fs::write(p, b"").unwrap()),
        ("途中で切る", |p| {
            let b = fs::read(p).unwrap();
            fs::write(p, &b[..b.len() / 2]).unwrap();
        }),
        ("1 バイト変える", |p| {
            let mut b = fs::read(p).unwrap();
            let i = b.len() / 2;
            b[i] ^= 0x55;
            fs::write(p, b).unwrap();
        }),
    ];
    let mut reported = 0;
    for name in &names {
        for (what, damage) in &damages {
            let dir = tempfile::tempdir().unwrap();
            for folder in [A, B] {
                let to = dir.path().join(folder.to_string());
                fs::create_dir(&to).unwrap();
                for f in files(&origin.path().join(folder.to_string())) {
                    fs::copy(&f, to.join(f.file_name().unwrap())).unwrap();
                }
            }
            damage(&dir.path().join(A.to_string()).join(name));
            let index = DesktopIndex::open(dir.path(), manual()).unwrap();
            let out = search(&index, &s, TEXT, "売上");
            let paths: Vec<_> = out.hits.iter().map(|h| h.path.as_str()).collect();
            // 壊れていないフォルダの結果は、いつも返る。
            assert!(paths.contains(&"b.txt"), "{name:?} {what}");
            if let Some((folder, e)) = out.unavailable.first() {
                assert_eq!(*folder, A);
                assert!(e.needs_rebuild(), "{name:?} {what}: {e:?}");
                assert_eq!(index.verify(A).as_ref(), Err(e));
                reported += 1;
                // 勝手に直さない。消して入れ直せば使える。
                assert!(index.put(A, &file("a.txt", 1, &["東京の売上。"])).is_err());
                index.remove_folder(A).unwrap();
                put(&index, &s, A, &file("a.txt", 1, &["東京の売上。"]));
                index.commit().unwrap();
                assert_eq!(found(&index, &s, TEXT, "東京").len(), 1);
            } else {
                assert_eq!(paths.len(), 2, "黙って欠けた: {name:?} {what}");
            }
        }
    }
    assert!(reported >= names.len() * 3, "{reported}");
}

#[test]
fn different_version_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    build(dir.path());
    let format = dir.path().join(A.to_string()).join("format");
    fs::write(format, "shiki-desktop-index 0 segmentation 1\n").unwrap();
    let index = DesktopIndex::open(dir.path(), manual()).unwrap();
    assert_eq!(index.verify(A), Err(IndexError::VersionMismatch(A)));
    // 消し込みは、開けないフォルダがあってもほかを続け、最後に知らせる。
    assert_eq!(index.erase_deleted(), Err(IndexError::VersionMismatch(A)));
    // 定期の仕事も、消した本文が残っているかもしれないことを、消すまで知らせ続ける。
    for _ in 0..2 {
        assert_eq!(index.maintain(), Err(IndexError::VersionMismatch(A)));
    }
    index.remove_folder(A).unwrap();
    assert_eq!(index.maintain(), Ok(()));
    assert_eq!(index.verify(A), Err(IndexError::NotIndexed(A)));
    index.erase_deleted().unwrap();
}

#[test]
fn second_opener_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let first = DesktopIndex::open(dir.path(), manual()).unwrap();
    let second = DesktopIndex::open(dir.path(), manual());
    assert_eq!(second.err(), Some(IndexError::InUse));
    drop(first);
    DesktopIndex::open(dir.path(), manual()).unwrap();
}

/// 閉じている途中（溜めた分を捨て、裏のスレッドを待っている間）は、まだ「使用中」。開けたなら、すぐに書ける。
#[test]
fn root_stays_locked_until_the_writer_is_closed() {
    let dir = tempfile::tempdir().unwrap();
    let text = "売上の話が続く。".repeat(200);
    for round in 0..5 {
        let index = DesktopIndex::open(dir.path(), manual()).unwrap();
        for i in 0..200 {
            let f = file(&format!("{i}.txt"), 1, &[&text]);
            index.put(A, &f).unwrap();
        }
        let closing = std::thread::spawn(move || drop(index));
        let start = Instant::now();
        let reopened = loop {
            match DesktopIndex::open(dir.path(), manual()) {
                Err(IndexError::InUse) if start.elapsed().as_secs() < 60 => {
                    std::thread::yield_now();
                }
                other => break other.unwrap(),
            }
        };
        let written = reopened.put(A, &file("a.txt", 1, &["在庫"]));
        assert!(written.is_ok(), "{round}: {written:?}");
        closing.join().unwrap();
    }
}

/// アプリが子プロセスを起動する一瞬、開いているファイルは子に引き継がれる。それでも、閉じた索引はすぐ開けて書ける。
#[cfg(unix)]
#[test]
fn spawning_processes_does_not_keep_the_index_in_use() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let done = AtomicBool::new(false);
    let failures: Vec<_> = std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    Command::new("true").status().unwrap();
                }
            });
        }
        let run = || {
            let index = DesktopIndex::open(dir.path(), manual())?;
            for i in 0..3 {
                index.put(A, &file("a.txt", i, &["売上"]))?;
                index.commit()?;
            }
            index.erase_deleted()
        };
        let failures = (0..60).filter_map(|_| run().err()).collect();
        done.store(true, Ordering::Relaxed);
        failures
    });
    assert_eq!(failures, []);
}

#[test]
fn unusable_root_is_an_io_error() {
    let dir = tempfile::tempdir().unwrap();
    let not_dir = dir.path().join("file");
    fs::write(&not_dir, b"x").unwrap();
    let e = DesktopIndex::open(&not_dir, manual()).err().unwrap();
    assert!(matches!(e, IndexError::Io { .. }), "{e:?}");
}

/// 索引の無いフォルダからの削除は成功だが、そのついでに書こうとした別のフォルダの失敗は隠さない。
#[cfg(unix)]
#[test]
fn removing_from_a_missing_folder_does_not_hide_other_failures() {
    let dir = tempfile::tempdir().unwrap();
    let index = DesktopIndex::open(dir.path(), manual()).unwrap();
    index.put(B, &file("b.txt", 1, &["売上"])).unwrap();
    fs::rename(dir.path().join(B.to_string()), dir.path().join("away")).unwrap();
    assert!(index.remove(A, &common::path("a.txt")).is_err());
    index.remove(A, &common::path("a.txt")).unwrap();
}

/// 溜めた分を、入れた側ではない操作（検査）が失ったら、次に入れた側へ必ず伝える。
#[cfg(unix)]
#[test]
fn loss_during_other_operations_is_reported_to_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let index = DesktopIndex::open(dir.path(), manual()).unwrap();
    let s = Sources::new(&[A]);
    let folder = dir.path().join(A.to_string());
    for commit_reports in [true, false] {
        put(&index, &s, A, &file("a.txt", 1, &["東京の売上。"]));
        // 置き場所が消えた（書けない）状態にする。
        fs::rename(&folder, dir.path().join("away")).unwrap();
        assert!(index.verify(A).is_err());
        if commit_reports {
            assert!(index.commit().is_err());
        } else {
            assert!(index.put(A, &file("b.txt", 1, &["大阪。"])).is_err());
        }
        // 伝えるのは 1 度だけ。
        assert_eq!(index.commit(), Ok(()));
        index.remove_folder(A).unwrap();
        fs::remove_dir_all(dir.path().join("away")).unwrap();
    }
    put(&index, &s, A, &file("a.txt", 1, &["東京の売上。"]));
    index.commit().unwrap();
    assert_eq!(found(&index, &s, TEXT, "東京"), ["a.txt"]);
}

const CHILD_DIR: &str = "DESKTOP_INDEX_CRASH_CHILD_DIR";

fn numbered(i: usize) -> SourceFile {
    file(&format!("{}.txt", i % 40), 1, &["売上の話が続く。"; 8])
}

/// 親に強制終了されるまで書き続ける子プロセス。環境変数が無ければ何もしない。
#[test]
fn crash_child() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let config = Config {
        batch_files: 7,
        ..manual()
    };
    let index = DesktopIndex::open(Path::new(&dir), config).unwrap();
    for i in 0.. {
        index.put(A, &numbered(i)).unwrap();
        if i % 20 == 0 {
            index.erase_deleted().unwrap();
        }
        if i % 90 == 89 {
            index.remove_folder(A).unwrap();
        }
    }
}

#[test]
fn killed_process_leaves_an_openable_index() {
    let dir = tempfile::tempdir().unwrap();
    let s = Sources::new(&[A]);
    for i in 0..40 {
        s.set(A, &numbered(i));
    }
    let mut with_data = 0;
    for round in 0..12u64 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash_child"])
            .env(CHILD_DIR, dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // 書き始めるのを待ってから、毎回違う時点で落とす。
        let start = Instant::now();
        while !dir.path().join(A.to_string()).exists() && start.elapsed().as_secs() < 30 {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(37 * (round + 1)));
        assert!(child.try_wait().unwrap().is_none(), "落とす前に終わった");
        child.kill().unwrap();
        child.wait().unwrap();

        let index = DesktopIndex::open(dir.path(), manual()).unwrap();
        for folder in index.folders().unwrap() {
            index.verify(folder).unwrap();
        }
        let out = search(&index, &s, TEXT, "売上");
        assert!(out.unavailable.iter().all(
            |(_, e)| *e == IndexError::NotIndexed(common::B) || *e == IndexError::NotIndexed(A)
        ));
        with_data += usize::from(!out.hits.is_empty());
        index.put(A, &numbered(round as usize)).unwrap();
        index.erase_deleted().unwrap();
        index.verify(A).unwrap();
    }
    assert!(with_data > 0, "書けた後に落とせていない");
}
