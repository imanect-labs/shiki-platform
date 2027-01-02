//! macOS だけの確認。
#![cfg(target_os = "macos")]
#![allow(clippy::panic)]

mod common;

use std::fs;

use common::{entry, link_dir, list_all, read, rel, Sandbox, INSIDE, OUTSIDE};
use shiki_outpost_fs::{EntryKind, Error, RelPath};

#[test]
fn nfc_and_nfd_names_reach_the_same_file() {
    let nfc = "\u{30ac}.txt"; // ガ（1 文字）
    let nfd = "\u{30ab}\u{3099}.txt"; // カ ＋ 濁点
    for (on_disk, other) in [(nfc, nfd), (nfd, nfc)] {
        let sb = Sandbox::new();
        sb.write(on_disk, INSIDE);
        let root = sb.root();
        // 一覧は、ディスク上の名前を変えずに返す。
        let listed = list_all(&root, &RelPath::root()).expect("一覧");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, on_disk);
        // APFS は正規化の違いを区別しない。どちらで開いても同じ実体に着く。
        assert_eq!(read(&root, on_disk).as_deref(), Ok(INSIDE));
        assert_eq!(read(&root, other).as_deref(), Ok(INSIDE));
        assert_eq!(
            root.metadata(&rel(on_disk)).expect("情報").id,
            root.metadata(&rel(other)).expect("情報").id
        );
    }
}

#[test]
fn case_insensitive_volume_stays_inside() {
    let sb = Sandbox::new();
    sb.write("Folder/File.txt", INSIDE);
    link_dir(&sb.outside, &sb.allowed.join("Link"));
    let root = sb.root();
    // 前提: ランナーの一時フォルダは、大文字と小文字を区別しない APFS にある。
    assert!(
        fs::exists(sb.allowed.join("FOLDER")).expect("exists"),
        "大文字と小文字を区別するボリュームなので、このテストの前提を満たさない"
    );
    assert_eq!(read(&root, "FOLDER/file.TXT").as_deref(), Ok(INSIDE));
    assert_eq!(read(&root, "LINK/secret.txt"), Err(Error::Link));
    assert_eq!(root.list(&rel("lINK")).err(), Some(Error::Link));
}

#[test]
fn package_is_a_plain_directory() {
    let sb = Sandbox::new();
    sb.write("Sample.app/Contents/Info.plist", INSIDE);
    let root = sb.root();
    assert_eq!(
        entry(&root, &RelPath::root(), "Sample.app").kind,
        EntryKind::Dir
    );
    assert_eq!(
        read(&root, "Sample.app/Contents/Info.plist").as_deref(),
        Ok(INSIDE)
    );
}

#[test]
fn resource_fork_path_and_icloud_stub_are_refused() {
    let sb = Sandbox::new();
    let file = sb.write("f", INSIDE);
    let fork = file.join("..namedfork/rsrc");
    fs::write(&fork, OUTSIDE).expect("リソースフォーク");
    // macOS 13 以前の iCloud Drive が、未取得のファイルの代わりに置くもの。
    sb.write(".見積.xlsx.icloud", "stub");
    let root = sb.root();
    assert_eq!(read(&root, "f/..namedfork/rsrc"), Err(Error::NotADirectory));
    assert_eq!(
        entry(&root, &RelPath::root(), ".見積.xlsx.icloud").kind,
        EntryKind::NotDownloaded
    );
    assert_eq!(read(&root, ".見積.xlsx.icloud"), Err(Error::NotDownloaded));
}
