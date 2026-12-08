//! `POST /search` の本体（[`super::respond`]）の結合テスト。
//!
//! 実 Postgres のみ必要（`STORAGE_TEST_DATABASE_URL`）。`rag::SearchService` の依存は rag の
//! 結合テストと同じフェイク（`crates/rag/tests/common`）。
//!
//! - ゼロ件の検索で `rag.search.results{outcome=zero, reason, source=api}` が計上される。
//! - 権限の無い文書だけがある（all_denied）ときの応答（debug なし）は、文書が無い
//!   （no_candidates）ときと同じ。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::pedantic)]

#[path = "../../../rag/tests/common/mod.rs"]
mod rag_common;
#[path = "../../../rag/tests/common/telemetry.rs"]
mod telemetry;

use std::collections::HashSet;
use std::sync::Arc;

use authz::AuthContext;
use rag::{RagConfig, SearchRequest, SearchService, TantivyFulltext};
use rag_common::{seed_doc, test_ctx, FakeEmbedder, FakeReranker, FakeVectorStore, ScriptedAuthz};
use sqlx::postgres::PgPoolOptions;
use storage::audit::AuditRecorder;
use uuid::Uuid;

const QUERY: &str = "本文";

struct Env {
    search: SearchService,
    ctx: AuthContext,
    dir: std::path::PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// `deny_seeded` なら文書を 2 件積んで両方を post-filter で拒否する。そうでなければ文書なし。
async fn setup(deny_seeded: bool) -> Option<Env> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    let ctx = test_ctx(&format!("t-{}", Uuid::new_v4().simple()), "alice");
    let folder_tag = ctx.ns().folder("shared").as_str().to_string();
    let vector = Arc::new(FakeVectorStore::default());
    let mut denied = HashSet::new();
    if deny_seeded {
        for (name, w) in [("secret-a", 0.9), ("secret-b", 0.8)] {
            let id = seed_doc(&pool, &ctx, &vector, &folder_tag, name, QUERY, w).await;
            denied.insert(ctx.ns().file(&id.to_string()).as_str().to_string());
        }
    }
    let dir = std::env::temp_dir().join(format!("search-route-{}", Uuid::new_v4().simple()));
    let search = SearchService::new(
        pool.clone(),
        RagConfig {
            enabled: true,
            ..RagConfig::default()
        },
        Arc::new(FakeEmbedder),
        Arc::new(FakeReranker),
        vector as _,
        Arc::new(TantivyFulltext::new(&dir)),
        Arc::new(ScriptedAuthz {
            readable_folders: vec![folder_tag],
            readable_files: vec![],
            denied_files: denied,
        }),
        AuditRecorder::new(pool),
    );
    Some(Env { search, ctx, dir })
}

fn request(debug: bool) -> SearchRequest {
    SearchRequest {
        query: QUERY.into(),
        top_k: Some(5),
        mode: None,
        debug,
    }
}

#[tokio::test]
async fn all_denied_response_equals_no_candidates_and_both_are_counted() {
    let Some(denied) = setup(true).await else {
        return;
    };
    let Some(empty) = setup(false).await else {
        return;
    };
    telemetry::install_meter();
    let trace = Some("4bf92f3577b34da6a3ce929d0e0e4736");

    let before = telemetry::search_results("zero", "all_denied", "api");
    let d = super::respond(&denied.search, &denied.ctx, trace, &request(false))
        .await
        .unwrap();
    assert_eq!(
        telemetry::search_results("zero", "all_denied", "api"),
        before + 1
    );

    let before = telemetry::search_results("zero", "no_candidates", "api");
    let e = super::respond(&empty.search, &empty.ctx, trace, &request(false))
        .await
        .unwrap();
    assert_eq!(
        telemetry::search_results("zero", "no_candidates", "api"),
        before + 1
    );

    // 応答（debug なし）は区別できない。
    assert!(d.debug.is_none());
    assert_eq!(
        serde_json::to_value(&d).unwrap(),
        serde_json::to_value(&e).unwrap()
    );

    // debug を要求したときだけ各段の件数が載る（従来どおり）。
    let with_debug = super::respond(&denied.search, &denied.ctx, trace, &request(true))
        .await
        .unwrap();
    assert_eq!(with_debug.debug.unwrap().authz_denied_chunks, 2);
}
