//! 消した内容が、索引のファイルにも残らないこと。
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;
use std::path::Path;
use std::time::Duration;

use common::{file, found, manual, path, put, Sources, A, B};
use desktop_index::{Config, DesktopIndex, IndexError, SearchTarget};
use tantivy::schema::OwnedValue;
use tantivy::{Index, TantivyDocument};

/// 目印。本文とファイル名の両方に入れる。区切りの語が 1 つになるように英数字だけにする。
const MARK: &str = "zqxkeyword";

/// `root` の下のどこかに目印が残っているか。
///
/// 本文は圧縮され、語の辞書も文字が続いた形では入らないので、バイト列を探すだけでは見落とす。索引として開ける
/// ものは開いて、すべての区分の語と、消した印の付いたものも含む保存された文書を調べる。
fn traces(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if contains(&fs::read(&p).unwrap()) {
                out.push(format!("bytes {}", p.file_name().unwrap().display()));
            }
        }
        if dir.join("meta.json").exists() {
            traces_in_index(&dir, &mut out);
        }
    }
    out
}

fn contains(bytes: &[u8]) -> bool {
    bytes.windows(MARK.len()).any(|w| w == MARK.as_bytes())
}

fn traces_in_index(dir: &Path, out: &mut Vec<String>) {
    let index = Index::open_in_dir(dir).unwrap();
    let schema = index.schema();
    let searcher = index.reader().unwrap().searcher();
    for segment in searcher.segment_readers() {
        for (field, entry) in schema.fields().filter(|(_, e)| e.is_indexed()) {
            let inverted = segment.inverted_index(field).unwrap();
            let mut terms = inverted.terms().stream().unwrap();
            while terms.advance() {
                // ファイル名の索引には 2 文字ずつ入る。「zq」はほかの名前に出てこない。
                if contains(terms.key()) || (entry.name() == "name" && terms.key() == b"zq") {
                    out.push(format!("term {}", entry.name()));
                }
            }
        }
        let store = segment.get_store_reader(0).unwrap();
        for doc in 0..segment.max_doc() {
            let stored: TantivyDocument = store.get(doc).unwrap();
            for (_, value) in stored.field_values() {
                if matches!(OwnedValue::from(value), OwnedValue::Str(s) if contains(s.as_bytes())) {
                    out.push("stored".into());
                }
            }
        }
    }
}

fn setup(config: Config) -> (tempfile::TempDir, DesktopIndex, Sources) {
    let dir = tempfile::tempdir().unwrap();
    let index = DesktopIndex::open(dir.path(), config).unwrap();
    let s = Sources::new(&[A, B]);
    // 目印は A のほかのファイルと同じ区分に入れる（単独の区分だと、消した時点でファイルごと無くなる）。
    for folder in [B, A] {
        for i in 0..30 {
            let f = file(&format!("{i}.txt"), 1, &["ほかのファイルの売上の話。"]);
            put(&index, &s, folder, &f);
        }
    }
    let secret = file(
        &format!("{MARK}.txt"),
        1,
        &[&format!("売上は {MARK} です。")],
    );
    put(&index, &s, A, &secret);
    index.commit().unwrap();
    // 調べ方が効いていること（消す前は、語・保存された文書の両方で見つかる）。
    let before = traces(dir.path());
    for kind in ["term text", "term path", "term name", "stored"] {
        assert!(before.iter().any(|t| t == kind), "{kind}: {before:?}");
    }
    (dir, index, s)
}

#[test]
fn removed_folder_leaves_nothing_on_disk() {
    let (dir, index, s) = setup(manual());
    // 溜めている途中・検索で開いている途中でも消せる。
    put(&index, &s, A, &file("later.txt", 1, &[MARK]));
    assert!(!found(&index, &s, SearchTarget::Text, MARK).is_empty());
    index.remove_folder(A).unwrap();
    assert_eq!(traces(dir.path()), Vec::<String>::new());
    assert!(!dir.path().join(A.to_string()).exists());
    assert_eq!(index.folders().unwrap(), [B]);
    // もう一方は残る。消したフォルダは、また作れる。
    assert_eq!(found(&index, &s, SearchTarget::Text, "売上").len(), 30);
    put(&index, &s, A, &file("new.txt", 1, &["新しい在庫。"]));
    index.commit().unwrap();
    assert_eq!(found(&index, &s, SearchTarget::Text, "在庫"), ["new.txt"]);
    index.remove_folder(A).unwrap();
    index.remove_folder(A).unwrap();
}

#[test]
fn removed_and_replaced_files_are_erased_on_request() {
    let (dir, index, s) = setup(manual());
    index.remove(A, &path(&format!("{MARK}.txt"))).unwrap();
    index.commit().unwrap();
    // 検索には出ないが、ファイルにはまだ残っている（このクレートが消し込みをする理由）。
    assert!(found(&index, &s, SearchTarget::Text, MARK).is_empty());
    assert!(!traces(dir.path()).is_empty());
    index.erase_deleted().unwrap();
    assert_eq!(traces(dir.path()), Vec::<String>::new());
    assert_eq!(found(&index, &s, SearchTarget::Text, "売上").len(), 50);

    // 入れ替えの前の版。溜めている間に入れ替えたものも、残らない。
    put(&index, &s, A, &file("1.txt", 2, &[MARK]));
    put(&index, &s, A, &file("1.txt", 3, &["入れ替えた後。"]));
    put(&index, &s, A, &file("2.txt", 2, &[MARK]));
    index.commit().unwrap();
    put(&index, &s, A, &file("2.txt", 3, &["入れ替えた後。"]));
    assert!(!traces(dir.path()).is_empty());
    index.erase_deleted().unwrap();
    assert_eq!(traces(dir.path()), Vec::<String>::new());
    assert_eq!(found(&index, &s, SearchTarget::Text, "入れ替え").len(), 2);
    index.verify(A).unwrap();
}

#[test]
fn erasing_every_file_leaves_a_usable_empty_index() {
    let dir = tempfile::tempdir().unwrap();
    let index = DesktopIndex::open(dir.path(), manual()).unwrap();
    let s = Sources::new(&[A]);
    put(&index, &s, A, &file("a.txt", 1, &[MARK]));
    index.commit().unwrap();
    index.remove(A, &path("a.txt")).unwrap();
    index.erase_deleted().unwrap();
    assert_eq!(traces(dir.path()), Vec::<String>::new());
    put(&index, &s, A, &file("b.txt", 1, &["在庫"]));
    index.commit().unwrap();
    assert_eq!(found(&index, &s, SearchTarget::Text, "在庫"), ["b.txt"]);
}

#[test]
fn maintain_erases_only_after_the_configured_delay() {
    let secret = path(&format!("{MARK}.txt"));
    let (dir, index, _s) = setup(manual());
    index.remove(A, &secret).unwrap();
    index.commit().unwrap();
    index.maintain().unwrap();
    assert!(!traces(dir.path()).is_empty(), "期限の前に書き直している");

    let (dir, index, _s) = setup(Config {
        erase_delay: Duration::from_millis(50),
        ..manual()
    });
    index.remove(A, &secret).unwrap();
    index.commit().unwrap();
    std::thread::sleep(Duration::from_millis(60));
    index.maintain().unwrap();
    assert_eq!(traces(dir.path()), Vec::<String>::new());
}

#[test]
fn leftovers_from_the_previous_process_are_erased_too() {
    let (dir, index, _s) = setup(manual());
    index.remove(A, &path(&format!("{MARK}.txt"))).unwrap();
    index.commit().unwrap();
    drop(index);
    // 索引の管理から外れたファイル（落ちたときの書きかけ）。
    fs::write(dir.path().join(B.to_string()).join("orphan.store"), MARK).unwrap();
    // 消しかけ・作りかけのディレクトリも片付ける。
    for name in ["old-x", "new-x"] {
        fs::create_dir(dir.path().join(name)).unwrap();
        fs::write(dir.path().join(name).join("f"), MARK).unwrap();
    }
    let index = DesktopIndex::open(dir.path(), manual()).unwrap();
    assert!(!dir.path().join("old-x").exists() && !dir.path().join("new-x").exists());
    // どのフォルダも使わないまま、定期の仕事だけをする。いつ消したか分からないので、期限を待たずに消す。
    index.maintain().unwrap();
    assert_eq!(traces(dir.path()), Vec::<String>::new());
}

#[test]
fn remove_all_clears_every_folder() {
    let (dir, index, s) = setup(manual());
    index.remove_all().unwrap();
    assert!(index.folders().unwrap().is_empty());
    assert!(found(&index, &s, SearchTarget::Text, "売上").is_empty());
    let left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["lock"]);
}

#[cfg(unix)]
#[test]
fn files_are_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    let index = DesktopIndex::open(&root, manual()).unwrap();
    index.put(A, &file("a.txt", 1, &["売上"])).unwrap();
    index.commit().unwrap();
    for d in [root.clone(), root.join(A.to_string())] {
        assert_eq!(fs::metadata(d).unwrap().permissions().mode() & 0o777, 0o700);
    }
}

/// root でも消せないよう、権限ではなく変更禁止の印で「使用中のファイル」を再現する。印を付けられない環境では飛ばす。
#[cfg(target_os = "linux")]
#[test]
fn failed_erase_is_reported_and_retried_without_blocking_others() {
    use std::process::Command;

    let chattr = |flag: &str, p: &Path| {
        Command::new("chattr")
            .arg(flag)
            .arg(p)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let (dir, index, _s) = setup(Config {
        erase_delay: Duration::ZERO,
        ..manual()
    });
    let stuck = dir.path().join("old-stuck");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("f"), MARK).unwrap();
    if !chattr("+i", &stuck.join("f")) {
        return;
    }
    index.remove(A, &path(&format!("{MARK}.txt"))).unwrap();
    index.commit().unwrap();
    let results = (
        index.maintain(),
        index.maintain(),
        index.erase_deleted(),
        index.remove_folder(B),
    );
    let left = traces(dir.path());
    drop(index);
    // 片付けられないものがあっても、開いて使える。
    let reopened = DesktopIndex::open(dir.path(), manual());
    chattr("-i", &stuck.join("f"));
    let incomplete = Err(IndexError::EraseIncomplete);
    assert_eq!(
        results,
        (
            incomplete.clone(),
            incomplete.clone(),
            incomplete.clone(),
            incomplete
        )
    );
    // 残ったのは消せないものだけ。ほかの仕事は済んでいる。
    assert_eq!(left, ["bytes f"]);
    let index = reopened.unwrap();
    assert_eq!(index.folders().unwrap(), [A]);
    index.maintain().unwrap();
    assert!(!stuck.exists());
}
