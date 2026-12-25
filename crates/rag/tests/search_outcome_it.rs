//! 実際の検索でゼロ件・少数件の理由の分類（`SearchOutput::outcome`）を確かめる。
//!
//! 実 Postgres のみ必要（`STORAGE_TEST_DATABASE_URL`）。authz・埋め込み・reranker・ベクタ索引は
//! フェイクで、各理由の状況（文書なし・権限なし・実体削除済み・下限で全落ち・可読集合が空・
//! 埋め込み縮退）を作る。分類は観測用で、検索結果そのものは既存テストが固定している。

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

use async_trait::async_trait;
use authz::AuthContext;
use common::{fake_vector, test_ctx, FakeEmbedder, FakeReranker, FakeVectorStore, ScriptedAuthz};
use rag::embedding::{EmbedInput, EmbedResponse, EmbeddingProvider};
use rag::search_outcome::ZeroReason;
use rag::vector_store::{ChunkPoint, VectorStore};
use rag::{
    Outcome, RagConfig, RagError, SearchMode, SearchOutcome, SearchScope, SearchService,
    TantivyFulltext,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::audit::AuditRecorder;
use uuid::Uuid;

const QUERY: &str = "本文";

struct Env {
    pool: PgPool,
    ctx: AuthContext,
    vector: Arc<FakeVectorStore>,
    folder_tag: String,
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
        vector: Arc::new(FakeVectorStore::default()),
        folder_tag,
        _tmp: tempfile::tempdir().unwrap(),
    })
}

/// 埋め込みがベクトルを返さない（縮退）フェイク。
struct EmptyEmbedder;

#[async_trait]
impl EmbeddingProvider for EmptyEmbedder {
    async fn embed(
        &self,
        _ctx: &AuthContext,
        _input: EmbedInput,
        _texts: &[String],
    ) -> Result<EmbedResponse, RagError> {
        Ok(EmbedResponse {
            vectors: Vec::new(),
            model_version: "fake-model".into(),
            dimension: 8,
        })
    }

    fn model_version(&self) -> &str {
        "fake-model"
    }
}

fn readable(env: &Env) -> ScriptedAuthz {
    ScriptedAuthz {
        readable_folders: vec![env.folder_tag.clone()],
        readable_files: vec![],
        denied_files: HashSet::new(),
    }
}

fn config() -> RagConfig {
    RagConfig {
        enabled: true,
        ..RagConfig::default()
    }
}

fn service_with(
    env: &Env,
    authz: ScriptedAuthz,
    config: RagConfig,
    embedder: Arc<dyn EmbeddingProvider>,
) -> SearchService {
    SearchService::new(
        env.pool.clone(),
        config,
        embedder,
        Arc::new(FakeReranker),
        Arc::clone(&env.vector) as _,
        Arc::new(TantivyFulltext::new(env._tmp.path())),
        Arc::new(authz),
        AuditRecorder::new(env.pool.clone()),
    )
}

fn service(env: &Env, authz: ScriptedAuthz, config: RagConfig) -> SearchService {
    service_with(env, authz, config, Arc::new(FakeEmbedder))
}

/// node＋rag_chunk 行を直接作り、FakeVectorStore にクエリと内積 `weight` のベクタを積む。
/// 本文は `"<name> の本文"`（FakeReranker は [`QUERY`] と共通の文字数で採点する）。
async fn seed(env: &Env, name: &str, weight: f32) -> Uuid {
    let ctx = &env.ctx;
    let sha = format!("{:0>64}", Uuid::new_v4().simple().to_string());
    sqlx::query(
        "insert into blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount) \
         values ($1, $2, $3, 10, 'text/plain', $4, 1)",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(&sha)
    .bind(format!("{}/{}/{}", ctx.tenant_id(), ctx.org(), sha))
    .execute(&env.pool)
    .await
    .unwrap();
    let node_id: Uuid = sqlx::query_scalar(
        "insert into node (org, tenant_id, kind, name, blob_sha256, size_bytes, content_type, \
                           created_by, updated_by) \
         values ($1, $2, 'file', $3, $4, 10, 'text/plain', $5, $5) returning id",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(name)
    .bind(&sha)
    .bind(&ctx.principal().id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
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
    env.vector
        .upsert(
            ctx,
            &[ChunkPoint {
                chunk_id,
                node_id,
                version: 1,
                vector: fake_vector(QUERY).iter().map(|x| x * weight).collect(),
                authz_tags: tags,
            }],
        )
        .await
        .unwrap();
    node_id
}

async fn classify(svc: &SearchService, env: &Env, query: &str, top_k: u32) -> SearchOutcome {
    let out = svc
        .search(&env.ctx, query, Some(top_k), SearchMode::Dense, None, None)
        .await
        .unwrap();
    out.outcome(top_k as usize)
}

fn zero(reason: ZeroReason) -> SearchOutcome {
    SearchOutcome {
        outcome: Outcome::Zero,
        reason: Some(reason),
    }
}

#[tokio::test]
async fn no_documents_is_no_candidates() {
    let Some(env) = setup().await else { return };
    let svc = service(&env, readable(&env), config());
    assert_eq!(
        classify(&svc, &env, QUERY, 5).await,
        zero(ZeroReason::NoCandidates)
    );
}

#[tokio::test]
async fn only_unreadable_documents_is_all_denied() {
    let Some(env) = setup().await else { return };
    let a = seed(&env, "secret-a", 0.9).await;
    let b = seed(&env, "secret-b", 0.8).await;
    let authz = ScriptedAuthz {
        denied_files: [a, b]
            .iter()
            .map(|id| env.ctx.ns().file(&id.to_string()).as_str().to_string())
            .collect(),
        ..readable(&env)
    };
    let svc = service(&env, authz, config());
    assert_eq!(
        classify(&svc, &env, QUERY, 5).await,
        zero(ZeroReason::AllDenied)
    );
}

#[tokio::test]
async fn index_left_after_node_deleted_is_stale_index() {
    let Some(env) = setup().await else { return };
    let node = seed(&env, "old-minutes", 0.9).await;
    sqlx::query("update node set deleted_at = now() where id = $1")
        .bind(node)
        .execute(&env.pool)
        .await
        .unwrap();
    let svc = service(&env, readable(&env), config());
    assert_eq!(
        classify(&svc, &env, QUERY, 5).await,
        zero(ZeroReason::StaleIndex)
    );
}

#[tokio::test]
async fn all_cut_by_min_rerank_score_is_below_min_score() {
    let Some(env) = setup().await else { return };
    seed(&env, "doc-a", 0.9).await;
    seed(&env, "doc-b", 0.8).await;
    // FakeReranker のスコアは共通の文字数（ここでは 2）なので、下限 100 で全部落ちる。
    let cfg = RagConfig {
        min_rerank_score: Some(100.0),
        ..config()
    };
    let svc = service(&env, readable(&env), cfg);
    assert_eq!(
        classify(&svc, &env, QUERY, 5).await,
        zero(ZeroReason::BelowMinScore)
    );
}

#[tokio::test]
async fn empty_readable_set_is_no_readable() {
    let Some(env) = setup().await else { return };
    seed(&env, "doc-a", 0.9).await;
    let authz = ScriptedAuthz {
        readable_folders: vec![],
        ..readable(&env)
    };
    let svc = service(&env, authz, config());
    assert_eq!(
        classify(&svc, &env, QUERY, 5).await,
        zero(ZeroReason::NoReadable)
    );
}

#[tokio::test]
async fn empty_scope_intersection_is_no_readable() {
    let Some(env) = setup().await else { return };
    seed(&env, "doc-a", 0.9).await;
    let svc = service(&env, readable(&env), config());
    // 知識スコープと絞り込みが別々のファイルだけ → 交差は空で、検索せずに 0 件。
    let base = SearchScope {
        folders: vec![],
        files: vec![Uuid::new_v4()],
    };
    let narrow = SearchScope {
        folders: vec![],
        files: vec![Uuid::new_v4()],
    };
    let out = svc
        .search_narrowed(
            &env.ctx,
            QUERY,
            Some(5),
            SearchMode::Hybrid,
            Some(&base),
            &narrow,
            None,
        )
        .await
        .unwrap();
    assert!(out.debug.scope_empty);
    assert_eq!(out.outcome(5), zero(ZeroReason::NoReadable));
}

#[tokio::test]
async fn embedding_without_vector_is_degraded() {
    let Some(env) = setup().await else { return };
    seed(&env, "doc-a", 0.9).await;
    let svc = service_with(&env, readable(&env), config(), Arc::new(EmptyEmbedder));
    let out = svc
        .search(&env.ctx, QUERY, Some(5), SearchMode::Hybrid, None, None)
        .await
        .unwrap();
    assert!(out.debug.embedding_degraded);
    assert_eq!(out.outcome(5), zero(ZeroReason::Degraded));
}

#[tokio::test]
async fn keyword_mode_without_vector_is_not_degraded() {
    let Some(env) = setup().await else { return };
    let svc = service_with(&env, readable(&env), config(), Arc::new(EmptyEmbedder));
    let out = svc
        .search(&env.ctx, QUERY, Some(5), SearchMode::Keyword, None, None)
        .await
        .unwrap();
    assert!(
        !out.debug.embedding_degraded,
        "keyword 単独は埋め込みを使わない"
    );
    assert_eq!(out.outcome(5), zero(ZeroReason::NoCandidates));
}

#[tokio::test]
async fn hit_and_low_boundaries_on_real_search() {
    let Some(env) = setup().await else { return };
    seed(&env, "doc-a", 0.9).await;
    seed(&env, "doc-b", 0.8).await;
    let svc = service(&env, readable(&env), config());

    // 2 件・要求 2 件・最上位の関連度は高（共通 2 文字 ≥ 0.55）。
    let hit = classify(&svc, &env, QUERY, 2).await;
    assert_eq!(
        hit,
        SearchOutcome {
            outcome: Outcome::Hit,
            reason: None
        }
    );
    // 要求 5 件に 2 件しか無い → 候補不足の low。
    let few = classify(&svc, &env, QUERY, 5).await;
    assert_eq!(
        few,
        SearchOutcome {
            outcome: Outcome::Low,
            reason: Some(ZeroReason::NoCandidates)
        }
    );
    // 件数は満たすが、本文と共通の文字が無いクエリ（関連度が低帯）→ 削った段の無い low。
    let weak = classify(&svc, &env, "四半期", 2).await;
    assert_eq!(
        weak,
        SearchOutcome {
            outcome: Outcome::Low,
            reason: None
        }
    );
}
