//! 検索の結果分類が観測（`rag.search.results`・span `rag.search`・ログ）へ出ることを確かめる。
//!
//! 実 Postgres のみ必要（`STORAGE_TEST_DATABASE_URL`）。authz・埋め込み・reranker・ベクタ索引は
//! フェイク。メトリクスはインメモリ exporter、span・ログはスレッドローカルの捕捉で見る。
//! 属性に検索語・本文・ファイル名が出ないことは、特徴的な文字列を仕込んで全値を調べて確かめる。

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
#[path = "common/telemetry.rs"]
mod telemetry;

use std::collections::HashSet;
use std::sync::Arc;

use authz::AuthContext;
use common::{seed_doc, test_ctx, FakeEmbedder, FakeReranker, FakeVectorStore, ScriptedAuthz};
use rag::{
    AuditTrail, RagConfig, SearchCaller, SearchMode, SearchResponse, SearchScope, SearchService,
    SearchSource, TantivyFulltext,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::audit::AuditRecorder;
use uuid::Uuid;

/// 検索語・ファイル名・本文に仕込む目印（観測のどこにも出てはいけない）。
/// 計上を前後の差分で比べるので、同じプロセスで並行に走る検索を直列にする。
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const QUERY: &str = "本文 QMARKzx81";
const NAME_MARK: &str = "FMARKqv27";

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

fn readable(env: &Env) -> ScriptedAuthz {
    ScriptedAuthz {
        readable_folders: vec![env.folder_tag.clone()],
        readable_files: vec![],
        denied_files: HashSet::new(),
    }
}

fn denying(env: &Env, files: &[Uuid]) -> ScriptedAuthz {
    ScriptedAuthz {
        denied_files: files
            .iter()
            .map(|id| env.ctx.ns().file(&id.to_string()).as_str().to_string())
            .collect(),
        ..readable(env)
    }
}

fn service(env: &Env, authz: ScriptedAuthz) -> SearchService {
    SearchService::new(
        env.pool.clone(),
        RagConfig {
            enabled: true,
            ..RagConfig::default()
        },
        Arc::new(FakeEmbedder),
        Arc::new(FakeReranker),
        Arc::clone(&env.vector) as _,
        Arc::new(TantivyFulltext::new(env._tmp.path())),
        Arc::new(authz),
        AuditRecorder::new(env.pool.clone()),
    )
}

async fn seed(env: &Env, name: &str, weight: f32) -> Uuid {
    seed_doc(
        &env.pool,
        &env.ctx,
        &env.vector,
        &env.folder_tag,
        &format!("{name}-{NAME_MARK}"),
        QUERY,
        weight,
    )
    .await
}

fn api_trail(trace_id: &str) -> AuditTrail<'_> {
    AuditTrail::from(Some(trace_id)).with_caller(SearchCaller::Api)
}

/// 観測のどこにも検索語・ファイル名・本文の目印が無いこと。
fn assert_no_text(values: &[String]) {
    for v in values {
        for mark in ["QMARKzx81", NAME_MARK, "の本文"] {
            assert!(!v.contains(mark), "観測に本文・検索語・名前が出ている: {v}");
        }
    }
}

#[tokio::test]
async fn all_denied_is_counted_spanned_and_logged_without_text() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    telemetry::install_meter();
    let a = seed(&env, "secret-a", 0.9).await;
    let b = seed(&env, "secret-b", 0.8).await;
    let svc = service(&env, denying(&env, &[a, b]));
    let cap = telemetry::capture();

    let before = telemetry::search_results("zero", "all_denied", "api");
    let out = svc
        .search(
            &env.ctx,
            QUERY,
            Some(5),
            SearchMode::Dense,
            None,
            api_trail("req-1"),
        )
        .await
        .unwrap();
    assert!(out.results.is_empty());
    assert_eq!(
        telemetry::search_results("zero", "all_denied", "api"),
        before + 1,
        "rag.search.results{{zero, all_denied, api}} が 1 つ進む"
    );

    let spans = cap.captured.spans("rag.search");
    assert_eq!(spans.len(), 1, "検索 1 回に span 1 つ");
    let f = &spans[0].fields;
    for (k, want) in [
        ("rag.search.outcome", "zero"),
        ("rag.search.reason", "all_denied"),
        ("rag.search.source", "api"),
        ("rag.prefilter.mode", "tags"),
        ("rag.postfilter.input", "2"),
        ("rag.postfilter.denied_chunks", "2"),
        ("rag.postfilter.denied_files", "2"),
        ("rag.search.dense_hits", "2"),
        ("rag.search.keyword_hits", "0"),
        ("rag.search.reranked", "0"),
        ("rag.prefilter.readable_tags", "1"),
        ("rag.search.top_k", "5"),
        ("rag.search.hits", "0"),
        ("rag.search.embedding_degraded", "false"),
    ] {
        assert_eq!(f.get(k).map(String::as_str), Some(want), "span 属性 {k}");
    }
    assert_eq!(f.get("tenant_id"), Some(&env.ctx.tenant_id().to_string()));
    assert!(
        !f.contains_key("rag.search.message_id"),
        "回答のための検索でなければ回答の ID は載せない"
    );
    for k in [
        "rag.search.backfill_rounds",
        "rag.search.hydrate_dropped",
        "rag.search.below_min_score",
        "rag.search.scope_dropped",
        "rag.search.stage.readable_set_ms",
        "rag.search.stage.embed_ms",
        "rag.search.stage.retrieve_ms",
        "rag.search.stage.post_filter_ms",
        "rag.search.stage.hydrate_ms",
        "rag.search.stage.rerank_ms",
    ] {
        assert!(f.contains_key(k), "span 属性 {k} がある");
    }

    // zero のログ行に trace_id が載り、OTel に出た rag.search span の trace_id と一致する。
    let logs: Vec<_> = cap
        .captured
        .events()
        .into_iter()
        .filter(|e| e.message.starts_with("rag.search:"))
        .collect();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].fields.get("reason").unwrap(), "all_denied");
    let otel = cap.otel_trace_ids("rag.search");
    assert_eq!(otel.len(), 1);
    assert_eq!(logs[0].fields.get("trace_id"), Some(&otel[0]));
    assert_eq!(otel[0].len(), 32);

    assert_no_text(&cap.captured.all_values());
    assert_no_text(&telemetry::counter_attr_values("rag.search.results"));
}

#[tokio::test]
async fn hit_is_counted_with_reason_none_and_no_log() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    telemetry::install_meter();
    seed(&env, "doc-a", 0.9).await;
    let svc = service(&env, readable(&env));
    let cap = telemetry::capture();
    let before = telemetry::search_results("hit", "none", "api");
    let out = svc
        .search(
            &env.ctx,
            QUERY,
            Some(1),
            SearchMode::Dense,
            None,
            api_trail("req-2"),
        )
        .await
        .unwrap();
    assert_eq!(out.results.len(), 1);
    assert_eq!(telemetry::search_results("hit", "none", "api"), before + 1);
    let spans = cap.captured.spans("rag.search");
    assert_eq!(spans[0].fields.get("rag.search.outcome").unwrap(), "hit");
    assert_eq!(spans[0].fields.get("rag.search.reason").unwrap(), "none");
    assert!(
        !cap.captured
            .events()
            .iter()
            .any(|e| e.message.starts_with("rag.search:")),
        "hit ではログ行を出さない"
    );
    assert_no_text(&cap.captured.all_values());
}

#[tokio::test]
async fn empty_scope_intersection_is_counted_as_no_readable() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    telemetry::install_meter();
    seed(&env, "doc-a", 0.9).await;
    let svc = service(&env, readable(&env));
    let cap = telemetry::capture();
    let one = |id| SearchScope {
        folders: vec![],
        files: vec![id],
    };
    let (base, narrow) = (one(Uuid::new_v4()), one(Uuid::new_v4()));
    let before = telemetry::search_results("zero", "no_readable", "workflow");
    let out = svc
        .search_narrowed(
            &env.ctx,
            QUERY,
            Some(5),
            SearchMode::Hybrid,
            Some(&base),
            &narrow,
            AuditTrail::from(None).with_source(SearchSource::Workflow),
        )
        .await
        .unwrap();
    assert!(out.debug.scope_empty);
    assert_eq!(
        telemetry::search_results("zero", "no_readable", "workflow"),
        before + 1
    );
    let spans = cap.captured.spans("rag.search");
    assert_eq!(spans.len(), 1, "早期 return でも span は 1 つ");
    assert_eq!(
        spans[0].fields.get("rag.search.scope_empty").unwrap(),
        "true"
    );
    assert_eq!(
        spans[0].fields.get("rag.search.source").unwrap(),
        "workflow"
    );
}

/// all_denied のとき、API の応答（debug なし）は no_candidates のときと同じ（読めない文書の
/// 存在が本人に漏れない）。分類はメトリクス・span だけが区別する。
#[tokio::test]
async fn all_denied_api_response_equals_no_candidates() {
    let _serial = SERIAL.lock().await;
    let Some(denied_env) = setup().await else {
        return;
    };
    let Some(empty_env) = setup().await else {
        return;
    };
    let a = seed(&denied_env, "secret-a", 0.9).await;
    let denied = service(&denied_env, denying(&denied_env, &[a]));
    let empty = service(&empty_env, readable(&empty_env));
    let response = |out: rag::SearchOutput| {
        serde_json::to_value(SearchResponse {
            results: out.results,
            debug: None,
        })
        .unwrap()
    };
    let d = denied
        .search(
            &denied_env.ctx,
            QUERY,
            Some(5),
            SearchMode::Hybrid,
            None,
            api_trail("r"),
        )
        .await
        .unwrap();
    assert_eq!(
        d.outcome(5).reason,
        Some(rag::search_outcome::ZeroReason::AllDenied)
    );
    let e = empty
        .search(
            &empty_env.ctx,
            QUERY,
            Some(5),
            SearchMode::Hybrid,
            None,
            api_trail("r"),
        )
        .await
        .unwrap();
    assert_eq!(
        e.outcome(5).reason,
        Some(rag::search_outcome::ZeroReason::NoCandidates)
    );
    assert_eq!(response(d), response(e));
}

/// 索引が落ちているとき: 検索はエラーを返し、`{error, vector, api}` が計上され、span にも
/// outcome=error・reason=vector が載る（エラーの文言は載せない）。
#[tokio::test]
async fn failed_search_is_counted_as_error_with_kind() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    telemetry::install_meter();
    let svc = SearchService::new(
        env.pool.clone(),
        RagConfig {
            enabled: true,
            ..RagConfig::default()
        },
        Arc::new(FakeEmbedder),
        Arc::new(FakeReranker),
        Arc::new(BrokenVectorStore),
        Arc::new(TantivyFulltext::new(env._tmp.path())),
        Arc::new(readable(&env)),
        AuditRecorder::new(env.pool.clone()),
    );
    let cap = telemetry::capture();
    let before = telemetry::search_results("error", "vector", "api");
    let err = svc
        .search(
            &env.ctx,
            QUERY,
            Some(5),
            SearchMode::Dense,
            None,
            api_trail("req-3"),
        )
        .await
        .err()
        .expect("索引の失敗はエラーになる");
    assert_eq!(err.kind(), "vector");
    assert_eq!(
        telemetry::search_results("error", "vector", "api"),
        before + 1
    );
    let spans = cap.captured.spans("rag.search");
    assert_eq!(spans[0].fields.get("rag.search.outcome").unwrap(), "error");
    assert_eq!(spans[0].fields.get("rag.search.reason").unwrap(), "vector");
    assert_eq!(spans[0].fields.get("error.type").unwrap(), "vector");
    assert_no_text(&cap.captured.all_values());
    for v in cap.captured.all_values() {
        assert!(!v.contains(BROKEN), "エラーの文言が観測に出ている: {v}");
    }
}

const BROKEN: &str = "索引が落ちている BRKmark";

/// 検索のたびに失敗するベクタ索引。
struct BrokenVectorStore;

#[async_trait::async_trait]
impl rag::vector_store::VectorStore for BrokenVectorStore {
    async fn ensure_ready(&self, _dimension: usize) -> Result<(), rag::RagError> {
        Ok(())
    }
    async fn upsert(
        &self,
        _ctx: &AuthContext,
        _points: &[rag::ChunkPoint],
    ) -> Result<(), rag::RagError> {
        Ok(())
    }
    async fn delete_node(&self, _ctx: &AuthContext, _node_id: Uuid) -> Result<(), rag::RagError> {
        Ok(())
    }
    async fn delete_stale_versions(
        &self,
        _ctx: &AuthContext,
        _node_id: Uuid,
        _keep_version: i64,
    ) -> Result<(), rag::RagError> {
        Ok(())
    }
    async fn set_authz_tags(
        &self,
        _ctx: &AuthContext,
        _node_id: Uuid,
        _tags: &[String],
    ) -> Result<(), rag::RagError> {
        Ok(())
    }
    async fn search(
        &self,
        _ctx: &AuthContext,
        _query: &rag::VectorSearch<'_>,
    ) -> Result<Vec<rag::ScoredChunk>, rag::RagError> {
        Err(rag::RagError::Vector(BROKEN.into()))
    }
    async fn list_chunks(
        &self,
        _ctx: &AuthContext,
        _after: Option<Uuid>,
        _limit: usize,
    ) -> Result<Vec<rag::IndexedChunk>, rag::RagError> {
        unreachable!("テストでは使わない")
    }
    async fn list_tenants(&self) -> Result<Vec<String>, rag::RagError> {
        unreachable!("テストでは使わない")
    }
    async fn purge_tenant(&self, _tenant_id: &str) -> Result<(), rag::RagError> {
        Ok(())
    }
}

/// 回答のための検索は、`rag.search` span に回答（assistant のメッセージ）の ID を載せる。
/// 回答の span（`rag.answer.search_reasons`）と順番に頼らず対応づけるため。
#[tokio::test]
async fn answer_search_span_carries_message_id() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    telemetry::install_meter();
    seed(&env, "doc-a", 0.9).await;
    let svc = service(&env, readable(&env));
    let cap = telemetry::capture();
    let (thread_id, message_id) = (Uuid::new_v4(), Uuid::new_v4());
    svc.search(
        &env.ctx,
        QUERY,
        Some(5),
        SearchMode::Dense,
        None,
        AuditTrail::for_answer(Some("req-ans"), thread_id, message_id)
            .with_caller(SearchCaller::DocSearch),
    )
    .await
    .unwrap();
    let spans = cap.captured.spans("rag.search");
    assert_eq!(spans.len(), 1);
    let f = &spans[0].fields;
    assert_eq!(
        f.get("rag.search.message_id"),
        Some(&message_id.to_string())
    );
    assert_eq!(
        f.get("rag.search.reason").map(String::as_str),
        Some("no_candidates")
    );
}
