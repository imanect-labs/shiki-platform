//! 版のチャンク列（`rag_chunk`）と解析品質（`rag_parse_quality`）の読み出し（#44）。
//!
//! 文書がどう切られて検索に入ったか・解析の出来はどうだったかを、読める本人が確かめるための窓。
//!
//! **認可は呼び出し側が StorageService で済ませた証拠（[`storage::Node`]）を受け取る形にする**
//! （`blocks.rs` と同じ・単一チョークポイント）。ここで独自の権限判定はしない。加えて tenant_id と
//! org で必ず絞る。

use authz::AuthContext;
use storage::audit::{AuditAction, AuditEntry, Decision};

use crate::error::RagError;
use crate::quality::{QualitySignal, VersionQuality};
use crate::search::SearchService;
use crate::search_types::{DocChunk, DocChunksPage, DocChunksQuality};
use crate::store;

/// 1 回に返すチャンク数の上限（大きな文書でも窓で引く・全件取得しない）。
pub(crate) const MAX_CHUNKS_PER_PAGE: u32 = 200;
/// 1 チャンクの本文の上限（文字）。表チャンクは分割しないので、これを超える分は切り詰める。
pub(crate) const MAX_CHUNK_CONTENT_CHARS: i32 = 20_000;
/// 1 回の応答に載せる本文の合計の上限（文字）。超えたら窓をそこで切り、続きは `next_from` で読む。
/// 先頭の 1 件は必ず返す（上限より大きくても進めなくならないように）。
pub(crate) const MAX_PAGE_CONTENT_CHARS: usize = 100_000;

impl SearchService {
    /// `node` の版 `version` のチャンク列を ordinal `from` から `limit` 件と、版の解析品質を返す。
    pub async fn version_chunks(
        &self,
        ctx: &AuthContext,
        node: &storage::Node,
        version: i64,
        from: i32,
        limit: u32,
        trace_id: Option<&str>,
    ) -> Result<DocChunksPage, RagError> {
        let limit = limit.clamp(1, MAX_CHUNKS_PER_PAGE);
        // 1 件多く取り、続きがあるかを判定する。
        let rows = store::chunks_window(
            &self.pool,
            ctx,
            node.id,
            version,
            from,
            i64::from(limit) + 1,
            MAX_CHUNK_CONTENT_CHARS,
        )
        .await?;
        let (chunks, next_from) = cut_window(rows, limit as usize, MAX_PAGE_CONTENT_CHARS);
        let quality = store::parse_quality(&self.pool, ctx, node.id, version)
            .await?
            .map(|row| to_quality(row.metrics, &row.signals));
        // メタデータの参照（get_metadata）とは別に、本文を読み出したことを残す（design §4.9）。
        let first = chunks.first().map(|c| c.ordinal);
        let last = chunks.last().map(|c| c.ordinal);
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::FileChunksRead,
                    object_type: "file",
                    object_id: &node.id.to_string(),
                    decision: Decision::Allow,
                    trace_id,
                    metadata: serde_json::json!({
                        "version": version,
                        "ordinals": [first, last],
                    }),
                },
            )
            .await?;
        Ok(DocChunksPage {
            chunks,
            next_from,
            quality,
        })
    }
}

/// 窓を件数（`limit`）と本文の合計（`budget` 文字）で切る。続きがあれば次の ordinal を返す。
///
/// `rows` は `limit + 1` 件まで（1 件多いのは続きの有無の判定用）。先頭の 1 件は必ず残す。
fn cut_window(
    mut rows: Vec<DocChunk>,
    limit: usize,
    budget: usize,
) -> (Vec<DocChunk>, Option<i32>) {
    let mut used = 0usize;
    let mut keep = 0usize;
    for row in rows.iter().take(limit) {
        let len = row.content.chars().count();
        if keep > 0 && used + len > budget {
            break;
        }
        used += len;
        keep += 1;
    }
    let next_from = rows.get(keep).map(|c| c.ordinal);
    rows.truncate(keep);
    (rows, next_from)
}

/// 保存された行を応答の形にする。metrics の形が読めなければ null（本文の窓は返す）、未知の信号は捨てる。
fn to_quality(metrics: serde_json::Value, signals: &[String]) -> DocChunksQuality {
    let metrics = match serde_json::from_value::<VersionQuality>(metrics) {
        Ok(m) => Some(m),
        Err(e) => {
            tracing::warn!(category = ?e.classify(), "保存された解析品質を読めない");
            None
        }
    };
    DocChunksQuality {
        metrics,
        signals: signals
            .iter()
            .filter_map(|s| QualitySignal::parse(s))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_quality_is_read_back_typed() {
        let q = to_quality(
            serde_json::json!({
                "parse": { "parser": "docling", "page_count": 3, "pages_with_text": 2,
                           "heading_levels": { "1": 2 } },
                "chunks": { "count": 4, "p50": 120, "short_ratio": 0.25 }
            }),
            &[
                "no_text_pages".into(),
                "unknown_signal".into(),
                "fallback".into(),
            ],
        );
        let m = q.metrics.expect("読める");
        let parse = m.parse.expect("worker の数値");
        assert_eq!(parse.page_count, 3);
        assert_eq!(parse.heading_levels.get(&1), Some(&2));
        assert_eq!(m.chunks.count, 4);
        assert_eq!(
            q.signals,
            vec![QualitySignal::NoTextPages, QualitySignal::Fallback],
            "未知の語は捨てる"
        );
    }

    fn chunk(ordinal: i32, chars: usize) -> DocChunk {
        DocChunk {
            ordinal,
            id: uuid::Uuid::nil(),
            parent_id: None,
            kind: crate::types::ChunkKind::Leaf,
            page: None,
            heading_path: vec![],
            content: "あ".repeat(chars),
            char_count: i32::try_from(chars).unwrap(),
            content_truncated: false,
        }
    }

    fn ordinals(rows: &[DocChunk]) -> Vec<i32> {
        rows.iter().map(|c| c.ordinal).collect()
    }

    #[test]
    fn window_is_cut_by_count_and_reports_next() {
        // limit 2 に対して 3 件（1 件多い）→ 2 件と次の ordinal。
        let (rows, next) = cut_window(vec![chunk(0, 5), chunk(1, 5), chunk(2, 5)], 2, 100);
        assert_eq!(ordinals(&rows), vec![0, 1]);
        assert_eq!(next, Some(2));
        // 続きが無ければ next は None。
        let (rows, next) = cut_window(vec![chunk(4, 5), chunk(5, 5)], 2, 100);
        assert_eq!(ordinals(&rows), vec![4, 5]);
        assert_eq!(next, None);
    }

    #[test]
    fn window_is_cut_by_content_budget_but_keeps_first() {
        // 合計が 25 文字の上限を超える手前で切り、続きはその行から。
        let (rows, next) = cut_window(vec![chunk(0, 10), chunk(1, 10), chunk(2, 10)], 10, 25);
        assert_eq!(ordinals(&rows), vec![0, 1]);
        assert_eq!(next, Some(2));
        // 先頭 1 件が上限より大きくても返す（進めなくならない）。
        let (rows, next) = cut_window(vec![chunk(7, 50), chunk(8, 1)], 10, 25);
        assert_eq!(ordinals(&rows), vec![7]);
        assert_eq!(next, Some(8));
        // 空の窓。
        let (rows, next) = cut_window(vec![], 10, 25);
        assert!(rows.is_empty());
        assert_eq!(next, None);
    }

    #[test]
    fn unreadable_metrics_become_null() {
        let q = to_quality(serde_json::json!({ "chunks": "broken" }), &[]);
        assert!(q.metrics.is_none());
        assert!(q.signals.is_empty());
    }
}
