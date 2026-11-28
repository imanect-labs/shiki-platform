//! 取りこぼしの診断（`SearchService::diagnose`）の検証。
//!
//! 実 Postgres のみ必要（`STORAGE_TEST_DATABASE_URL`）。authz は台本フェイク（ScriptedAuthz）。
//! - 索引の状態（未索引・処理中・失敗）を段階として返す
//! - 検索の段（取得の窓の外・rerank の下限・top_k の外・結果に入った）を順位とスコア付きで返す
//! - 本人が読めない文書・別 org の文書がひとつでもあれば、何も調べずに `Unreadable`
//! - 監査には検索語を HMAC でだけ残し、本文・検索語そのものは残さない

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
use common::{fake_vector, test_ctx, FakeEmbedder, FakeReranker, FakeVectorStore, ScriptedAuthz};
use rag::vector_store::{ChunkPoint, VectorStore};
use rag::{
    AuditTrail, DiagnoseOutcome, FileDiagnosis, MissStage, RagConfig, SearchService,
    TantivyFulltext,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::audit::AuditRecorder;
use uuid::Uuid;

const QUERY: &str = "四半期売上";

struct Env {
    pool: PgPool,
    ctx: AuthContext,
    folder_tag: String,
    vector: Arc<FakeVectorStore>,
    _tmp: tempfile::TempDir,
}

async fn setup() -> Option<Env> {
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
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let ctx = test_ctx(&tenant, "alice");
    let folder_tag = ctx.ns().folder("shared").as_str().to_string();
    Some(Env {
        pool,
        ctx,
        folder_tag,
        vector: Arc::new(FakeVectorStore::default()),
        _tmp: tempfile::tempdir().unwrap(),
    })
}

fn service(env: &Env, denied: &[Uuid], config: RagConfig) -> SearchService {
    let authz = ScriptedAuthz {
        readable_folders: vec![env.folder_tag.clone()],
        readable_files: vec![],
        denied_files: denied
            .iter()
            .map(|id| env.ctx.ns().file(&id.to_string()).as_str().to_string())
            .collect::<HashSet<_>>(),
    };
    SearchService::new(
        env.pool.clone(),
        config,
        Arc::new(FakeEmbedder),
        Arc::new(FakeReranker),
        Arc::clone(&env.vector) as _,
        Arc::new(TantivyFulltext::new(env._tmp.path())),
        Arc::new(authz),
        AuditRecorder::new(env.pool.clone()),
    )
}

fn config(top_k: usize, min: Option<f32>) -> RagConfig {
    RagConfig {
        enabled: true,
        default_top_k: top_k,
        rerank_pool: 8,
        min_rerank_score: min,
        ..RagConfig::default()
    }
}

/// file の node を作る（`org` を変えると同じテナントの別組織の文書になる）。
async fn seed_node(env: &Env, name: &str, org: &str) -> Uuid {
    let ctx = &env.ctx;
    let sha = format!("{:0>64}", Uuid::new_v4().simple().to_string());
    sqlx::query(
        "insert into blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount) \
         values ($1, $2, $3, 10, 'text/plain', $4, 1)",
    )
    .bind(ctx.tenant_id())
    .bind(org)
    .bind(&sha)
    .bind(format!("{}/{}/{}", ctx.tenant_id(), org, sha))
    .execute(&env.pool)
    .await
    .unwrap();
    sqlx::query_scalar(
        "insert into node (org, tenant_id, kind, name, blob_sha256, size_bytes, content_type, \
                           created_by, updated_by) \
         values ($1, $2, 'file', $3, $4, 10, 'text/plain', $5, $5) returning id",
    )
    .bind(org)
    .bind(ctx.tenant_id())
    .bind(name)
    .bind(&sha)
    .bind(&ctx.principal().id)
    .fetch_one(&env.pool)
    .await
    .unwrap()
}

/// 索引済みの文書（rag_chunk の行。`weight` が Some ならベクタも積む）。
/// 本文は「{name} の本文」で、FakeReranker は質問と共有する文字数をスコアにする。
async fn seed_indexed(env: &Env, name: &str, weight: Option<f32>) -> Uuid {
    let ctx = &env.ctx;
    let node_id = seed_node(env, name, ctx.org()).await;
    let chunk_id = Uuid::new_v5(&node_id, b"leaf-0");
    let tags = vec![
        ctx.ns().file(&node_id.to_string()).as_str().to_string(),
        env.folder_tag.clone(),
    ];
    sqlx::query(
        "insert into rag_chunk \
             (id, tenant_id, org, node_id, version, parent_id, kind, ordinal, page, heading_path, \
              content, char_count, authz_tags, embedding_model_version) \
         values ($1, $2, $3, $4, 1, null, 'leaf', 0, 1, '{}', $5, 10, $6, 'fake-model')",
    )
    .bind(chunk_id)
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(node_id)
    .bind(format!("{name} の本文"))
    .bind(&tags)
    .execute(&env.pool)
    .await
    .unwrap();
    if let Some(w) = weight {
        let q = fake_vector(QUERY);
        env.vector
            .upsert(
                ctx,
                &[ChunkPoint {
                    chunk_id,
                    node_id,
                    version: 1,
                    vector: q.iter().map(|x| x * w).collect(),
                    authz_tags: tags,
                }],
            )
            .await
            .unwrap();
    }
    node_id
}

async fn seed_job(env: &Env, node_id: Uuid, status: &str) {
    sqlx::query(
        "insert into rag_ingest_job (tenant_id, org, node_id, version, op, status) \
         values ($1, $2, $3, 1, 'upsert', $4)",
    )
    .bind(env.ctx.tenant_id())
    .bind(env.ctx.org())
    .bind(node_id)
    .bind(status)
    .execute(&env.pool)
    .await
    .unwrap();
}

fn done(o: DiagnoseOutcome) -> Vec<FileDiagnosis> {
    match o {
        DiagnoseOutcome::Done(v) => v,
        DiagnoseOutcome::Unreadable => panic!("読める文書だけなのに Unreadable"),
    }
}

#[tokio::test]
async fn reports_the_search_stage_with_rank_and_score() {
    let Some(env) = setup().await else { return };
    // rerank のスコア = 質問（四半期売上）と共有する文字数。
    let included = seed_indexed(&env, "四半期売上まとめ", Some(0.9)).await; // 5
    let outside_top_k = seed_indexed(&env, "四半期の売", Some(0.8)).await; // 4
    let below_min = seed_indexed(&env, "議事録", Some(0.95)).await; // 0
    let not_retrieved = seed_indexed(&env, "四半期売上の詳細", None).await; // 索引はあるが窓に無い
    let svc = service(&env, &[], config(1, Some(1.0)));

    let got = done(
        svc.diagnose(
            &env.ctx,
            QUERY,
            &[included, outside_top_k, below_min, not_retrieved],
            AuditTrail::from(Some("trace-diag")),
        )
        .await
        .unwrap(),
    );
    let ids: Vec<Uuid> = got.iter().map(|d| d.file_id).collect();
    assert_eq!(
        ids,
        [included, outside_top_k, below_min, not_retrieved],
        "入力の順"
    );

    assert_eq!(got[0].stage, MissStage::Included);
    assert_eq!(got[0].rerank_rank, Some(1));
    assert_eq!(got[0].score, Some(5.0));
    assert_eq!(got[0].dense_rank, Some(2), "dense では議事録が 1 位");

    assert_eq!(got[1].stage, MissStage::OutsideTopK, "top_k=1 の外");
    assert_eq!(got[1].rerank_rank, Some(2));

    assert_eq!(got[2].stage, MissStage::BelowMinScore);
    assert_eq!(got[2].dense_rank, Some(1));
    assert_eq!(got[2].score, Some(0.0));

    assert_eq!(got[3].stage, MissStage::NotRetrieved);
    assert_eq!(got[3].dense_rank, None);
    assert_eq!(got[3].rerank_rank, None);
}

#[tokio::test]
async fn reports_index_state_when_the_file_has_no_chunks() {
    let Some(env) = setup().await else { return };
    let indexing = seed_node(&env, "処理中", env.ctx.org()).await;
    seed_job(&env, indexing, "running").await;
    let failed = seed_node(&env, "失敗", env.ctx.org()).await;
    seed_job(&env, failed, "dead").await;
    let missing = seed_node(&env, "未索引", env.ctx.org()).await;
    let svc = service(&env, &[], config(5, None));

    let got = done(
        svc.diagnose(
            &env.ctx,
            QUERY,
            &[indexing, failed, missing, indexing],
            AuditTrail::default(),
        )
        .await
        .unwrap(),
    );
    let stages: Vec<MissStage> = got.iter().map(|d| d.stage).collect();
    assert_eq!(
        stages,
        [
            MissStage::Indexing,
            MissStage::IndexFailed,
            MissStage::NotIndexed
        ],
        "重複は除く"
    );
    assert!(got
        .iter()
        .all(|d| d.score.is_none() && d.dense_rank.is_none()));
}

#[tokio::test]
async fn unreadable_or_other_org_file_stops_the_whole_diagnosis() {
    let Some(env) = setup().await else { return };
    let readable = seed_indexed(&env, "四半期売上まとめ", Some(0.9)).await;
    let denied = seed_indexed(&env, "人事評価", Some(0.9)).await;
    let other_org = seed_node(&env, "別組織", "other-org").await;
    let svc = service(&env, &[denied], config(5, None));

    let audits_before = audit_count(&env).await;
    for files in [
        vec![readable, denied],
        vec![other_org],
        vec![Uuid::new_v4()],
    ] {
        let got = svc
            .diagnose(&env.ctx, QUERY, &files, AuditTrail::default())
            .await
            .unwrap();
        assert_eq!(got, DiagnoseOutcome::Unreadable, "{files:?}");
    }
    assert_eq!(
        audit_count(&env).await,
        audits_before,
        "読めない文書があれば診断しない（監査も残さない）"
    );
    // 件数の範囲外は設定エラー。
    assert!(svc
        .diagnose(&env.ctx, QUERY, &[], AuditTrail::default())
        .await
        .is_err());
}

#[tokio::test]
async fn audit_keeps_only_the_query_hmac_and_stages() {
    let Some(env) = setup().await else { return };
    let file = seed_indexed(&env, "四半期売上まとめ", Some(0.9)).await;
    let svc = service(&env, &[], config(5, None));
    let (thread, message) = (Uuid::new_v4(), Uuid::new_v4());
    done(
        svc.diagnose(
            &env.ctx,
            QUERY,
            &[file],
            AuditTrail::for_answer(Some("trace-a"), thread, message),
        )
        .await
        .unwrap(),
    );
    let (action, trace, metadata): (String, Option<String>, serde_json::Value) = sqlx::query_as(
        "select action, trace_id, metadata from audit_log \
         where tenant_id = $1 and action = 'rag.diagnose'",
    )
    .bind(env.ctx.tenant_id())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(action, "rag.diagnose");
    assert_eq!(trace.as_deref(), Some("trace-a"));
    assert_eq!(metadata["expected"][0]["file_id"], serde_json::json!(file));
    assert_eq!(metadata["expected"][0]["stage"], "included");
    assert_eq!(metadata["message_id"], serde_json::json!(message));
    let text = metadata.to_string();
    assert!(!text.contains(QUERY), "検索語そのものは残さない: {text}");
    assert!(!text.contains("の本文"), "本文は残さない: {text}");
    // 診断は引用として記録しない（rag.search の監査行を作らない）。
    let searches: i64 = sqlx::query_scalar(
        "select count(*) from audit_log where tenant_id = $1 and action = 'rag.search'",
    )
    .bind(env.ctx.tenant_id())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(searches, 0);
}

async fn audit_count(env: &Env) -> i64 {
    sqlx::query_scalar("select count(*) from audit_log where tenant_id = $1")
        .bind(env.ctx.tenant_id())
        .fetch_one(&env.pool)
        .await
        .unwrap()
}
