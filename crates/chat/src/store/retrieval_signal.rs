//! 回答ごとの検索の取りこぼし信号（`answer_retrieval_signal`・#40 の 2/3）の書き込み。
//!
//! 検索した回答 1 件につき 1 行、検索の回ごとの数・引用の数・何回目の検索が引用されたか・
//! 取りこぼしの疑いの理由を残す。**質問・検索語・チャンク本文は持たない**（型にも列にも無い）。
//! 判定は `agent_core::judge`、書き込みの呼び出しは `worker::retrieval_signal`（回答の確定後に
//! 別タスクで書く・生成の経路を待たせない）。

use agent_core::{RetrievalVerdict, SearchRecord};
use authz::AuthContext;
use rag::Relevance;
use serde::Serialize;
use sqlx::types::Json;
use uuid::Uuid;

use crate::error::ChatError;

use super::threads::map_db;
use super::ChatStore;

/// 回答 1 件の信号（書き込む中身）。
#[derive(Debug, Clone, PartialEq)]
pub struct AnswerRetrievalSignal {
    pub thread_id: Uuid,
    pub message_id: Uuid,
    /// 生成の OTel トレース ID。32 桁の小文字 16 進でなければ保存しない（列の CHECK と同じ）。
    pub trace_id: Option<String>,
    /// 検索した順の要約（保存するのは数と関連度の段階・理由だけ。チャンク ID は保存しない）。
    pub searches: Vec<SearchRecord>,
    pub verdict: RetrievalVerdict,
}

/// `searches` 列の 1 要素（数と固定の語彙だけ）。
#[derive(Debug, Serialize)]
struct SearchSummary {
    hits: u32,
    top_relevance: Option<Relevance>,
    reason: Option<&'static str>,
}

/// 理由の語彙（検索 1 回の結果分類・`rag.search.reason` と同じ。migration 0132 の CHECK とも同じ）。
const ZERO_REASONS: [rag::search_outcome::ZeroReason; 6] = rag::search_outcome::ZeroReason::ALL;

/// 記録の理由を固定の語彙へ写す（語彙に無い文字列は保存しない＝自由文を入れない）。
fn known_reason(reason: Option<&str>) -> Option<&'static str> {
    let reason = reason?;
    ZERO_REASONS
        .iter()
        .map(|z| z.as_str())
        .find(|known| *known == reason)
}

/// 保存してよいトレース ID か（32 桁の小文字 16 進）。
fn valid_trace_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl ChatStore {
    /// 回答の信号を 1 行書く（同じ回答に 2 度目が来たら何もしない）。
    ///
    /// tenant_id・org は `ctx` から取り、回答（message）がそのスレッドに属し、スレッドがその
    /// tenant ＋ org のものでなければ書かない（他テナントのスレッド・回答の ID を指す行を作らない）。
    /// 書いたら true。
    ///
    /// # Errors
    ///
    /// DB の書き込みに失敗したとき（外部キー違反・接続断など）。
    pub async fn insert_retrieval_signal(
        &self,
        ctx: &AuthContext,
        signal: &AnswerRetrievalSignal,
    ) -> Result<bool, ChatError> {
        let searches: Vec<SearchSummary> = signal
            .searches
            .iter()
            .map(|s| SearchSummary {
                hits: s.hits,
                top_relevance: s.top_relevance,
                reason: known_reason(s.reason.as_deref()),
            })
            .collect();
        let v = &signal.verdict;
        let cited_search_index: Vec<i32> = v
            .cited_searches
            .iter()
            .map(|n| i32::try_from(*n).unwrap_or(i32::MAX))
            .collect();
        let reasons: Vec<&str> = v.reasons.iter().map(|r| r.as_str()).collect();
        let trace_id = signal.trace_id.as_deref().filter(|t| valid_trace_id(t));
        let n = sqlx::query(
            "INSERT INTO answer_retrieval_signal \
               (message_id, thread_id, org, tenant_id, trace_id, search_count, searches, \
                cited_count, cited_search_index, suspected_miss, reasons) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11 \
             WHERE EXISTS (SELECT 1 FROM message m JOIN thread t ON t.id = m.thread_id \
                           WHERE m.id = $1 AND t.id = $2 AND t.tenant_id = $4 AND t.org = $3) \
             ON CONFLICT (message_id) DO NOTHING",
        )
        .bind(signal.message_id)
        .bind(signal.thread_id)
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .bind(trace_id)
        .bind(i32::try_from(signal.searches.len()).unwrap_or(i32::MAX))
        .bind(Json(&searches))
        .bind(i32::try_from(v.cited).unwrap_or(i32::MAX))
        .bind(&cited_search_index)
        .bind(v.suspected_miss)
        .bind(&reasons)
        .execute(&self.db)
        .await
        .map_err(map_db)?
        .rows_affected();
        Ok(n == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lowercase_32_hex_trace_ids_are_kept() {
        assert!(valid_trace_id("0123456789abcdef0123456789abcdef"));
        assert!(!valid_trace_id("0123456789ABCDEF0123456789ABCDEF"));
        assert!(!valid_trace_id("short"));
        assert!(!valid_trace_id("0123456789abcdef0123456789abcdeg"));
    }

    #[test]
    fn only_known_zero_reasons_are_kept() {
        assert_eq!(known_reason(Some("no_candidates")), Some("no_candidates"));
        assert_eq!(known_reason(Some("all_denied")), Some("all_denied"));
        assert_eq!(known_reason(Some("社外秘の検索語")), None);
        // 旧語彙（rag_search_log の理由）は保存しない（0132 の CHECK で弾かれる）。
        assert_eq!(known_reason(Some("narrow_empty")), None);
        assert_eq!(known_reason(None), None);
        // migration の CHECK と同じ語彙であること（正規表現の選択肢をそのまま突き合わせる）。
        let sql = include_str!("../../../../migrations/0132_answer_retrieval_signal_reason.sql");
        let alts: Vec<String> = ZERO_REASONS
            .iter()
            .map(|z| z.as_str().to_string())
            .collect();
        assert!(
            sql.contains(&format!("^({})$", alts.join("|"))),
            "語彙と CHECK がずれている: {alts:?}"
        );
    }

    #[test]
    fn search_summary_has_no_chunk_ids_or_text() {
        let s = SearchSummary {
            hits: 2,
            top_relevance: Some(Relevance::Low),
            reason: None,
        };
        let json = serde_json::to_value(&s).unwrap_or_default();
        assert_eq!(
            json,
            serde_json::json!({"hits": 2, "top_relevance": "low", "reason": null})
        );
    }
}
