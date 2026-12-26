//! 許可したフォルダの中を読め、外を読めないこと（3 つの OS で共通）。
#![allow(clippy::panic)]

mod common;

use std::fs;
use std::path::Path;

use common::{entry, link_dir, link_file, list_all, read, rel, Sandbox, INSIDE, OUTSIDE};
use shiki_outpost_fs::{EntryKind, Error, Limit, Limits, OutsideReason, RelPath, Root};

#[test]
fn reads_lists_and_stats_inside_with_various_names() {
    let sb = Sandbox::new();
    let long = "長".repeat(80); // UTF-8 で 240 バイト。1 要素の上限（255 バイト）に近い。
    let names = [
        "plain.txt",
        "見積 2026年.txt",
        " 先頭の空白.txt",
        "🗒️メモ👨‍👩‍👧.txt",
        long.as_str(),
    ];
    for name in names {
        sb.write(name, INSIDE);
        sb.write(&format!("資料 📁/深い 階層/{name}"), INSIDE);
    }
    let root = sb.root();
    for dir in [RelPath::root(), rel("資料 📁/深い 階層")] {
        let listed = list_all(&root, &dir).expect("一覧");
        for name in names {
            let found = listed.iter().find(|e| e.name == name).expect(name);
            assert_eq!(found.kind, EntryKind::File);
            assert_eq!(found.size, INSIDE.len() as u64);
            assert!(!found.name_is_lossy && found.modified.is_some());
        }
    }
    for name in names {
        for path in [name.to_owned(), format!("資料 📁/深い 階層/{name}")] {
            let meta = root.metadata(&rel(&path)).expect("情報");
            assert!(!meta.is_dir && meta.size == INSIDE.len() as u64);
            assert!(meta.modified.is_some());
            let file = root.open_file(&rel(&path)).expect("開く");
            assert_eq!(file.metadata(), meta);
            assert_eq!(file.read_range(0, 1024).expect("全部"), b"INSIDE");
            assert_eq!(file.read_range(2, 3).expect("途中"), b"SID");
            assert_eq!(file.read_range(4, 100).expect("終わりまで"), b"DE");
            assert_eq!(file.read_range(6, 1).expect("終わり"), b"");
            assert_eq!(file.read_range(u64::MAX, 1).expect("終わりの先"), b"");
        }
    }
    let meta = root.metadata(&RelPath::root()).expect("フォルダの情報");
    assert!(meta.is_dir && meta.size == 0);
}

#[test]
fn wrong_kind_and_missing_are_distinguished() {
    let sb = Sandbox::new();
    sb.write("d/f", INSIDE);
    let root = sb.root();
    assert_eq!(read(&root, "d"), Err(Error::NotAFile));
    assert_eq!(
        root.open_file(&RelPath::root()).err(),
        Some(Error::NotAFile)
    );
    assert_eq!(root.list(&rel("d/f")).err(), Some(Error::NotADirectory));
    assert_eq!(read(&root, "d/f/x"), Err(Error::NotADirectory));
    assert_eq!(read(&root, "d/none"), Err(Error::NotFound));
    assert_eq!(read(&root, "none/f"), Err(Error::NotFound));
}

#[test]
fn hostile_path_syntax_never_reads_outside() {
    let sb = Sandbox::new();
    sb.write("d/f", INSIDE);
    link_dir(&sb.outside, &sb.allowed.join("link"));
    link_file(&sb.outside.join("secret.txt"), &sb.allowed.join("flink"));
    let root = sb.root();
    let absolute = sb.outside.join("secret.txt");
    let absolute = absolute.to_str().expect("UTF-8");
    for path in [
        absolute,
        "..",
        "../outside/secret.txt",
        "d/../../outside/secret.txt",
        "d/..",
        "",
        "/",
        "//",
        "d//f",
        "./d/f",
        "d/f/",
        "d/",
        "d/f\0",
        "\0",
        "d/f\0/../../outside/secret.txt",
        // 末尾の `/`・`.` でリンクをたどらせる形（GHSA-hp8f-xmx4-4qrg と同じ形）。
        "link/",
        "link/.",
        "link//",
        "flink/",
        "link/./secret.txt",
    ] {
        let result = read(&root, path);
        assert!(
            matches!(
                result,
                Err(Error::Outside(
                    OutsideReason::Absolute
                        | OutsideReason::Parent
                        | OutsideReason::Drive
                        | OutsideReason::UncOrDevice
                ) | Error::InvalidPath(_))
            ),
            "{path:?} を構文で断っていない: {result:?}"
        );
    }
}

#[test]
fn links_are_listed_but_never_followed() {
    let sb = Sandbox::new();
    sb.write("real/f", INSIDE);
    let secret = sb.outside.join("secret.txt");
    link_file(&secret, &sb.allowed.join("to_file"));
    link_dir(&sb.outside, &sb.allowed.join("to_dir"));
    link_dir(&sb.outside, &sb.allowed.join("real/mid"));
    // リンクのリンク。1 段目は中を、2 段目が外を指す。
    link_file(&sb.allowed.join("to_file"), &sb.allowed.join("chain_file"));
    link_dir(&sb.allowed.join("to_dir"), &sb.allowed.join("chain_dir"));
    link_file(Path::new("nowhere"), &sb.allowed.join("dangling"));
    // 中を指すリンクも、同じように断る。
    link_file(&sb.allowed.join("real/f"), &sb.allowed.join("to_inside"));

    let root = sb.root();
    for name in [
        "to_file",
        "to_dir",
        "chain_file",
        "chain_dir",
        "dangling",
        "to_inside",
    ] {
        let found = entry(&root, &RelPath::root(), name);
        assert_eq!((found.kind, found.size), (EntryKind::Link, 0), "{name}");
        assert_eq!(read(&root, name), Err(Error::Link), "{name}");
        assert_eq!(root.metadata(&rel(name)), Err(Error::Link), "{name}");
        assert_eq!(root.list(&rel(name)).err(), Some(Error::Link), "{name}");
    }
    for path in [
        "to_dir/secret.txt",
        "real/mid/secret.txt",
        "chain_dir/secret.txt",
    ] {
        assert_eq!(read(&root, path), Err(Error::Link), "{path}");
    }
}

#[test]
fn hard_link_to_outside_is_refused() {
    let sb = Sandbox::new();
    fs::hard_link(sb.outside.join("secret.txt"), sb.allowed.join("hard")).expect("ハードリンク");
    let root = sb.root();
    assert_eq!(read(&root, "hard"), Err(Error::HardLinked));
    assert_eq!(root.metadata(&rel("hard")), Err(Error::HardLinked));

    // 開いた後に、別の名前が増えたとき。
    sb.write("f", INSIDE);
    let file = root.open_file(&rel("f")).expect("開く");
    fs::hard_link(sb.allowed.join("f"), sb.outside.join("alias")).expect("ハードリンク");
    assert_eq!(file.read_range(0, 10), Err(Error::HardLinked));
}

#[test]
fn replaced_or_moved_after_open_returns_nothing() {
    let sb = Sandbox::new();
    let root = sb.root();

    // 開いたファイルが、別のファイルに置き換わった（保存のときによく起きる）。
    let path = sb.write("f", INSIDE);
    let file = root.open_file(&rel("f")).expect("開く");
    fs::rename(&path, sb.allowed.join("old")).expect("改名");
    fs::write(&path, "NEW").expect("置き換え");
    assert_eq!(file.read_range(0, 10), Err(Error::Changed));
    assert_eq!(read(&root, "f").as_deref(), Ok("NEW"));

    // 開いたファイルが外へ移され、そこで書き換えられた。ハンドルは外の中身を読める状態になっている。
    let path = sb.write("g", INSIDE);
    let file = root.open_file(&rel("g")).expect("開く");
    let moved = sb.outside.join("moved");
    fs::rename(&path, &moved).expect("外へ移す");
    fs::write(&moved, OUTSIDE).expect("外で書き換える");
    assert_eq!(file.read_range(0, 100), Err(Error::Changed));

    // 一覧を始めたフォルダが外へ移され、そこに外のファイルが増えた。
    fs::create_dir(sb.allowed.join("d")).expect("d");
    let mut listing = root.list(&rel("d")).expect("一覧");
    fs::rename(sb.allowed.join("d"), sb.outside.join("d")).expect("外へ移す");
    fs::write(sb.outside.join("d/secret-name"), OUTSIDE).expect("外で足す");
    assert_eq!(listing.next_page(), Err(Error::Changed));
}

#[test]
fn root_removed_moved_or_replaced_is_an_error() {
    let is_gone = |root: &Root| {
        assert_eq!(read(root, "f"), Err(Error::RootUnavailable));
        assert_eq!(root.metadata(&rel("f")), Err(Error::RootUnavailable));
        assert_eq!(
            root.list(&RelPath::root()).err(),
            Some(Error::RootUnavailable)
        );
    };

    // 移された。
    let sb = Sandbox::new();
    sb.write("f", INSIDE);
    let root = sb.root();
    let file = root.open_file(&rel("f")).expect("開く");
    let mut listing = root.list(&RelPath::root()).expect("一覧");
    let moved = sb.base.join("moved");
    // Windows は、中のファイルを開いているフォルダの改名を断るので、開いたハンドルの確認は Unix だけで行う。
    if cfg!(windows) {
        drop((file, listing));
        fs::rename(&sb.allowed, &moved).expect("移す");
    } else {
        fs::rename(&sb.allowed, &moved).expect("移す");
        assert_eq!(file.read_range(0, 10), Err(Error::RootUnavailable));
        assert_eq!(listing.next_page(), Err(Error::RootUnavailable));
    }
    is_gone(&root);

    // 同じ名前の別のフォルダに差し替えられた。
    fs::create_dir(&sb.allowed).expect("別のフォルダ");
    fs::write(sb.allowed.join("f"), OUTSIDE).expect("別の中身");
    is_gone(&root);

    // 外へのリンクに差し替えられた。
    fs::remove_dir_all(&sb.allowed).expect("消す");
    link_dir(&sb.outside, &sb.allowed);
    fs::write(sb.outside.join("f"), OUTSIDE).expect("外の中身");
    is_gone(&root);

    // 消えた。
    let sb = Sandbox::new();
    sb.write("f", INSIDE);
    let root = sb.root();
    fs::remove_dir_all(&sb.allowed).expect("消す");
    is_gone(&root);
    // 消えた後に作り直されても、許可したフォルダとは別のもの。
    fs::create_dir(&sb.allowed).expect("作り直す");
    fs::write(sb.allowed.join("f"), OUTSIDE).expect("別の中身");
    is_gone(&root);
}

#[test]
fn unusable_roots_are_refused() {
    let sb = Sandbox::new();
    let open = |path: &Path| Root::open(path, Limits::default()).err();
    assert_eq!(open(Path::new("relative")), Some(Error::InvalidRoot));
    assert_eq!(
        open(&sb.allowed.join("..").join("outside")),
        Some(Error::InvalidRoot)
    );
    assert_eq!(open(&sb.base.join("none")), Some(Error::NotFound));
    assert!(matches!(
        open(&sb.outside.join("secret.txt")),
        Some(Error::NotADirectory)
    ));
    // リンクは、末尾に区切りを付けてもたどらない。
    let link = sb.base.join("link");
    link_dir(&sb.outside, &link);
    for path in [link.clone(), link.join("")] {
        assert!(
            matches!(open(&path), Some(Error::Link | Error::NotADirectory)),
            "リンクを許可したフォルダとして開けた"
        );
    }
    // 末尾に区切りの付いた普通のフォルダは開ける。
    assert_eq!(open(&sb.allowed.join("")), None);
}

#[test]
fn limits_are_enforced() {
    let sb = Sandbox::new();
    for i in 0..5 {
        sb.write(&format!("f{i}"), INSIDE);
    }
    let limits = |max_dir_entries| Limits {
        max_read_bytes: 4,
        page_entries: 2,
        max_dir_entries,
    };
    let root = Root::open(&sb.allowed, limits(5)).expect("開く");
    let file = root.open_file(&rel("f0")).expect("開く");
    assert_eq!(file.read_range(0, 4).expect("上限ちょうど"), b"INSI");
    assert_eq!(
        file.read_range(0, 5),
        Err(Error::LimitExceeded(Limit::ReadBytes))
    );
    let mut listing = root.list(&RelPath::root()).expect("一覧");
    assert_eq!(listing.next_page().expect("1 ページ目").entries.len(), 2);
    assert_eq!(list_all(&root, &RelPath::root()).expect("一覧").len(), 5);

    let root = Root::open(&sb.allowed, limits(3)).expect("開く");
    let mut listing = root.list(&RelPath::root()).expect("一覧");
    assert!(listing.next_page().expect("1 ページ目").has_more);
    // 一度失敗した一覧は、続けて呼んでも、最後まで読めたことにならない。
    for _ in 0..3 {
        assert_eq!(
            listing.next_page(),
            Err(Error::LimitExceeded(Limit::DirEntries))
        );
    }
}

#[test]
fn errors_and_debug_do_not_reveal_paths() {
    let sb = Sandbox::new();
    sb.write("秘密の名前", INSIDE);
    let root = sb.root();
    let file = root.open_file(&rel("秘密の名前")).expect("開く");
    let listing = root.list(&RelPath::root()).expect("一覧");
    let mut texts = vec![
        format!("{root:?}"),
        format!("{file:?}"),
        format!("{listing:?}"),
        format!("{:?}", rel("秘密の名前")),
    ];
    let page = root.list(&RelPath::root()).expect("一覧").next_page();
    let page = page.expect("ページ");
    assert_eq!(page.entries[0].name, "秘密の名前");
    texts.push(format!("{:?} {page:?}", page.entries[0]));
    fs::remove_file(sb.allowed.join("秘密の名前")).expect("消す");
    for error in [
        read(&root, "秘密の名前").expect_err("消えた"),
        read(&root, "../秘密の名前").expect_err("外"),
        Root::open(&sb.base.join("秘密の名前"), Limits::default()).expect_err("無い"),
    ] {
        texts.push(format!("{error} {error:?}"));
    }
    let base = sb.base.to_str().expect("UTF-8");
    for text in texts {
        assert!(!text.contains(base) && !text.contains("秘密"), "{text}");
    }
}
