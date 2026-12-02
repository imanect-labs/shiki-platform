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
use crate::search_types::{DocChunksPage, DocChunksQuality};
use crate::store;

/// 1 回に返すチャンク数の上限（大きな文書でも窓で引く・全件取得しない）。
pub(crate) const MAX_CHUNKS_PER_PAGE: u32 = 200;
/// 1 チャンクで返す本文の上限（文字）。表チャンクは分割しないので、続きは `content_offset` で読む。
pub(crate) const MAX_CHUNK_CONTENT_CHARS: i32 = 20_000;
/// 見出しの文脈の段数と、1 段の文字数の上限。
pub(crate) const MAX_HEADINGS: i32 = 16;
pub(crate) const MAX_HEADING_CHARS: i32 = 200;
/// 1 回の応答に載せる本文＋見出しの合計の上限（文字）。超えたら窓をそこで切り、続きは `next_from`
/// で読む。先頭の 1 件は必ず返す（上限より大きくても進めなくならないように）。DB の中で判定する。
pub(crate) const MAX_PAGE_CHARS: i64 = 100_000;

impl SearchService {
    /// `node` の版 `version` のチャンク列を ordinal `from` から `limit` 件と、版の解析品質を返す。
    ///
    /// `content_offset` は先頭（ordinal = `from`）のチャンクの本文を読み始める文字位置
    /// （上限で切れた長いチャンクの続きを読む）。
    #[allow(clippy::too_many_arguments)] // 窓（from・limit・offset）と認可済み Node・監査の trace は本質的。
    pub async fn version_chunks(
        &self,
        ctx: &AuthContext,
        node: &storage::Node,
        version: i64,
        from: i32,
        limit: u32,
        content_offset: i32,
        trace_id: Option<&str>,
    ) -> Result<DocChunksPage, RagError> {
        let window = store::ChunkWindow {
            from,
            limit: i64::from(limit.clamp(1, MAX_CHUNKS_PER_PAGE)),
            content_offset,
            max_content_chars: MAX_CHUNK_CONTENT_CHARS,
            max_headings: MAX_HEADINGS,
            max_heading_chars: MAX_HEADING_CHARS,
            budget_chars: MAX_PAGE_CHARS,
        };
        let (chunks, next_from) =
            store::chunks_window(&self.pool, ctx, node.id, version, window).await?;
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
                        "content_offset": content_offset,
                    }),
                },
            )
            .await?;
        let skipped = crate::pipeline::indexer::ingest_skip(
            node.content_type.as_deref(),
            &node.name,
            node.size_bytes,
            self.config.max_parse_bytes,
        );
        Ok(DocChunksPage {
            chunks,
            next_from,
            quality,
            skipped,
        })
    }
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

    #[test]
    fn unreadable_metrics_become_null() {
        let q = to_quality(serde_json::json!({ "chunks": "broken" }), &[]);
        assert!(q.metrics.is_none());
        assert!(q.signals.is_empty());
    }
}
