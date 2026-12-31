//! 入れる・入れ替える・消す・検索と、返す前の確かめ。
#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::{file, found, manual, path, put, search, Sources, A, B};
use desktop_index::{
    Config, DesktopIndex, Digest, FolderId, IndexError, Location, RelPath, SearchRequest,
    SearchTarget, SourceCheck, WriteState, MAX_PASSAGE_BYTES, MAX_QUERY_CHARS,
};

const TEXT: SearchTarget = SearchTarget::Text;
const NAME: SearchTarget = SearchTarget::FileName;

fn setup() -> (tempfile::TempDir, DesktopIndex, Sources) {
    let dir = tempfile::tempdir().unwrap();
    let index = DesktopIndex::open(dir.path(), manual()).unwrap();
    (dir, index, Sources::new(&[A, B]))
}

#[test]
fn put_replace_and_remove_are_reflected() {
    let (_dir, index, s) = setup();
    let v1 = file(
        "報告/上期.txt",
        1,
        &["東京の売上は増加した。", "大阪の在庫は減少した。"],
    );
    put(&index, &s, A, &v1);
    put(
        &index,
        &s,
        A,
        &file("報告/下期.txt", 1, &["名古屋の見込み。"]),
    );
    index.commit().unwrap();

    let out = search(&index, &s, TEXT, "大阪の在庫");
    let hit = &out.hits[0];
    let excerpt = hit.excerpt.as_ref().unwrap();
    assert_eq!((hit.folder, hit.path.as_str()), (A, "報告/上期.txt"));
    assert_eq!(hit.digest, v1.digest);
    assert_eq!(excerpt.snippet, "大阪の在庫は減少した。");
    assert_eq!(
        excerpt.location,
        Location {
            page: None,
            start: 11,
            end: 22
        }
    );

    // 同じ文書をもう一度入れても 1 件。
    put(&index, &s, A, &v1);
    put(&index, &s, A, &v1);
    index.commit().unwrap();
    assert_eq!(found(&index, &s, TEXT, "大阪"), ["報告/上期.txt"]);
    assert_eq!(found(&index, &s, NAME, "上期"), ["報告/上期.txt"]);

    put(&index, &s, A, &file("報告/上期.txt", 2, &["福岡の売上。"]));
    index.commit().unwrap();
    assert!(found(&index, &s, TEXT, "大阪").is_empty());
    assert_eq!(found(&index, &s, TEXT, "福岡"), ["報告/上期.txt"]);

    index.remove(A, &path("報告/上期.txt")).unwrap();
    index.commit().unwrap();
    assert!(found(&index, &s, TEXT, "福岡").is_empty());
    assert!(found(&index, &s, NAME, "上期").is_empty());
    assert_eq!(found(&index, &s, TEXT, "名古屋"), ["報告/下期.txt"]);
}

#[test]
fn removing_from_a_missing_folder_does_not_create_it() {
    let (_dir, index, _s) = setup();
    assert_eq!(index.remove(A, &path("a.txt")), Ok(WriteState::Committed));
    assert!(index.folders().unwrap().is_empty());
}

#[test]
fn revoked_folder_never_appears() {
    let (_dir, index, s) = setup();
    put(&index, &s, A, &file("a.txt", 1, &["売上の話。"]));
    put(&index, &s, B, &file("b.txt", 1, &["売上の話。"]));
    index.commit().unwrap();
    assert_eq!(found(&index, &s, TEXT, "売上").len(), 2);

    s.allowed.lock().unwrap().remove(&A);
    s.asked.lock().unwrap().clear();
    for (target, query) in [(TEXT, "売上"), (NAME, "txt")] {
        let out = search(&index, &s, target, query);
        assert_eq!(out.hits.len(), 1);
        assert_eq!(out.hits[0].folder, B);
        assert!(out.unavailable.is_empty());
    }
    // 許可されていないフォルダのファイルは、確かめにも行かない。
    assert!(s
        .asked
        .lock()
        .unwrap()
        .iter()
        .all(|p| p.as_str() == "b.txt"));
}

#[test]
fn folder_revoked_while_checking_digests_is_dropped() {
    let (_dir, index, mut s) = setup();
    put(&index, &s, A, &file("a.txt", 1, &["売上の話。"]));
    put(&index, &s, B, &file("b.txt", 1, &["売上の話。"]));
    index.commit().unwrap();
    s.revoke_during_check = Some(A);
    let out = search(&index, &s, TEXT, "売上");
    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].folder, B);
    assert!(out.truncated, "外した分があることを知らせる");
}

/// 許可を聞かれた `at` 回目に、`act` をする。
struct OnPermission<F> {
    sources: Sources,
    asked: std::sync::atomic::AtomicUsize,
    at: usize,
    act: F,
}

impl<F: Fn(&Sources)> SourceCheck for OnPermission<F> {
    fn folder_allowed(&self, folder: FolderId) -> bool {
        let n = self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let answer = self.sources.folder_allowed(folder);
        if n == self.at {
            (self.act)(&self.sources);
        }
        answer
    }
    fn current_digest(&self, folder: FolderId, path: &RelPath) -> Option<Digest> {
        self.sources.current_digest(folder, path)
    }
}

#[test]
fn folder_removed_during_the_last_permission_check_is_dropped() {
    let (_dir, index, sources) = setup();
    put(&index, &sources, A, &file("a.txt", 1, &["売上の話。"]));
    index.commit().unwrap();
    // 1 回目は探す前、2 回目が返す直前。
    let check = OnPermission {
        sources,
        asked: 0.into(),
        at: 2,
        act: |_: &Sources| index.remove_folder(A).unwrap(),
    };
    let request = SearchRequest {
        folders: &[A],
        query: "売上",
        target: TEXT,
        limit: 10,
    };
    let out = index.search(&request, &check).unwrap();
    assert!(out.hits.is_empty() && out.truncated);
}

#[test]
fn errors_of_folders_revoked_during_the_search_are_dropped() {
    // B には索引が無いので、許可があれば「無い」と返る。
    for (query, limit) in [("売上", 10), ("", 10), ("売上", 0)] {
        let (_dir, index, sources) = setup();
        let request = SearchRequest {
            folders: &[B],
            query,
            target: TEXT,
            limit,
        };
        let out = index.search(&request, &sources).unwrap();
        assert_eq!(out.unavailable, [(B, IndexError::NotIndexed(B))]);
        let check = OnPermission {
            sources,
            asked: 0.into(),
            at: 1,
            act: |s: &Sources| {
                s.allowed.lock().unwrap().remove(&B);
            },
        };
        let out = index.search(&request, &check).unwrap();
        assert!(out.unavailable.is_empty(), "{query:?} {limit}");
    }
}

/// 1 件目を確かめた後、ほかを確かめている間に 1 件目の原本が変わったら、古い本文を返さない。
#[test]
fn file_changed_while_checking_others_is_dropped() {
    struct ChangesLater(Sources);
    impl SourceCheck for ChangesLater {
        fn folder_allowed(&self, folder: FolderId) -> bool {
            self.0.folder_allowed(folder)
        }
        fn current_digest(&self, folder: FolderId, path: &RelPath) -> Option<Digest> {
            let answer = self.0.current_digest(folder, path);
            if path.as_str() == "b.txt" {
                self.0.set(folder, &file("a.txt", 2, &[]));
            }
            answer
        }
    }
    let (_dir, index, s) = setup();
    // a のほうが短く、点数が高いので、先に確かめる。
    put(&index, &s, A, &file("a.txt", 1, &["売上の話。"]));
    put(
        &index,
        &s,
        A,
        &file("b.txt", 1, &["売上の話が、ここから長く続く。"]),
    );
    index.commit().unwrap();
    assert_eq!(found(&index, &s, TEXT, "売上"), ["a.txt", "b.txt"]);

    let request = SearchRequest {
        folders: &[A],
        query: "売上",
        target: TEXT,
        limit: 10,
    };
    let out = index.search(&request, &ChangesLater(s)).unwrap();
    let paths: Vec<_> = out.hits.iter().map(|h| h.path.as_str()).collect();
    assert_eq!(paths, ["b.txt"]);
    assert!(out.truncated, "外した分があることを知らせる");
}

#[test]
fn changed_missing_or_unknown_sources_are_withheld() {
    let (_dir, index, s) = setup();
    put(&index, &s, A, &file("same.txt", 1, &["売上の話。"]));
    put(
        &index,
        &s,
        A,
        &file("changed.txt", 1, &["売上の話。", "売上の続き。"]),
    );
    // 原本が無い・確かめられない（digest を答えられない）。
    index
        .put(A, &file("unknown.txt", 1, &["売上の話。"]))
        .unwrap();
    index.commit().unwrap();
    s.set(A, &file("changed.txt", 2, &[]));

    for (target, query) in [(TEXT, "売上"), (NAME, "txt")] {
        let out = search(&index, &s, target, query);
        let paths: Vec<_> = out.hits.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, ["same.txt"]);
    }
}

#[test]
fn stale_candidates_are_replaced_with_the_next_ones() {
    let (_dir, index, s) = setup();
    // 古いファイルのほうが点数が高い（短くて、同じ語が続く）。
    let stale = ["売上売上売上"; 45];
    put(&index, &s, A, &file("stale.txt", 1, &stale));
    let long = format!("売上。{}", "そのほかの長い説明が続く。".repeat(20));
    put(&index, &s, A, &file("fresh.txt", 1, &[&long]));
    index.commit().unwrap();
    s.set(A, &file("stale.txt", 2, &[]));
    let mut request = SearchRequest {
        folders: &[A],
        query: "売上",
        target: TEXT,
        limit: 1,
    };
    let out = index.search(&request, &s).unwrap();
    assert_eq!(out.hits[0].path.as_str(), "fresh.txt");
    assert!(!out.truncated);
    // 当たるまとまりが多くても、聞くのは 1 ファイルに 1 度。返すものだけ、直前にもう 1 度。
    let asked: Vec<_> = s
        .asked
        .lock()
        .unwrap()
        .iter()
        .map(|p| p.as_str().to_owned())
        .collect();
    assert_eq!(asked, ["stale.txt", "fresh.txt", "fresh.txt"]);

    // 古い候補が多すぎるときは、途中でやめたことを返す。
    let many = vec!["売上売上売上"; 300];
    put(&index, &s, A, &file("stale.txt", 1, &many));
    index.commit().unwrap();
    s.set(A, &file("stale.txt", 2, &[]));
    let out = index.search(&request, &s).unwrap();
    assert!(out.truncated && out.hits.is_empty());
    request.limit = 0;
    assert!(index.search(&request, &s).unwrap().hits.is_empty());
}

#[test]
fn file_names_match_by_part() {
    let (_dir, index, s) = setup();
    // 「が」は macOS の分解された形。
    let decomposed = "資料/御見積書か\u{3099}いよう_ＦＩＮＡＬ.XLSX";
    put(&index, &s, A, &file(decomposed, 1, &[]));
    put(&index, &s, A, &file("見積/メモ.txt", 1, &["本文"]));
    index.commit().unwrap();
    for query in [
        "見積",
        "書がいよう",
        "final",
        "見積 xlsx",
        "Ｆ",
        "御見積書がいよう_final.xlsx",
    ] {
        assert_eq!(found(&index, &s, NAME, query), [decomposed], "{query}");
    }
    // フォルダ名には当てない。並びが違うもの・一部が無いものにも当てない。
    for query in ["資料", "積見", "見積 docx", "  ", ""] {
        assert!(found(&index, &s, NAME, query).is_empty(), "{query}");
    }
    let out = search(&index, &s, NAME, "メモ");
    assert_eq!(out.hits[0].excerpt, None);
}

#[test]
fn scores_are_comparable_across_folders() {
    let (_dir, index, s) = setup();
    // A では珍しくない語だが、全体の基準は 1 つ。同じ本文なら、どちらのフォルダでも同じ点数になる。
    for i in 0..20 {
        put(
            &index,
            &s,
            A,
            &file(&format!("{i}.txt"), 1, &["売上の話。"]),
        );
    }
    put(&index, &s, B, &file("b.txt", 1, &["売上の話。"]));
    index.commit().unwrap();
    let out = search(&index, &s, TEXT, "売上");
    assert_eq!(out.hits.len(), 21);
    assert!(out
        .hits
        .iter()
        .all(|h| h.score.to_bits() == out.hits[0].score.to_bits()));
}

#[test]
fn writes_are_batched_by_count_size_and_time() {
    let dir = tempfile::tempdir().unwrap();
    let s = Sources::new(&[A]);
    let open = |config| DesktopIndex::open(dir.path(), config).unwrap();
    let f = |i: u8| {
        let f = file(&format!("{i}.txt"), 1, &["売上"]);
        s.set(A, &f);
        f
    };

    let index = open(Config {
        batch_files: 2,
        ..manual()
    });
    assert_eq!(index.put(A, &f(1)), Ok(WriteState::Pending));
    assert!(found(&index, &s, TEXT, "売上").is_empty());
    assert_eq!(index.put(A, &f(2)), Ok(WriteState::Committed));
    assert_eq!(found(&index, &s, TEXT, "売上").len(), 2);
    drop(index);

    let index = open(Config {
        batch_bytes: 1,
        ..manual()
    });
    assert_eq!(index.put(A, &f(3)), Ok(WriteState::Committed));
    drop(index);

    let index = open(Config {
        batch_delay: Duration::from_millis(1),
        ..manual()
    });
    index.put(A, &f(4)).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    index.maintain().unwrap();
    assert_eq!(found(&index, &s, TEXT, "売上").len(), 4);
}

#[test]
fn switching_folders_keeps_the_pending_batch() {
    let (_dir, index, s) = setup();
    put(&index, &s, A, &file("a.txt", 1, &["売上"]));
    put(&index, &s, B, &file("b.txt", 1, &["在庫"]));
    assert_eq!(found(&index, &s, TEXT, "売上"), ["a.txt"]);
    index.commit().unwrap();
    assert_eq!(found(&index, &s, TEXT, "在庫"), ["b.txt"]);
}

#[test]
fn oversized_input_is_rejected_without_losing_the_batch() {
    let (_dir, index, s) = setup();
    put(&index, &s, A, &file("a.txt", 1, &["売上"]));
    let big = "a".repeat(MAX_PASSAGE_BYTES + 1);
    let too_large = index.put(A, &file("big.txt", 1, &[&big]));
    assert!(matches!(too_large, Err(IndexError::TooLarge { .. })));
    index.commit().unwrap();
    assert_eq!(found(&index, &s, TEXT, "売上"), ["a.txt"]);

    let query = "あ".repeat(MAX_QUERY_CHARS + 1);
    let request = SearchRequest {
        folders: &[A],
        query: &query,
        target: TEXT,
        limit: 1,
    };
    let result = index.search(&request, &s);
    assert!(matches!(result, Err(IndexError::TooLarge { .. })));
}

#[test]
fn searches_and_writes_run_together() {
    let (_dir, index, s) = setup();
    put(&index, &s, A, &file("fixed.txt", 1, &["売上"]));
    index.commit().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..12u8 {
                put(&index, &s, A, &file("moving.txt", i, &["在庫"]));
                index.commit().unwrap();
                index.erase_deleted().unwrap();
            }
        });
        for _ in 0..100 {
            assert_eq!(found(&index, &s, TEXT, "売上"), ["fixed.txt"]);
        }
    });
    assert_eq!(found(&index, &s, TEXT, "在庫"), ["moving.txt"]);
}

#[test]
fn many_empty_passages_are_limited() {
    let (_dir, index, _s) = setup();
    let many = vec![""; 1_100_000];
    let result = index.put(A, &file("a.txt", 1, &many));
    assert!(matches!(result, Err(IndexError::TooLarge { .. })));
}
