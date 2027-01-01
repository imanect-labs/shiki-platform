//! オブジェクトストアの削除を呼ぶ場所の見張り。
//!
//! バックアップの hold を見ずに blob の本体を消す経路が増えると、復元した DB が指す本体が欠ける。呼び出しを
//! 足したら、ここで落ちる。hold（`BlobStorage::hold_backup`）との関係を確かめてから、理由と一緒に一覧へ足す。
//!
//! 字句の検査なので、`store` で終わる名前を通した呼び出しだけを数える（`self.store.delete(..)` など）。

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// （`crates/` からのパス, 呼び出しの数, hold を破らない理由）。
const ALLOWED: &[(&str, usize, &str)] = &[
    (
        "storage/src/blob_storage/reclaim.rs",
        1,
        "組織のロックの中で hold を見てから消す（完全削除の片付けはすべてここ）",
    ),
    (
        "storage/src/blob_storage/gc.rs",
        2,
        "組織のロックの中で hold を見てから消す",
    ),
    (
        "storage/src/blob_storage/namespace.rs",
        1,
        "テナント移行は hold があると始まらず、終わるまで hold を取れない",
    ),
    (
        "storage/src/service/admin.rs",
        1,
        "テナント撤去は hold があると始まらず、終わるまで hold を取れない",
    ),
    (
        "storage/src/service/finalize.rs",
        7,
        "staging / incoming だけを消す（版は指さない）",
    ),
    (
        "storage/src/service/upload_gc.rs",
        2,
        "staging / incoming だけを消す（版は指さない）",
    ),
    (
        "api/src/bin/shiki-admin.rs",
        1,
        "データプレーンを止めて行うテナント移行の旧キー",
    ),
    (
        "app-platform/src/install_ops.rs",
        1,
        "オブジェクトストアではない（アーティファクトの行の削除）",
    ),
];

const CALLS: &[&str] = &["store.delete(", "store.delete_batch("];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs")
            && !path.to_string_lossy().ends_with("_tests.rs")
        {
            out.push(path);
        }
    }
}

/// 行コメントと空白を除いて数える（整形の改行で数が変わらない）。
fn count_calls(source: &str) -> usize {
    let code: String = source
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(str::chars)
        .filter(|c| !c.is_whitespace())
        .collect();
    CALLS.iter().map(|c| code.matches(c).count()).sum()
}

#[test]
fn object_deletes_stay_in_reviewed_places() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    let found: BTreeMap<String, usize> = files
        .iter()
        .filter_map(|path| {
            let n = count_calls(&std::fs::read_to_string(path).unwrap());
            let name = path.strip_prefix(crates).unwrap().to_string_lossy();
            (n > 0).then(|| (name.into_owned(), n))
        })
        .collect();
    let allowed: BTreeMap<String, usize> = ALLOWED
        .iter()
        .map(|(path, n, _)| ((*path).to_owned(), *n))
        .collect();
    assert_eq!(
        found, allowed,
        "オブジェクトストアの削除を呼ぶ場所が変わりました。バックアップの hold を破らないことを確かめて ALLOWED を直してください"
    );
}

#[test]
fn counts_calls_across_line_breaks_and_skips_comments() {
    assert_eq!(
        count_calls(
            "self.store\n    .delete(&k).await;\n// store.delete(x)\nself.store.delete_batch(&v)"
        ),
        2
    );
    assert_eq!(count_calls("self.sessions.delete(a)"), 0);
}
