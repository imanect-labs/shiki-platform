//! チャットの検索（古典 RAG 注入・`doc_search` ツール）の結果分類の観測と、利用者に返す出力。
//!
//! 実 Postgres のみ必要（`STORAGE_TEST_DATABASE_URL`）。`rag::SearchService` の依存（authz・
//! 埋め込み・reranker・ベクタ索引）は rag の結合テストと同じフェイクを使う。
//!
//! - ゼロ件のとき `rag.search.results{outcome=zero, reason, source=chat}` が計上される。
//! - 権限の無い文書だけがある（all_denied）とき、ツール結果・古典注入の文脈テキストは、文書が
//!   無い（no_candidates）ときと同じ（読めない文書の存在が本人に漏れない）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

#[path = "../../rag/tests/common/mod.rs"]
mod rag_common;

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, OnceLock};

use agent_core::{run_doc_search, DocSearchResult, DocSearchTool, Tool};
use authz::AuthContext;
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData};
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};
use rag::{AuditTrail, RagConfig, SearchCaller, SearchService, TantivyFulltext};
use rag_common::{seed_doc, test_ctx, FakeEmbedder, FakeReranker, FakeVectorStore, ScriptedAuthz};
use sqlx::postgres::PgPoolOptions;
use storage::audit::AuditRecorder;
use uuid::Uuid;

/// 計上を前後の差分で比べるので、同じプロセスで並行に走る検索を直列にする。
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const QUERY: &str = "本文";

// ---- メトリクス（プロセス全体の provider を 1 回だけ置き、前後の差分で比べる）----

fn meters() -> &'static (SdkMeterProvider, InMemoryMetricExporter) {
    static M: OnceLock<(SdkMeterProvider, InMemoryMetricExporter)> = OnceLock::new();
    M.get_or_init(|| {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_reader(PeriodicReader::builder(exporter.clone()).build())
            .build();
        opentelemetry::global::set_meter_provider(provider.clone());
        (provider, exporter)
    })
}

fn search_results(outcome: &str, reason: &str, source: &str) -> u64 {
    let (provider, exporter) = meters();
    provider.force_flush().unwrap();
    let finished = exporter.get_finished_metrics().unwrap();
    let Some(last) = finished.last() else {
        return 0;
    };
    let mut total = 0;
    for scope in last.scope_metrics() {
        for metric in scope.metrics() {
            if metric.name() != "rag.search.results" {
                continue;
            }
            if let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() {
                for p in sum.data_points() {
                    let a: BTreeMap<String, String> = p
                        .attributes()
                        .map(|kv| (kv.key.to_string(), kv.value.to_string()))
                        .collect();
                    if a.get("outcome").map(String::as_str) == Some(outcome)
                        && a.get("reason").map(String::as_str) == Some(reason)
                        && a.get("source").map(String::as_str) == Some(source)
                    {
                        total += p.value();
                    }
                }
            }
        }
    }
    total
}

// ---- 検索の環境 ----

struct Env {
    search: Arc<SearchService>,
    ctx: AuthContext,
    _tmp: tempfile::TempDir,
}

/// 積む文書。
#[derive(Clone, Copy, PartialEq)]
enum Seed {
    /// 文書なし（no_candidates）。
    Empty,
    /// 文書を 2 件積み、両方を post-filter で拒否する（all_denied）。
    Denied,
    /// 読める文書を 2 件積む。
    Readable,
}

async fn setup(seed: Seed) -> Option<Env> {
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
    if seed != Seed::Empty {
        for (name, w) in [("secret-a", 0.9), ("secret-b", 0.8)] {
            let id = seed_doc(&pool, &ctx, &vector, &folder_tag, name, QUERY, w).await;
            if seed == Seed::Denied {
                denied.insert(ctx.ns().file(&id.to_string()).as_str().to_string());
            }
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let search = SearchService::new(
        pool.clone(),
        RagConfig {
            enabled: true,
            ..RagConfig::default()
        },
        Arc::new(FakeEmbedder),
        Arc::new(FakeReranker),
        vector as _,
        Arc::new(TantivyFulltext::new(tmp.path())),
        Arc::new(ScriptedAuthz {
            readable_folders: vec![folder_tag],
            readable_files: vec![],
            denied_files: denied,
        }),
        AuditRecorder::new(pool),
    );
    Some(Env {
        search: Arc::new(search),
        ctx,
        _tmp: tmp,
    })
}

/// 通常チャットの古典 RAG 注入と同じ呼び方（chat の worker/classic.rs）。
async fn classic(env: &Env) -> DocSearchResult {
    run_doc_search(
        &env.search,
        &env.ctx,
        QUERY,
        Some(5),
        &[],
        AuditTrail::for_answer(Some("t"), Uuid::new_v4(), Uuid::new_v4())
            .with_caller(SearchCaller::ClassicRag),
    )
    .await
    .unwrap()
}

/// エージェントの doc_search ツールの結果（モデルが読む本文と引用）。
async fn tool(env: &Env) -> (String, usize) {
    let out = DocSearchTool::new(Arc::clone(&env.search))
        .call(
            &env.ctx,
            serde_json::json!({ "query": QUERY, "top_k": 5 }),
            Some("t"),
        )
        .await
        .unwrap();
    (out.content, out.citations.len())
}

#[tokio::test]
async fn classic_injection_counts_zero_with_reason_and_chat_source() {
    let _serial = SERIAL.lock().await;
    let Some(denied) = setup(Seed::Denied).await else {
        return;
    };
    let Some(empty) = setup(Seed::Empty).await else {
        return;
    };
    meters();
    let before = search_results("zero", "all_denied", "chat");
    classic(&denied).await;
    assert_eq!(search_results("zero", "all_denied", "chat"), before + 1);
    let before = search_results("zero", "no_candidates", "chat");
    classic(&empty).await;
    assert_eq!(search_results("zero", "no_candidates", "chat"), before + 1);
}

#[tokio::test]
async fn doc_search_tool_counts_zero_with_reason_and_chat_source() {
    let _serial = SERIAL.lock().await;
    let Some(denied) = setup(Seed::Denied).await else {
        return;
    };
    let Some(empty) = setup(Seed::Empty).await else {
        return;
    };
    meters();
    let before = search_results("zero", "all_denied", "chat");
    tool(&denied).await;
    assert_eq!(search_results("zero", "all_denied", "chat"), before + 1);
    let before = search_results("zero", "no_candidates", "chat");
    tool(&empty).await;
    assert_eq!(search_results("zero", "no_candidates", "chat"), before + 1);
}

/// all_denied（読めない文書だけがある）と no_candidates（文書が無い）で、利用者・モデルに渡る
/// 出力は区別できない。
#[tokio::test]
async fn all_denied_output_equals_no_candidates() {
    let _serial = SERIAL.lock().await;
    let Some(denied) = setup(Seed::Denied).await else {
        return;
    };
    let Some(empty) = setup(Seed::Empty).await else {
        return;
    };
    let (d, e) = (classic(&denied).await, classic(&empty).await);
    assert_eq!(d.context_text, e.context_text, "古典注入の文脈テキスト");
    assert_eq!(d.citations, e.citations);
    assert!(d.citations.is_empty());
    // 回答単位の記録も、検索 1 回の分類（運用者向けの Langfuse の印にだけ使う・直列化しない）を
    // 除けば同じ。分類は all_denied / no_candidates を区別して持つ。
    let without_outcome = |r: &agent_core::SearchRecord| agent_core::SearchRecord {
        outcome: None,
        ..r.clone()
    };
    // 運用者向けの理由（テーブルに書く `reason`）も同じ分類から入る。
    assert_eq!(d.record.reason.as_deref(), Some("all_denied"));
    assert_eq!(e.record.reason.as_deref(), Some("no_candidates"));
    let without_outcome = |r: &agent_core::SearchRecord| agent_core::SearchRecord {
        reason: None,
        ..without_outcome(r)
    };
    assert_eq!(without_outcome(&d.record), without_outcome(&e.record));
    assert_eq!(
        d.record.outcome.and_then(|o| o.reason).map(|r| r.as_str()),
        Some("all_denied")
    );
    assert_eq!(
        e.record.outcome.and_then(|o| o.reason).map(|r| r.as_str()),
        Some("no_candidates")
    );
    assert_eq!(tool(&denied).await, tool(&empty).await, "doc_search の結果");
}

/// モデルが絞った検索が 0 件なら、外して探し直すよう促す。絞っていなければ促さない。
/// （見られない文書だけが当たったときも同じ文になることは、chat の `skill_places_it` が確かめる。）
#[tokio::test]
async fn narrowed_zero_results_suggest_widening() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup(Seed::Readable).await else {
        return;
    };
    let input = serde_json::json!({ "query": QUERY, "folder_ids": [Uuid::new_v4()] });
    let out = DocSearchTool::new(Arc::clone(&env.search))
        .call(&env.ctx, input, None)
        .await
        .unwrap();
    assert!(out.content.contains("省いて探し直す"), "{}", out.content);
    assert!(out.citations.is_empty());
    let (whole, hits) = tool(&env).await;
    assert!(hits > 0 && !whole.contains("省いて探し直す"), "{whole}");
}

/// ミニアプリの agent.invoke が提示する doc_search は source=app で数える。
#[tokio::test]
async fn doc_search_tool_from_app_counts_app_source() {
    let _serial = SERIAL.lock().await;
    let Some(empty) = setup(Seed::Empty).await else {
        return;
    };
    meters();
    let before = search_results("zero", "no_candidates", "app");
    let chat_before = search_results("zero", "no_candidates", "chat");
    DocSearchTool::new(Arc::clone(&empty.search))
        .with_source(rag::SearchSource::App)
        .call(&empty.ctx, serde_json::json!({ "query": QUERY }), None)
        .await
        .unwrap();
    assert_eq!(search_results("zero", "no_candidates", "app"), before + 1);
    assert_eq!(search_results("zero", "no_candidates", "chat"), chat_before);
}

/// 検索 1 回の要約（回答ごとの検索の記録）に、`rag.search.reason` と同じ分類の理由が入る。
/// 0 件・少数件は理由あり、要求件数を満たした回は理由なし。
#[tokio::test]
async fn search_record_carries_outcome_reason() {
    let _serial = SERIAL.lock().await;
    let Some(empty) = setup(Seed::Empty).await else {
        return;
    };
    let Some(readable) = setup(Seed::Readable).await else {
        return;
    };
    let run = |env: &Env, top_k: u32| {
        let (search, ctx) = (Arc::clone(&env.search), env.ctx.clone());
        async move {
            run_doc_search(
                &search,
                &ctx,
                QUERY,
                Some(top_k),
                &[],
                AuditTrail::for_answer(Some("t"), Uuid::new_v4(), Uuid::new_v4())
                    .with_caller(SearchCaller::ClassicRag),
            )
            .await
            .unwrap()
            .record
        }
    };
    // 0 件: 索引に候補が無い。
    let zero = run(&empty, 5).await;
    assert_eq!(
        (zero.hits, zero.reason.as_deref()),
        (0, Some("no_candidates"))
    );
    // 少数件: 2 件しか無いのに 5 件を求めた（候補そのものの不足）。
    let few = run(&readable, 5).await;
    assert_eq!(
        (few.hits, few.reason.as_deref()),
        (2, Some("no_candidates"))
    );
    // ヒット: 要求件数を満たし、関連度も低くない。
    let hit = run(&readable, 1).await;
    assert_eq!((hit.hits, hit.reason.as_deref()), (1, None));
    assert_ne!(hit.top_relevance, Some(rag::Relevance::Low));
    // 要求件数は rag 側の丸め後の値で分類する（上限超えの要求は上限に丸まり、少数件になる）。
    let over = run(&readable, u32::MAX).await;
    assert_eq!(
        (over.hits, over.reason.as_deref()),
        (2, Some("no_candidates"))
    );
}
