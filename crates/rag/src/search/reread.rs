//! 指定したチャンクを**現在の権限で**読み直す（同じ文脈での再生成・#52 の 3/3）。
//!
//! 回答の文脈の控え（チャンク ID だけ）から、モデルへ渡す本文を組み立て直すための経路。
//! 検索を経ない本文の経路なので、検索と**同じ二段 authz** を自前で通す:
//!
//! 1. pre-filter: 検索と同じ可読集合（[`readable_set`]）でチャンクの `authz_tags` を照合する
//!    （上限超過で縮退したときは検索と同じく tenant 境界だけ）。
//! 2. post-filter: OpenFGA の file 粒度 check（[`post_filter_by_file`]・HigherConsistency）。
//! 3. hydrate: org 境界と `deleted_at is null`（検索の hydrate と同じ述語）。
//!
//! どれかで落ちたチャンク（権限が外れた・削除された・再索引で置き換わった）は返さず、件数だけ
//! 返す。片方の段が誤って許しても、もう片方で落ちる。読んだことは監査に残す。

use std::collections::HashSet;

use authz::AuthContext;
use storage::audit::{AuditAction, AuditEntry, Decision};
use uuid::Uuid;

use crate::authz_filter::{post_filter_by_file, readable_set, PostFilterOutcome};
use crate::error::RagError;
use crate::search::SearchService;
use crate::search_types::SearchResult;
use crate::vector_store::ScoredChunk;

/// 1 回に読み直せるチャンク数の上限（控えは 1 回答ぶん。これを超える要求は先頭だけ読む）。
pub const MAX_REREAD_CHUNKS: usize = 200;

/// 読み直しの結果。
#[derive(Debug, Clone)]
pub struct Reread {
    /// 読めたチャンク（**要求の順**・同じ ID の重複は最初の 1 件だけ）。`relevance` は控えに
    /// 無いので中立（[`crate::Relevance::Medium`]）で埋める。
    pub results: Vec<SearchResult>,
    /// 使えなかったチャンクの数（権限が外れた・削除・再索引で消えた・上限超過で読まなかった）。
    pub dropped: usize,
}

impl SearchService {
    /// `chunk_ids` を現在の権限で読み直す（要求の順を保つ）。
    pub async fn reread_chunks(
        &self,
        ctx: &AuthContext,
        chunk_ids: &[Uuid],
        trail: impl Into<crate::AuditTrail<'_>>,
    ) -> Result<Reread, RagError> {
        let trail = trail.into();
        let mut seen = HashSet::new();
        let wanted: Vec<Uuid> = chunk_ids
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .collect();
        let over = wanted.len().saturating_sub(MAX_REREAD_CHUNKS);
        let wanted = &wanted[..wanted.len().min(MAX_REREAD_CHUNKS)];
        if wanted.is_empty() {
            return Ok(Reread {
                results: Vec::new(),
                dropped: over,
            });
        }

        // 1. pre-filter（可読集合とチャンクの authz_tags の照合）。tenant と org でも絞る。
        let readable =
            readable_set(ctx, self.authz.as_ref(), self.config.readable_tags_max).await?;
        let tags: Option<&[String]> = (!readable.overflowed).then_some(&readable.tags[..]);
        let candidates: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "select c.id, c.node_id from rag_chunk c \
             where c.tenant_id = $1 and c.org = $2 and c.id = any($3) \
               and ($4::text[] is null or c.authz_tags && $4)",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(wanted)
        .bind(tags)
        .fetch_all(&self.pool)
        .await?;

        // 2. post-filter（OpenFGA file 粒度）。
        let scored: Vec<ScoredChunk> = candidates
            .into_iter()
            .map(|(chunk_id, node_id)| ScoredChunk {
                chunk_id,
                node_id,
                score: 0.0,
            })
            .collect();
        let PostFilterOutcome { allowed, .. } =
            post_filter_by_file(ctx, self.authz.as_ref(), scored).await?;

        // 3. hydrate（org 境界・削除済みを落とす）→ 要求の順に並べ直す。
        let rows = self.hydrate(ctx, &allowed).await?;
        let ordered: Vec<(Uuid, f32)> = wanted
            .iter()
            .filter(|id| rows.contains_key(id))
            .map(|id| (*id, 0.0))
            .collect();
        let mut results = self.build_results(ctx, &ordered, &rows).await?;
        for r in &mut results {
            r.relevance = crate::search_types::Relevance::Medium;
        }
        let dropped = over + (wanted.len() - results.len());

        self.audit_reread(ctx, &results, dropped, trail).await?;
        Ok(Reread { results, dropped })
    }

    /// 読み直しを監査に残す（検索を経由しない本文の経路）。
    async fn audit_reread(
        &self,
        ctx: &AuthContext,
        results: &[SearchResult],
        dropped: usize,
        trail: crate::AuditTrail<'_>,
    ) -> Result<(), RagError> {
        let mut metadata = serde_json::json!({
            "purpose": "regenerate_with_context",
            "cited_chunk_ids": results.iter().map(|r| r.chunk_id).collect::<Vec<_>>(),
            "cited_file_ids": results.iter().map(|r| r.file_id).collect::<Vec<_>>(),
            "dropped": dropped,
        });
        trail.annotate(&mut metadata);
        let object_id = trail.message_id.map_or_else(String::new, |m| m.to_string());
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::RagDocRead,
                    object_type: "answer_context",
                    object_id: &object_id,
                    decision: Decision::Allow,
                    trace_id: trail.trace_id,
                    metadata,
                },
            )
            .await?;
        Ok(())
    }
}
