//! 検索 1 回の結果の分類（[`crate::search_outcome`]）を観測へ出す（メトリクス・span・ログ）。
//!
//! - カウンタ `rag.search.results{outcome, reason, source}`（hit は reason=`none`）。tenant_id は
//!   ラベルに入れない（カーディナリティと、テナントをまたいだ集計を見せないため）。テナント別の
//!   調査は span の `tenant_id` 属性と trace_id で行う。
//! - span `rag.search`: `SearchDebug` の件数・段ごとの所要時間と outcome・reason・source。
//! - zero / low のときだけ trace_id 付きの info ログ（warn ではない: 利用者の検索語次第で普通に起きる）。
//!
//! 載せるのは固定文字列と数値と ID だけ（docs/design.md §4.9 の allowlist）。クエリ本文・チャンク
//! 本文・ファイル名は入力にも出力にも含まない。

use opentelemetry::metrics::Counter;
use opentelemetry::trace::TraceContextExt as _;
use opentelemetry::KeyValue;
use tracing::field::Empty;
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

use crate::search_outcome::{Outcome, SearchOutcome};
use crate::search_types::SearchDebug;

/// 検索の呼び出し元（メトリクスの `source` ラベル）。
///
/// [`crate::SearchCaller`] は検索の記録（DB の列）用の細かい区分で、こちらは観測用の粗い区分。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchSource {
    /// チャット（古典 RAG 注入・エージェントの `doc_search` ツール）。
    Chat,
    /// `POST /search`。
    Api,
    /// ミニアプリ（app-gateway の rag ポート）。
    App,
    /// ワークフローの rag ポート。
    Workflow,
    /// 同梱のヘルプ検索（権限なし・全顧客共通）。
    Help,
    /// 呼び出し元を渡していない検索。
    #[default]
    Other,
}

impl SearchSource {
    /// メトリクス・span の属性に使う固定文字列。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SearchSource::Chat => "chat",
            SearchSource::Api => "api",
            SearchSource::App => "app",
            SearchSource::Workflow => "workflow",
            SearchSource::Help => "help",
            SearchSource::Other => "other",
        }
    }
}

/// メトリクスの `reason` ラベル（hit は理由が無いので `none`）。
fn reason_label(o: SearchOutcome) -> &'static str {
    o.reason.map_or("none", |r| r.as_str())
}

/// カウンタは呼ぶたびに今の global provider から引く（OnceLock に固定すると、provider の設定より
/// 前に一度でも呼ばれたとき no-op のまま残る。SDK は同名の計器を内部で使い回すので軽い）。
fn results_counter() -> Counter<u64> {
    opentelemetry::global::meter("shiki.rag")
        .u64_counter("rag.search.results")
        .with_description("検索 1 回ごとの結果の分類（outcome・reason・source）")
        .build()
}

/// カウンタ `rag.search.results` を 1 つ進める。
pub fn count(source: SearchSource, outcome: SearchOutcome) {
    results_counter().add(
        1,
        &[
            KeyValue::new("outcome", outcome.outcome.as_str()),
            KeyValue::new("reason", reason_label(outcome)),
            KeyValue::new("source", source.as_str()),
        ],
    );
}

/// 検索が失敗したときの計上: `rag.search.results{outcome=error, reason=<エラーの種別>, source}`。
/// 失敗した検索も「結果が返らなかった検索」として数えないと、ゼロ件の割合を過小に見てしまう。
pub fn count_error(source: SearchSource, err: &crate::RagError) {
    results_counter().add(
        1,
        &[
            KeyValue::new("outcome", "error"),
            KeyValue::new("reason", err.kind()),
            KeyValue::new("source", source.as_str()),
        ],
    );
}

/// 検索の失敗を span に載せて計上する（文言は載せない）。
pub(crate) fn fail(span: &Span, source: SearchSource, err: &crate::RagError) {
    span.record("outcome", "error");
    span.record("reason", err.kind());
    count_error(source, err);
}

/// ログに載せてよい trace_id か（OTel の trace が無いときの代わりの値は外から来得るので、
/// 検索の記録と同じ「32 桁の小文字 16 進」だけを通す）。
fn log_trace_id(otel: opentelemetry::trace::TraceId, fallback: Option<&str>) -> String {
    if otel != opentelemetry::trace::TraceId::INVALID {
        return otel.to_string();
    }
    fallback
        .and_then(crate::search_log::safe_trace_id)
        .unwrap_or_default()
}

/// 検索 1 回を包む span。属性は終わってから [`finish`] が埋める。
#[must_use]
pub(crate) fn span(source: SearchSource, tenant_id: &str) -> Span {
    tracing::info_span!(
        "rag.search",
        tenant_id = %tenant_id,
        source = source.as_str(),
        outcome = Empty,
        reason = Empty,
        top_k = Empty,
        results = Empty,
        prefilter_mode = Empty,
        readable_tags = Empty,
        dense_hits = Empty,
        keyword_hits = Empty,
        fused = Empty,
        authz_denied_chunks = Empty,
        authz_denied_files = Empty,
        hydrate_dropped = Empty,
        scope_dropped = Empty,
        reranked = Empty,
        below_min_score = Empty,
        backfill_rounds = Empty,
        embedding_degraded = Empty,
        scope_empty = Empty,
        readable_set_ms = Empty,
        embed_ms = Empty,
        retrieve_ms = Empty,
        post_filter_ms = Empty,
        hydrate_ms = Empty,
        rerank_ms = Empty,
    )
}

/// 検索の終わりに 1 回だけ呼ぶ: span に件数と分類を載せ、カウンタを進め、zero / low ならログを出す。
///
/// `fallback_trace_id` は OTel の trace が無いとき（OTLP 無効など）にログへ載せる相関 ID。
pub(crate) fn finish(
    span: &Span,
    source: SearchSource,
    debug: &SearchDebug,
    (results, top_k): (usize, usize),
    outcome: SearchOutcome,
    fallback_trace_id: Option<&str>,
) {
    let t = &debug.stage_ms;
    span.record("outcome", outcome.outcome.as_str());
    span.record("reason", reason_label(outcome));
    span.record("top_k", top_k as u64);
    span.record("results", results as u64);
    // prefilter_mode はコードが入れる `tags` / `tenant_only` だけ（念のため固定文字列に写す）。
    let prefilter_mode = match debug.prefilter_mode.as_str() {
        "tags" => "tags",
        "tenant_only" => "tenant_only",
        "" => "none",
        _ => "other",
    };
    span.record("prefilter_mode", prefilter_mode);
    span.record("readable_tags", debug.readable_tags);
    span.record("dense_hits", debug.dense_hits);
    span.record("keyword_hits", debug.keyword_hits);
    span.record("fused", debug.fused);
    span.record("authz_denied_chunks", debug.authz_denied_chunks);
    span.record("authz_denied_files", debug.authz_denied_files);
    span.record("hydrate_dropped", debug.hydrate_dropped);
    span.record("scope_dropped", debug.scope_dropped);
    span.record("reranked", debug.reranked);
    span.record("below_min_score", debug.below_min_score);
    span.record("backfill_rounds", debug.backfill_rounds);
    span.record("embedding_degraded", debug.embedding_degraded);
    span.record("scope_empty", debug.scope_empty);
    span.record("readable_set_ms", t.readable_set_ms);
    span.record("embed_ms", t.embed_ms);
    span.record("retrieve_ms", t.retrieve_ms);
    span.record("post_filter_ms", t.post_filter_ms);
    span.record("hydrate_ms", t.hydrate_ms);
    span.record("rerank_ms", t.rerank_ms);
    count(source, outcome);
    if outcome.outcome != Outcome::Hit {
        let trace_id = log_trace_id(
            span.context().span().span_context().trace_id(),
            fallback_trace_id,
        );
        let _enter = span.enter();
        tracing::info!(
            trace_id = %trace_id,
            outcome = outcome.outcome.as_str(),
            reason = reason_label(outcome),
            source = source.as_str(),
            results,
            top_k,
            "rag.search: 結果が少ない（ゼロ件・少数件）"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_fixed_strings() {
        let all = [
            SearchSource::Chat,
            SearchSource::Api,
            SearchSource::App,
            SearchSource::Workflow,
            SearchSource::Help,
            SearchSource::Other,
        ];
        let labels: Vec<_> = all.iter().map(|s| s.as_str()).collect();
        assert_eq!(labels, ["chat", "api", "app", "workflow", "help", "other"]);
        assert_eq!(SearchSource::default(), SearchSource::Other);
        let hit = SearchOutcome {
            outcome: Outcome::Hit,
            reason: None,
        };
        assert_eq!(reason_label(hit), "none");
    }

    #[test]
    fn log_trace_id_prefers_otel_and_filters_fallback() {
        use opentelemetry::trace::TraceId;
        let otel = TraceId::from_hex("0af7651916cd43dd8448eb211c80319c").unwrap();
        assert_eq!(
            log_trace_id(otel, Some("x")),
            "0af7651916cd43dd8448eb211c80319c"
        );
        let ok = "4bf92f3577b34da6a3ce929d0e0e4736";
        assert_eq!(log_trace_id(TraceId::INVALID, Some(ok)), ok);
        for bad in [
            "社内の検索語",
            "Bearer abc",
            "4BF92F3577B34DA6A3CE929D0E0E4736",
            "",
        ] {
            assert_eq!(log_trace_id(TraceId::INVALID, Some(bad)), "");
        }
        assert_eq!(log_trace_id(TraceId::INVALID, None), "");
    }

    #[test]
    fn error_kinds_are_fixed_strings() {
        assert_eq!(
            crate::RagError::Vector("秘密の文言".into()).kind(),
            "vector"
        );
        assert_eq!(crate::RagError::NotFound.kind(), "not_found");
    }
}
