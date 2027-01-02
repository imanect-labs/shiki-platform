//! オブジェクトストアの削除を呼ぶ場所の見張り。
//!
//! バックアップの hold を見ずに blob の本体を消す経路が増えると、復元した DB が指す本体が欠ける。呼び出しを
//! 足したら、ここで落ちる。hold（`BlobStorage::hold_backup`）との関係を確かめてから、理由と一緒に一覧へ足す。
//!
//! 字句の検査で、受け手の名前は見ない。`x.delete(..)`・`x.delete_batch(..)`・`Trait::delete(..)` をすべて数え、
//! 別の型の同名のメソッドは [`OTHER_TYPES`] で除く。HTTP の経路の登録（`.delete(path::handler)`）は引数の形で除く。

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
        "テナント移行の旧キー。`--from` は hold があると始まらない。`--legacy` は hold を見ないので、\
         バックアップと同時に実行しない（データプレーンを止めて行う）",
    ),
];

/// オブジェクトストアではない受け手（`crates/` からのパスの先頭, 呼び出しの直前の字句, 何か）。
const OTHER_TYPES: &[(&str, &str, &str)] = &[
    ("", "self.http", "HTTP クライアント"),
    ("api/", "state.sessions", "セッションストア"),
    ("api/", "state.artifacts", "アーティファクトの台帳"),
    (
        "api/src/routes/secrets.rs",
        "store(&state)?",
        "シークレットの台帳",
    ),
    (
        "agent-core/src/tools/",
        "self.workspace",
        "作業フォルダ（StorageService を通る）",
    ),
    (
        "agent-core/src/tools/fs_append.rs",
        "self.0",
        "作業フォルダのテスト用の包み",
    ),
    (
        "chat/src/workspace.rs",
        "self.resolved(ctx).await?",
        "作業フォルダ",
    ),
    (
        "app-platform/src/client_repair.rs",
        "oauth",
        "OAuth クライアントの管理",
    ),
    (
        "app-platform/src/install_ops.rs",
        "store",
        "アーティファクトの台帳",
    ),
    ("data/src/index/write.rs", "batch", "索引の更新のまとめ"),
    ("desktop-index/src/", "", "端末の中の索引のファイル"),
    ("storage/src/object_store/", "", "ObjectStore の実装"),
];

const METHODS: &[&str] = &["delete(", "delete_batch("];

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
fn count_calls(path: &str, source: &str) -> usize {
    let code: String = source
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(str::chars)
        .filter(|c| !c.is_whitespace())
        .collect();
    METHODS
        .iter()
        .flat_map(|method| code.match_indices(method).map(move |(at, _)| (at, *method)))
        .filter(|(at, method)| {
            let before = &code[..*at];
            if before.ends_with("::") {
                return !is_route(&code[at + method.len()..]);
            }
            before.strip_suffix('.').is_some_and(|receiver| {
                !is_route(&code[at + method.len()..])
                    && !OTHER_TYPES
                        .iter()
                        .any(|(p, r, _)| path.starts_with(p) && receiver.ends_with(r))
            })
        })
        .count()
}

/// 引数が関数のパスだけか（`routes::files::delete_file)`）。オブジェクトのキーは参照なので、この形にならない。
fn is_route(args: &str) -> bool {
    args.split_once(')').is_some_and(|(arg, _)| {
        arg.contains("::")
            && arg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
    })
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
            let name = path.strip_prefix(crates).unwrap().to_string_lossy();
            let n = count_calls(&name, &std::fs::read_to_string(path).unwrap());
            (n > 0).then(|| (name.into_owned(), n))
        })
        .collect();
    let allowed: BTreeMap<String, usize> = ALLOWED
        .iter()
        .map(|(path, n, _)| ((*path).to_owned(), *n))
        .collect();
    assert_eq!(
        found, allowed,
        "オブジェクトストアの削除を呼ぶ場所が変わりました。バックアップの hold を破らないことを確かめて ALLOWED を直してください（別の型の delete なら OTHER_TYPES へ）"
    );
}

#[test]
fn finds_calls_whatever_the_receiver_is() {
    for call in [
        "self.store\n    .delete(&k).await;",
        "self.store.delete_batch(&v)",
        "let objects = &self.store; objects.delete(&key).await",
        "ObjectStore::delete(self.store.as_ref(), &key).await",
        "<dyn ObjectStore>::delete_batch(&*s, &keys)",
        "self.object_store().delete(key)",
    ] {
        assert_eq!(count_calls("storage/src/x.rs", call), 1, "{call}");
    }
}

#[test]
fn skips_comments_routes_and_other_types() {
    for other in [
        "// store.delete(x)",
        "get(files::get_file).delete(routes::files::delete_file)",
        "axum::routing::delete(routes::files::delete_file)",
        "self.http.delete(url)",
        "self.soft_delete(id)",
    ] {
        assert_eq!(count_calls("api/src/x.rs", other), 0, "{other}");
    }
}
