//! ログとエラーに、本文・検索語・ファイル名・絶対パスが出ないこと。ログの受け口はプロセスで 1 つなので、1 本にまとめる。
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use common::{file, manual, path, put, search, Sources, A, B};
use desktop_index::{DesktopIndex, SearchTarget};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        LINES
            .lock()
            .unwrap()
            .push(format!("{} {}", record.level(), record.args()));
    }
    fn flush(&self) {}
}

fn remove_segment_files(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().is_some_and(|e| e == "store" || e == "term") {
            fs::remove_file(p).unwrap();
        }
    }
}

#[test]
fn logs_and_errors_carry_no_content_or_paths() {
    log::set_logger(&Capture).unwrap();
    log::set_max_level(log::LevelFilter::Trace);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("rootmark");
    let s = Sources::new(&[A, B]);
    let mut errors = Vec::new();
    let index = DesktopIndex::open(&root, manual()).unwrap();
    for round in 0..3 {
        for i in 0..10 {
            put(
                &index,
                &s,
                A,
                &file(&format!("namemark{i}.txt"), round, &["bodymark の売上。"]),
            );
        }
        index.commit().unwrap();
    }
    search(&index, &s, SearchTarget::Text, "querymark bodymark");
    search(&index, &s, SearchTarget::FileName, "namemark");
    index.remove(A, &path("namemark1.txt")).unwrap();
    index.erase_deleted().unwrap();
    errors.push(DesktopIndex::open(&root, manual()).err().unwrap());

    // 書いている間に置き場所が無くなる。
    put(&index, &s, B, &file("namemark1.txt", 1, &["bodymark"]));
    fs::rename(root.join(B.to_string()), root.join("away")).unwrap();
    errors.push(index.commit().unwrap_err());
    drop(index);

    // 壊れたファイル・無いファイル。
    remove_segment_files(&root.join(A.to_string()));
    let index = DesktopIndex::open(&root, manual()).unwrap();
    errors.push(index.verify(A).unwrap_err());
    index.remove_folder(A).unwrap();
    errors.push(index.verify(A).unwrap_err());

    let mut lines = LINES.lock().unwrap().clone();
    assert!(lines.len() > 20, "ログを捕まえられていない");
    lines.extend(errors.iter().map(|e| format!("{e} {e:?}")));
    for line in &lines {
        for secret in ["rootmark", "namemark", "bodymark", "querymark"] {
            assert!(!line.contains(secret), "{secret}: {line}");
        }
    }
}
