//! 回答の Langfuse の印（[`super::annotate_answer_trace`]）のテスト。
//!
//! 実際の `LlmGateway`（Langfuse を小さな HTTP の受け口に向けたもの）から送られた batch を
//! 受け取り、Langfuse 側でタグで絞り込んだときに「ゼロ件だった回答だけ」が出ること、送る値に本文が
//! 無いことを確かめる。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use rag::search_outcome::ZeroReason;
use rag::{Outcome, SearchOutcome};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

fn ctx() -> authz::AuthContext {
    authz::AuthContext::new(
        authz::Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some("acme".into()),
        },
        "acme".into(),
        authz::TenantId::parse("acme").unwrap(),
    )
}

/// 受け取った ingestion の body（JSON）。
type Captured = Arc<Mutex<Vec<Value>>>;

/// 1 リクエストを読み、body を JSON として溜めて 207 を返す（Langfuse の ingestion の代わり）。
async fn serve_one(mut sock: tokio::net::TcpStream, captured: Captured) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = sock.read(&mut chunk).await.unwrap();
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
        let len: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .map_or(0, |v| v.trim().parse().unwrap());
        if buf.len() >= head_end + 4 + len {
            let body = &buf[head_end + 4..head_end + 4 + len];
            captured
                .lock()
                .unwrap()
                .push(serde_json::from_slice(body).unwrap());
            sock.write_all(
                b"HTTP/1.1 207 Multi-Status\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
            )
            .await
            .unwrap();
            return;
        }
    }
}

/// Langfuse を受け口に向けたゲートウェイ（DB には繋がない）。
async fn gateway_with_langfuse() -> (llm_gateway::LlmGateway, Captured) {
    let captured: Captured = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let c = Arc::clone(&captured);
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            tokio::spawn(serve_one(sock, Arc::clone(&c)));
        }
    });
    let config = llm_gateway::GatewayConfig {
        provider: llm_gateway::config::ProviderConfig {
            kind: llm_gateway::config::ProviderKind::Stub,
            ..Default::default()
        },
        langfuse: Some(llm_gateway::config::LangfuseConfig {
            base_url: format!("http://{addr}"),
            public_key: "pk".into(),
            secret_key: "sk".into(),
        }),
        ..Default::default()
    };
    let pool = sqlx::PgPool::connect_lazy("postgres://unused@127.0.0.1:1/unused").unwrap();
    let gw = llm_gateway::LlmGateway::build(pool, reqwest::Client::new(), config).unwrap();
    (gw, captured)
}

fn rec(hits: u32, outcome: Outcome, reason: Option<ZeroReason>) -> SearchRecord {
    SearchRecord {
        hits,
        top_relevance: None,
        chunk_ids: (0..hits).map(|i| format!("chunk-{i}")).collect(),
        reason: None,
        outcome: Some(SearchOutcome { outcome, reason }),
    }
}

/// 受け取った batch から、指定のタグが付いた trace の id を集める（Langfuse のタグ絞り込みの代わり）。
fn traces_tagged(all: &[Value], tag: &str) -> Vec<String> {
    let mut ids: Vec<String> = all
        .iter()
        .flat_map(|b| b["batch"].as_array().unwrap().clone())
        .filter(|e| e["type"] == "trace-create")
        .filter(|e| {
            e["body"]["tags"]
                .as_array()
                .is_some_and(|t| t.iter().any(|v| v == tag))
        })
        .map(|e| e["body"]["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

const ZERO_TRACE: &str = "0123456789abcdef0123456789abcdef";
const LOW_TRACE: &str = "1123456789abcdef0123456789abcdef";
const HIT_TRACE: &str = "2123456789abcdef0123456789abcdef";

#[tokio::test]
async fn only_zero_answers_are_found_by_the_zero_tag() {
    let (gw, captured) = gateway_with_langfuse().await;
    let zero = [
        rec(0, Outcome::Zero, Some(ZeroReason::AllDenied)),
        rec(0, Outcome::Zero, Some(ZeroReason::NoCandidates)),
    ];
    let low = [rec(1, Outcome::Low, Some(ZeroReason::BelowMinScore))];
    let hit = [
        rec(0, Outcome::Zero, Some(ZeroReason::NoCandidates)),
        rec(5, Outcome::Hit, None),
    ];
    for (trace, searches) in [
        (ZERO_TRACE, &zero[..]),
        (LOW_TRACE, &low[..]),
        (HIT_TRACE, &hit[..]),
    ] {
        annotate_answer_trace(&gw, &ctx(), Some(trace), Uuid::new_v4(), searches)
            .expect("印を送る")
            .await
            .unwrap();
    }
    let all = captured.lock().unwrap().clone();
    assert_eq!(all.len(), 3);

    assert_eq!(traces_tagged(&all, "rag:zero"), vec![ZERO_TRACE]);
    assert_eq!(traces_tagged(&all, "rag:low"), vec![LOW_TRACE]);
    // all_denied も運用者向けの Langfuse には載せる（human 判断）。
    assert_eq!(
        traces_tagged(&all, "rag:reason:all_denied"),
        vec![ZERO_TRACE]
    );
    assert_eq!(
        traces_tagged(&all, "rag:reason:below_min_score"),
        vec![LOW_TRACE]
    );
    // hit の回答（途中に 0 件の回があっても）にはタグを付けない。スコアだけ。
    assert!(traces_tagged(&all, "rag:reason:no_candidates")
        .iter()
        .all(|t| t == ZERO_TRACE));
    let scores: Vec<(String, f64)> = all
        .iter()
        .flat_map(|b| b["batch"].as_array().unwrap().clone())
        .filter(|e| e["type"] == "score-create")
        .map(|e| {
            (
                e["body"]["traceId"].as_str().unwrap().to_owned(),
                e["body"]["value"].as_f64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        scores,
        vec![
            (ZERO_TRACE.to_owned(), 0.0),
            (LOW_TRACE.to_owned(), 0.5),
            (HIT_TRACE.to_owned(), 1.0),
        ]
    );

    // 送った値に本文を運ぶフィールドが無い（タグ・数値・ID だけ）。チャンク ID も送らない。
    for b in &all {
        let text = b.to_string();
        for f in ["\"input\"", "\"output\"", "\"name\":\"chat", "chunk-"] {
            assert!(!text.contains(f), "{f} を送らないこと: {text}");
        }
    }
}

#[tokio::test]
async fn nothing_is_sent_without_trace_or_classified_search() {
    let (gw, captured) = gateway_with_langfuse().await;
    let zero = [rec(0, Outcome::Zero, Some(ZeroReason::NoCandidates))];
    // trace_id が無い（Langfuse の trace が無い）。
    assert!(annotate_answer_trace(&gw, &ctx(), None, Uuid::new_v4(), &zero).is_none());
    // 検索していない回答・分類の無い読み直しだけの回答。
    assert!(annotate_answer_trace(&gw, &ctx(), Some(ZERO_TRACE), Uuid::new_v4(), &[]).is_none());
    let mut unclassified = rec(2, Outcome::Hit, None);
    unclassified.outcome = None;
    assert!(annotate_answer_trace(
        &gw,
        &ctx(),
        Some(ZERO_TRACE),
        Uuid::new_v4(),
        &[unclassified]
    )
    .is_none());
    assert!(captured.lock().unwrap().is_empty());
}

#[tokio::test]
async fn nothing_is_sent_when_langfuse_is_not_configured() {
    let config = llm_gateway::GatewayConfig {
        provider: llm_gateway::config::ProviderConfig {
            kind: llm_gateway::config::ProviderKind::Stub,
            ..Default::default()
        },
        ..Default::default()
    };
    let pool = sqlx::PgPool::connect_lazy("postgres://unused@127.0.0.1:1/unused").unwrap();
    let gw = llm_gateway::LlmGateway::build(pool, reqwest::Client::new(), config).unwrap();
    let zero = [rec(0, Outcome::Zero, Some(ZeroReason::NoCandidates))];
    assert!(annotate_answer_trace(&gw, &ctx(), Some(ZERO_TRACE), Uuid::new_v4(), &zero).is_none());
}
