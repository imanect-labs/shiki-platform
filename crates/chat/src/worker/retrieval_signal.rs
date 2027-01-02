//! 回答の完了時に、検索の取りこぼしの疑いを判定して残す（#40 の 2/3）。
//!
//! 1 回答のあいだに走った社内文書検索（エージェントの `doc_search`・古典 RAG の事前検索）の
//! 要約（[`agent_core::RetrievalRecorder`] に溜まったもの）と、確定した本文に出た引用 `[n]` を
//! 突き合わせ（[`agent_core::judge`]）、次の 3 か所に残す:
//!
//! - メトリクス `rag.answer.suspected_miss{reason}`（理由ごとに +1。ラベルは理由だけ）
//! - 生成中の span の属性 `rag.answer.*`（数と理由だけ。検索の回ごとの理由は `rag.search` span と同じ語彙）
//! - テーブル `answer_retrieval_signal`（**別タスク**で書く。回答の完了を待たせず、失敗は WARN）
//!
//! 質問・検索語・チャンク本文はどこにも残さない（判定に使うのは本文の `[n]` と引用の番号・
//! チャンク ID だけで、残すのは数・回の番号・関連度の段階・理由だけ）。検索しなかった回答は
//! 何も残さない。

use agent_core::{RetrievalVerdict, SearchRecord};
use authz::AuthContext;
use opentelemetry::{Array, KeyValue, StringValue, Value};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use uuid::Uuid;

use crate::model::{Citation, ContentBlock};
use crate::store::{AnswerRetrievalSignal, ChatStore};

/// メトリクスの名前（理由ごとの回答数）。
pub const SUSPECTED_MISS_METRIC: &str = "rag.answer.suspected_miss";

/// 確定した本文と検索の要約から判定する（検索していなければ None）。
#[must_use]
pub(crate) fn verdict_for(
    searches: &[SearchRecord],
    content: &[ContentBlock],
) -> Option<RetrievalVerdict> {
    if searches.is_empty() {
        return None;
    }
    let text = content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let citations: Vec<agent_core::Citation> = content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Citation(c) if !c.withheld => Some(id_only(c)),
            _ => None,
        })
        .collect();
    let cited = agent_core::cited_chunk_ids(&text, &citations);
    agent_core::judge(searches, &cited)
}

/// 判定に要る番号・チャンク ID・Web かどうかだけを写した引用（本文・位置は写さない）。
fn id_only(c: &Citation) -> agent_core::Citation {
    agent_core::Citation {
        cite_id: c.cite_id,
        node_id: c.node_id.clone(),
        chunk_id: c.chunk_id.clone(),
        snippet: String::new(),
        page: None,
        heading_path: Vec::new(),
        score: 0.0,
        version: None,
        anchor: None,
        quote: None,
        boxes: Vec::new(),
        web: c.web.as_ref().map(|w| agent_core::WebSource {
            url: w.url.clone(),
            title: String::new(),
        }),
    }
}

/// 検索の回に理由が無いとき（要求件数を満たした回）の値。
const NO_SEARCH_REASON: &str = "none";

/// メトリクスと span の属性に判定を載せる（数と理由だけ）。
///
/// `rag.answer.search_reasons` は検索した順（開始順）の理由の配列で、`rag.search` span の
/// `rag.search.reason` と同じ語彙（理由なしは `none`）。回答の要約で、検索 span との対応は
/// 順番に頼らず、検索 span の `rag.search.message_id`（この回答の ID）で引く（失敗した検索は
/// 配列に入らないが span は残るため、順番だけでは対応がずれ得る）。語彙に無い文字列は載せない
/// （`none` にする・自由文を span に出さない）。
pub(crate) fn observe(span: &tracing::Span, v: &RetrievalVerdict, searches: &[SearchRecord]) {
    let counter = opentelemetry::global::meter("shiki.chat")
        .u64_counter(SUSPECTED_MISS_METRIC)
        .with_description("取りこぼしの疑いがある回答の数（理由ごと）")
        .build();
    for r in &v.reasons {
        counter.add(1, &[KeyValue::new("reason", r.as_str())]);
    }
    span.set_attribute("rag.answer.search_count", i64::from(v.search_count));
    span.set_attribute("rag.answer.cited", i64::from(v.cited));
    span.set_attribute("rag.answer.suspected_miss", v.suspected_miss);
    span.set_attribute(
        "rag.answer.miss_reasons",
        Value::Array(Array::String(
            v.reasons
                .iter()
                .map(|r| StringValue::from(r.as_str()))
                .collect(),
        )),
    );
    span.set_attribute(
        "rag.answer.search_reasons",
        Value::Array(Array::String(
            searches
                .iter()
                .map(|s| {
                    let known = rag::search_outcome::ZeroReason::ALL
                        .iter()
                        .map(|z| z.as_str())
                        .find(|z| Some(*z) == s.reason.as_deref());
                    StringValue::from(known.unwrap_or(NO_SEARCH_REASON))
                })
                .collect(),
        )),
    );
}

/// 確定した回答 1 件の取りこぼし信号を残す。
///
/// 判定・メトリクス・span（現在の span）はその場で行い、テーブルへの書き込みだけを
/// `tokio::spawn` した別タスクに渡して**待たずに返る**（失敗は WARN で捨てる）。検索して
/// いない回答は何もせず None。戻り値のハンドルは待たなくてよい（テストで完了を待つ用）。
#[must_use = "書き込みの完了を待たないならハンドルは捨ててよい（let _ = …）"]
pub fn record_answer_signal(
    store: &ChatStore,
    ctx: &AuthContext,
    thread_id: Uuid,
    message_id: Uuid,
    trace_id: Option<String>,
    searches: Vec<SearchRecord>,
    content: &[ContentBlock],
) -> Option<tokio::task::JoinHandle<()>> {
    let verdict = verdict_for(&searches, content)?;
    observe(&tracing::Span::current(), &verdict, &searches);
    let signal = AnswerRetrievalSignal {
        thread_id,
        message_id,
        trace_id,
        searches,
        verdict,
    };
    let (store, ctx) = (store.clone(), ctx.clone());
    Some(tokio::spawn(async move {
        if let Err(e) = store.insert_retrieval_signal(&ctx, &signal).await {
            tracing::warn!(error = %e, message_id = %signal.message_id,
                "回答の取りこぼし信号（answer_retrieval_signal）の書き込みに失敗（回答は確定済み）");
        }
    }))
}

/// 回答の検索の結果を Langfuse の trace に印として付ける（human 判断・#34 の 3/3）。
///
/// ゼロ件・少数件だった回答に `rag:zero` / `rag:low` と `rag:reason:<理由>` のタグを、検索した
/// 回答すべてにスコア `rag_outcome`（zero = 0・low = 0.5・hit = 1）を付け、運用者が Langfuse で
/// 該当する回答だけを絞り込めるようにする。送るのは固定の語彙のタグと数値だけで、本文（質問・
/// 検索語・チャンク）は送らない（本文は既に同じ trace の generation にある）。`all_denied` も
/// 載せる（Langfuse は運用者だけが見る前提・human 判断）。
///
/// trace_id が無い・Langfuse が未設定・分類のある検索が無い回答は何もせず None。送信は
/// `tokio::spawn` した別タスクで行い待たない（失敗は gateway 側で WARN）。
#[must_use = "送信の完了を待たないならハンドルは捨ててよい（let _ = …）"]
pub(super) fn annotate_answer_trace(
    gateway: &llm_gateway::LlmGateway,
    ctx: &authz::AuthContext,
    trace_id: Option<&str>,
    message_id: Uuid,
    searches: &[SearchRecord],
) -> Option<tokio::task::JoinHandle<()>> {
    let trace_id = trace_id?.to_owned();
    if !gateway.langfuse_enabled() {
        return None;
    }
    let outcome = agent_core::retrieval_outcome::answer_outcome(searches)?;
    let (tags, score) = (outcome.tags(), outcome.score());
    let (gateway, ctx) = (gateway.clone(), ctx.clone());
    Some(tokio::spawn(async move {
        gateway
            .annotate_trace(
                &ctx,
                &trace_id,
                &message_id.to_string(),
                &tags,
                &[(agent_core::retrieval_outcome::SCORE_NAME, score)],
            )
            .await;
    }))
}

impl super::ChatWorker {
    /// done で確定した回答の取りこぼし信号を残し（[`record_answer_signal`]）、Langfuse の trace に
    /// 検索の結果の印を付ける（[`annotate_answer_trace`]）。どちらも待たない。
    ///
    /// 確定できなかった（リース喪失）回答と、再開（takeover・承認後の再開）した run は残さない。
    /// 再開前の検索は記録器に無く、誤った判定を残してしまうため。
    pub(super) fn leave_retrieval_signal(
        &self,
        finalized: bool,
        ctx: &AuthContext,
        run: &crate::store::ClaimedRun,
        sink: &super::sink::WorkerSink,
        content: &[ContentBlock],
    ) {
        if !finalized || sink.resumed() {
            return;
        }
        let searches = sink.retrieval().searches();
        let _ = annotate_answer_trace(
            &self.gateway,
            ctx,
            run.trace_id.as_deref(),
            run.message_id,
            &searches,
        );
        let _ = record_answer_signal(
            &self.store,
            ctx,
            run.thread_id,
            run.message_id,
            run.trace_id.clone(),
            searches,
            content,
        );
    }
}

#[cfg(test)]
#[path = "retrieval_signal_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "langfuse_mark_tests.rs"]
mod langfuse_mark_tests;
