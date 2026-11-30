//! 指定チャンクの読み直し（`SearchService::reread_chunks`・同じ文脈での再生成・#52 の 3/3）。
//!
//! 実 Postgres のみ必要（`STORAGE_TEST_DATABASE_URL`）。authz は台本つきフェイク。
//! 検索を経ない本文の経路なので、検索と同じ二段 authz（pre-filter ＝可読集合とチャンクの
//! authz_tags の照合／post-filter ＝ OpenFGA の file check）と hydrate（org・削除済み）を
//! それぞれ単独で効かせ、落ちたチャンクが使われず件数に数えられることを見る。

// テストコード: pedantic/安全系 lint は本番コードのみ厳格化する方針のため許容する。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::pedantic
)]

mod common;

use std::collections::HashSet;
use std::sync::Arc;

use authz::AuthContext;
use common::{test_ctx, test_ctx_org, FakeEmbedder, FakeReranker, FakeVectorStore, ScriptedAuthz};
use rag::{AuditTrail, RagConfig, SearchService, TantivyFulltext};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::audit::AuditRecorder;
use uuid::Uuid;

async fn pool() -> Option<PgPool> {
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
    Some(pool)
}

fn service(
    pool: &PgPool,
    tmp: &tempfile::TempDir,
    readable_tag: &str,
    denied: HashSet<String>,
) -> SearchService {
    SearchService::new(
        pool.clone(),
        RagConfig::default(),
        Arc::new(FakeEmbedder),
        Arc::new(FakeReranker),
        Arc::new(FakeVectorStore::default()),
        Arc::new(TantivyFulltext::new(tmp.path())),
        Arc::new(ScriptedAuthz {
            readable_folders: vec![readable_tag.to_string()],
            readable_files: vec![],
            denied_files: denied,
        }),
        AuditRecorder::new(pool.clone()),
    )
}

/// file node を作る（`ctx` の org に置く）。
async fn make_file(pool: &PgPool, ctx: &AuthContext, name: &str) -> Uuid {
    let sha = format!("{:0>64}", Uuid::new_v4().simple().to_string());
    sqlx::query(
        "insert into blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount) \
         values ($1, $2, $3, 10, 'text/plain', $4, 1)",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(&sha)
    .bind(format!("{}/{}/{}", ctx.tenant_id(), ctx.org(), sha))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query_scalar(
        "insert into node (org, tenant_id, kind, name, blob_sha256, size_bytes, content_type, \
                           version, created_by, updated_by) \
         values ($1, $2, 'file', $3, $4, 10, 'text/plain', 1, $5, $5) returning id",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(name)
    .bind(&sha)
    .bind(&ctx.principal().id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// rag_chunk を 1 行積み、その ID を返す。
async fn chunk(pool: &PgPool, ctx: &AuthContext, node: Uuid, tag: &str, content: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "insert into rag_chunk \
             (id, tenant_id, org, node_id, version, parent_id, kind, ordinal, page, heading_path, \
              content, char_count, authz_tags, embedding_model_version) \
         values ($1, $2, $3, $4, 1, null, 'leaf', \
                 (select count(*) from rag_chunk where node_id = $4), null, '{}', $5, 1, $6, \
                 'fake-model')",
    )
    .bind(id)
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(node)
    .bind(content)
    .bind(vec![tag.to_string()])
    .execute(pool)
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn reread_keeps_order_and_drops_what_is_no_longer_readable() {
    let Some(pool) = pool().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let ctx = test_ctx(&tenant, "alice");
    let tag = ctx
        .ns()
        .folder(&Uuid::new_v4().to_string())
        .as_str()
        .to_string();
    let other_tag = ctx
        .ns()
        .folder(&Uuid::new_v4().to_string())
        .as_str()
        .to_string();

    let readable = make_file(&pool, &ctx, "規程.pdf").await;
    let revoked = make_file(&pool, &ctx, "外された.pdf").await;
    let outside = make_file(&pool, &ctx, "可読集合の外.pdf").await;
    let deleted = make_file(&pool, &ctx, "削除済み.pdf").await;
    let other_org_ctx = test_ctx_org(&tenant, "alice", "other-org");
    let other_org = make_file(&pool, &other_org_ctx, "別組織.pdf").await;

    let first = chunk(&pool, &ctx, readable, &tag, "一つ目").await;
    let second = chunk(&pool, &ctx, readable, &tag, "二つ目").await;
    // post-filter（OpenFGA の file check）だけで落ちる。
    let by_fga = chunk(&pool, &ctx, revoked, &tag, "権限が外れた").await;
    // pre-filter（可読集合の照合）だけで落ちる（OpenFGA は通す）。
    let by_tags = chunk(&pool, &ctx, outside, &other_tag, "タグの外").await;
    // hydrate（削除済み）だけで落ちる。
    let by_delete = chunk(&pool, &ctx, deleted, &tag, "消えた").await;
    sqlx::query("update node set deleted_at = now() where id = $1")
        .bind(deleted)
        .execute(&pool)
        .await
        .unwrap();
    // 別 org のチャンク（同じテナント）。
    let by_org = chunk(&pool, &other_org_ctx, other_org, &tag, "別組織").await;
    // 再索引で置き換わった（もう無い）チャンク。
    let gone = Uuid::new_v4();

    let tmp = tempfile::tempdir().unwrap();
    let denied: HashSet<String> = [ctx.ns().file(&revoked.to_string()).as_str().to_string()]
        .into_iter()
        .collect();
    let search = service(&pool, &tmp, &tag, denied);
    let message = Uuid::new_v4();
    let out = search
        .reread_chunks(
            &ctx,
            &[
                second, by_fga, first, by_tags, by_delete, by_org, gone, second,
            ],
            AuditTrail::for_answer(Some("trace-reread"), Uuid::new_v4(), message),
        )
        .await
        .unwrap();

    let got: Vec<(Uuid, &str)> = out
        .results
        .iter()
        .map(|r| (r.chunk_id, r.content.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![(second, "二つ目"), (first, "一つ目")],
        "要求の順を保ち、重複は 1 件だけ"
    );
    assert_eq!(out.results[0].file_name, "規程.pdf");
    assert_eq!(out.results[0].version, 1);
    assert_eq!(out.dropped, 5, "FGA・タグ・削除・別 org・消えたの 5 件");

    // 読み直しは監査に残る（読めたチャンクと落ちた件数・回答の ID）。
    let metadata: serde_json::Value = sqlx::query_scalar(
        "select metadata from audit_log \
         where tenant_id = $1 and action = 'rag.doc_read' and object_type = 'answer_context' \
           and object_id = $2 and trace_id = 'trace-reread'",
    )
    .bind(ctx.tenant_id())
    .bind(message.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        metadata["cited_chunk_ids"],
        serde_json::json!([second, first])
    );
    assert_eq!(metadata["dropped"], 5);
    assert_eq!(metadata["message_id"], serde_json::json!(message));
}

#[tokio::test]
async fn reread_of_nothing_reads_nothing() {
    let Some(pool) = pool().await else { return };
    let ctx = test_ctx(&format!("t-{}", Uuid::new_v4().simple()), "alice");
    let tmp = tempfile::tempdir().unwrap();
    let search = service(&pool, &tmp, "folder:none", HashSet::new());
    let out = search
        .reread_chunks(&ctx, &[], AuditTrail::default())
        .await
        .unwrap();
    assert!(out.results.is_empty());
    assert_eq!(out.dropped, 0);
}

/// 件数で打ち切らない: 200 件を超える控えでも、読めるチャンクは全部、要求の順で返る。
#[tokio::test]
async fn reread_does_not_cap_readable_chunks() {
    let Some(pool) = pool().await else { return };
    let ctx = test_ctx(&format!("t-{}", Uuid::new_v4().simple()), "alice");
    let tag = ctx
        .ns()
        .folder(&Uuid::new_v4().to_string())
        .as_str()
        .to_string();
    let file = make_file(&pool, &ctx, "大きな規程.pdf").await;
    let mut ids = Vec::new();
    for i in 0..230 {
        ids.push(chunk(&pool, &ctx, file, &tag, &format!("節 {i}")).await);
    }
    ids.reverse();
    let gone = Uuid::new_v4();
    let mut wanted = ids.clone();
    wanted.push(gone);
    let tmp = tempfile::tempdir().unwrap();
    let search = service(&pool, &tmp, &tag, HashSet::new());
    let out = search
        .reread_chunks(&ctx, &wanted, AuditTrail::default())
        .await
        .unwrap();
    let got: Vec<Uuid> = out.results.iter().map(|r| r.chunk_id).collect();
    assert_eq!(got, ids, "230 件とも読め、要求の順を保つ");
    assert_eq!(out.dropped, 1, "消えた 1 件だけ");
}
