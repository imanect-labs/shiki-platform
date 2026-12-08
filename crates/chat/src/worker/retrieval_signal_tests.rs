#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use agent_core::MissReason;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use rag::Relevance;
use tracing_subscriber::layer::SubscriberExt;

/// 本文に混ぜる秘密（質問・チャンク本文の代わり）。どこにも出てはいけない。
const SECRET: &str = "社外秘の質問文ZQX";

fn rec(hits: u32, top: Option<Relevance>, chunks: &[&str]) -> SearchRecord {
    SearchRecord {
        hits,
        top_relevance: top,
        chunk_ids: chunks.iter().map(|c| (*c).to_string()).collect(),
        reason: None,
        outcome: None,
    }
}

fn with_reason(mut r: SearchRecord, reason: Option<&str>) -> SearchRecord {
    r.reason = reason.map(str::to_string);
    r
}

fn cite(n: u32, chunk: &str) -> ContentBlock {
    ContentBlock::Citation(Citation {
        cite_id: n,
        node_id: format!("node-{chunk}"),
        chunk_id: chunk.into(),
        snippet: format!("{SECRET} のチャンク本文"),
        page: None,
        heading_path: vec![SECRET.into()],
        score: 1.0,
        version: Some(1),
        anchor: None,
        quote: None,
        boxes: Vec::new(),
        withheld: false,
        web: None,
    })
}

fn text(s: &str) -> ContentBlock {
    ContentBlock::Text { text: s.into() }
}

#[test]
fn no_searches_no_verdict() {
    assert!(verdict_for(&[], &[text("こんにちは")]).is_none());
}

#[test]
fn each_reason_is_judged_from_the_final_content() {
    // zero_hits: 全回 0 件。
    let v = verdict_for(&[rec(0, None, &[])], &[text("見つかりませんでした")]).unwrap();
    assert_eq!(v.reasons, vec![MissReason::ZeroHits]);
    // unused_hits: ヒットはあったが本文が引用していない（引用ブロックだけでは引用にならない）。
    let v = verdict_for(
        &[rec(2, Some(Relevance::High), &["a", "b"])],
        &[cite(1, "a"), cite(2, "b"), text("一般論で答えます")],
    )
    .unwrap();
    assert_eq!(v.reasons, vec![MissReason::UnusedHits]);
    // re_searched: 1 回目は引用されず、2 回目で当てた。
    let v = verdict_for(
        &[
            rec(1, Some(Relevance::Medium), &["a"]),
            rec(1, Some(Relevance::High), &["b"]),
        ],
        &[cite(1, "a"), cite(2, "b"), text("規程では 30 日です[2]。")],
    )
    .unwrap();
    assert_eq!(v.reasons, vec![MissReason::ReSearched]);
    assert_eq!(v.cited_searches, vec![2]);
    // low_relevance: 当たった回の最上位が全部「低」。
    let v = verdict_for(
        &[rec(1, Some(Relevance::Low), &["a"])],
        &[cite(1, "a"), text("たぶんこれです[1]")],
    )
    .unwrap();
    assert_eq!(v.reasons, vec![MissReason::LowRelevance]);
}

#[test]
fn one_search_cited_is_not_a_miss() {
    let v = verdict_for(
        &[rec(3, Some(Relevance::Medium), &["a", "b", "c"])],
        &[cite(1, "a"), cite(2, "b"), text("前半は[1]、後半は")],
    )
    .unwrap();
    assert!(!v.suspected_miss);
    assert!(v.reasons.is_empty());
    assert_eq!((v.search_count, v.cited), (1, 1));
}

#[test]
fn text_blocks_split_by_tool_calls_are_read_together_and_withheld_is_ignored() {
    let mut withheld = cite(2, "b");
    if let ContentBlock::Citation(c) = &mut withheld {
        c.withheld = true;
    }
    let v = verdict_for(
        &[rec(2, Some(Relevance::High), &["a", "b"])],
        &[text("まず"), cite(1, "a"), withheld, text("答えは[1]と[2]")],
    )
    .unwrap();
    assert_eq!(v.cited, 1, "伏せた引用は数えない");
}

/// span の属性とメトリクスに、数と理由だけが載る（本文は出ない）。
#[test]
fn observe_puts_counts_and_reasons_only_on_span_and_metric() {
    let span_exporter = InMemorySpanExporter::default();
    let tracer_provider = SdkTracerProvider::builder()
        .with_simple_exporter(span_exporter.clone())
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(tracer_provider.tracer("test")));
    let metric_exporter = InMemoryMetricExporter::default();
    let meter_provider = SdkMeterProvider::builder()
        .with_reader(PeriodicReader::builder(metric_exporter.clone()).build())
        .build();
    opentelemetry::global::set_meter_provider(meter_provider.clone());

    // 検索した順の理由: 少数件（no_candidates）→ 0 件（all_denied）→ ヒット（理由なし）→
    // 語彙に無い自由文（載せずに none にする）。
    let searches = [
        with_reason(rec(1, Some(Relevance::Low), &["a"]), Some("no_candidates")),
        with_reason(rec(0, None, &[]), Some("all_denied")),
        rec(2, Some(Relevance::Low), &["b", "c"]),
        with_reason(rec(0, None, &[]), Some(&format!("{SECRET} の検索語"))),
    ];
    let v = verdict_for(
        &searches,
        &[cite(1, "a"), text(&format!("{SECRET} への答え"))],
    )
    .unwrap();
    tracing::subscriber::with_default(subscriber, || {
        let span = tracing::info_span!("chat.generate");
        observe(&span, &v, &searches);
    });
    tracer_provider.force_flush().unwrap();
    meter_provider.force_flush().unwrap();

    let spans = span_exporter.get_finished_spans().unwrap();
    let span = spans.iter().find(|s| s.name == "chat.generate").unwrap();
    let attr = |k: &str| {
        span.attributes
            .iter()
            .find(|kv| kv.key.as_str() == k)
            .map(|kv| kv.value.clone())
    };
    assert_eq!(attr("rag.answer.search_count"), Some(Value::I64(4)));
    assert_eq!(attr("rag.answer.cited"), Some(Value::I64(0)));
    assert_eq!(attr("rag.answer.suspected_miss"), Some(Value::Bool(true)));
    assert_eq!(
        attr("rag.answer.miss_reasons"),
        Some(Value::Array(Array::String(vec![
            "unused_hits".into(),
            "re_searched".into(),
            "low_relevance".into(),
        ])))
    );
    assert_eq!(
        attr("rag.answer.search_reasons"),
        Some(Value::Array(Array::String(vec![
            "no_candidates".into(),
            "all_denied".into(),
            "none".into(),
            "none".into(),
        ])))
    );
    let span_dump = format!("{:?}", span.attributes);
    assert!(!span_dump.contains(SECRET), "{span_dump}");

    let metrics = format!("{:?}", metric_exporter.get_finished_metrics().unwrap());
    assert!(metrics.contains(SUSPECTED_MISS_METRIC), "{metrics}");
    for r in ["unused_hits", "re_searched", "low_relevance"] {
        assert!(metrics.contains(r), "{r}: {metrics}");
    }
    assert!(!metrics.contains("zero_hits"), "当たらない理由は数えない");
    assert!(!metrics.contains(SECRET), "{metrics}");
    assert!(!metrics.contains("tenant"), "ラベルにテナントを載せない");
}
