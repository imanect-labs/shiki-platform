//! 取りこぼしの診断: 「本当はこの文書に書いてあった」と本人が選んだ文書が、検索のどの段で
//! 落ちたかを調べる（👎「見つからなかった」の期待した文書）。
//!
//! - **本人の `AuthContext` で走らせる。** 期待した文書がひとつでも本人に読めなければ、何も
//!   調べずに [`DiagnoseOutcome::Unreadable`] を返す（読めない文書の索引状態や順位を出すと、
//!   存在や中身の手がかりを漏らすため）。呼び出し側は 404 にする。
//! - 段取りは [`SearchService::search`] と同じ（pre-filter → 取得 → RRF → post-filter → 採択
//!   → rerank プール → rerank → 下限 → top_k）。ただし取得はバックフィルせず、最初から上限
//!   （`MAX_FETCH_K`）で 1 回引く。知識スコープ・モデルの絞り込みは掛けない（回答時の絞り込みは
//!   残っていないので、全可読範囲で調べる）。
//! - **本文も質問も返さない・残さない。** 返すのは文書ごとの段階・順位・スコアだけ。監査には
//!   既存の引用監査を使わず、検索語の HMAC・期待した文書・段階だけを `rag.diagnose` で残す。

use std::collections::{HashMap, HashSet};

use authz::AuthContext;
use serde::{Deserialize, Serialize};
use storage::audit::{AuditAction, AuditEntry, Decision};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::authz_filter::{file_decisions, post_filter_by_file, readable_set};
use crate::embedding::EmbedInput;
use crate::error::RagError;
use crate::fusion::{rrf_fuse, RRF_K};
use crate::search_types::SearchMode;
use crate::vector_store::{PreFilter, ScoredChunk, VectorSearch};

use super::{SearchService, MAX_FETCH_K};

/// 1 回に診断できる文書の上限。
pub const MAX_DIAGNOSE_FILES: usize = 5;

/// 期待した文書が落ちた段階（早い段から順）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MissStage {
    /// 索引に行が無く、索引の処理も見当たらない（未対応の形式など）。
    NotIndexed,
    /// 索引の処理中（検索の準備中）。
    Indexing,
    /// 索引の処理が失敗した。
    IndexFailed,
    /// 検索の取得の窓（dense / keyword の上位）に入らなかった。
    NotRetrieved,
    /// 取得はされたが、権限の再確認（post-filter）や削除・組織の境界で落ちた。
    Dropped,
    /// 取得はされたが、rerank に渡す上位（rerank プール）に入らなかった。
    OutsideRerankPool,
    /// rerank のスコアが下限（`min_rerank_score`）未満で落ちた。
    BelowMinScore,
    /// 下限は越えたが、返す件数（top_k）の外だった。
    OutsideTopK,
    /// 検索の結果に入っていた（回答の生成側で使われなかった）。
    Included,
}

impl MissStage {
    /// 保存値（`message_feedback_expected.stage` の CHECK と同じ）。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            MissStage::NotIndexed => "not_indexed",
            MissStage::Indexing => "indexing",
            MissStage::IndexFailed => "index_failed",
            MissStage::NotRetrieved => "not_retrieved",
            MissStage::Dropped => "dropped",
            MissStage::OutsideRerankPool => "outside_rerank_pool",
            MissStage::BelowMinScore => "below_min_score",
            MissStage::OutsideTopK => "outside_top_k",
            MissStage::Included => "included",
        }
    }

    /// すべての段階（保存値の検証・型の対応のテストに使う）。
    pub const ALL: &'static [MissStage] = &[
        MissStage::NotIndexed,
        MissStage::Indexing,
        MissStage::IndexFailed,
        MissStage::NotRetrieved,
        MissStage::Dropped,
        MissStage::OutsideRerankPool,
        MissStage::BelowMinScore,
        MissStage::OutsideTopK,
        MissStage::Included,
    ];

    /// 保存値から戻す。
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|m| m.as_str() == s)
    }
}

/// 期待した文書 1 件の診断結果（本文・質問は含まない）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FileDiagnosis {
    pub file_id: Uuid,
    pub stage: MissStage,
    /// dense（ベクトル）検索での順位（1 始まり・チャンク単位でその文書の最上位）。窓の外は None。
    pub dense_rank: Option<u32>,
    /// keyword（全文）検索での順位。窓の外は None。
    pub keyword_rank: Option<u32>,
    /// rerank 後の順位。rerank に届かなかったら None。
    pub rerank_rank: Option<u32>,
    /// 最も良いスコア。rerank に届いたら rerank の生スコア、届かなければ dense の類似度。
    pub score: Option<f32>,
}

/// 診断の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum DiagnoseOutcome {
    /// 期待した文書の中に、本人が読めない（または組織外・削除済み・フォルダ）ものがあった。
    Unreadable,
    /// 文書ごとの結果（入力の順）。
    Done(Vec<FileDiagnosis>),
}

/// 索引の状態（検索に出られる状態か）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexState {
    Indexed,
    Missing(MissStage),
}

impl SearchService {
    /// 期待した文書が、この質問の検索でどの段まで残ったかを調べる（本人の権限で）。
    ///
    /// `files` は重複を除いて最大 [`MAX_DIAGNOSE_FILES`] 件（超えたら設定エラー）。
    pub async fn diagnose(
        &self,
        ctx: &AuthContext,
        query: &str,
        files: &[Uuid],
        trail: crate::AuditTrail<'_>,
    ) -> Result<DiagnoseOutcome, RagError> {
        let mut uniq: Vec<Uuid> = Vec::with_capacity(files.len());
        for f in files {
            if !uniq.contains(f) {
                uniq.push(*f);
            }
        }
        if uniq.is_empty() || uniq.len() > MAX_DIAGNOSE_FILES {
            return Err(RagError::Config(format!(
                "診断する文書は 1〜{MAX_DIAGNOSE_FILES} 件です"
            )));
        }
        if !self.files_readable(ctx, &uniq).await? {
            return Ok(DiagnoseOutcome::Unreadable);
        }
        let index = self.index_states(ctx, &uniq).await?;
        let searchable: Vec<Uuid> = uniq
            .iter()
            .copied()
            .filter(|f| index.get(f) == Some(&IndexState::Indexed))
            .collect();
        let mut traced = if searchable.is_empty() {
            HashMap::new()
        } else {
            self.trace_files(ctx, query, &searchable).await?
        };
        let mut out = Vec::with_capacity(uniq.len());
        for f in &uniq {
            let d = match index.get(f) {
                Some(IndexState::Missing(stage)) => FileDiagnosis {
                    file_id: *f,
                    stage: *stage,
                    dense_rank: None,
                    keyword_rank: None,
                    rerank_rank: None,
                    score: None,
                },
                _ => traced.remove(f).unwrap_or(FileDiagnosis {
                    file_id: *f,
                    stage: MissStage::NotRetrieved,
                    dense_rank: None,
                    keyword_rank: None,
                    rerank_rank: None,
                    score: None,
                }),
            };
            out.push(d);
        }
        self.audit_diagnosis(ctx, query, &out, trail).await?;
        Ok(DiagnoseOutcome::Done(out))
    }

    /// 全部が本人に読める・この組織の・削除されていない file か（OpenFGA の viewer と node 行）。
    async fn files_readable(&self, ctx: &AuthContext, files: &[Uuid]) -> Result<bool, RagError> {
        let live: Vec<Uuid> = sqlx::query_scalar(
            "select id from node \
             where tenant_id = $1 and org = $2 and id = any($3) \
               and kind = 'file' and deleted_at is null",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(files)
        .fetch_all(&self.pool)
        .await?;
        if live.len() != files.len() {
            return Ok(false);
        }
        let decisions = file_decisions(ctx, self.authz.as_ref(), files.to_vec()).await?;
        Ok(files
            .iter()
            .all(|f| decisions.get(f).copied().unwrap_or(false)))
    }

    /// 文書ごとの索引の状態。検索に使う leaf / table のチャンクがあれば索引済み。無ければ
    /// 最新の索引ジョブの状態で「処理中」「失敗」「未索引」に分ける。
    async fn index_states(
        &self,
        ctx: &AuthContext,
        files: &[Uuid],
    ) -> Result<HashMap<Uuid, IndexState>, RagError> {
        let indexed: HashSet<Uuid> = sqlx::query_scalar::<_, Uuid>(
            "select distinct node_id from rag_chunk \
             where tenant_id = $1 and node_id = any($2) and kind in ('leaf', 'table')",
        )
        .bind(ctx.tenant_id())
        .bind(files)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .collect();
        let jobs: Vec<(Uuid, String)> = sqlx::query_as(
            "select distinct on (node_id) node_id, status from rag_ingest_job \
             where tenant_id = $1 and node_id = any($2) \
             order by node_id, version desc, updated_at desc",
        )
        .bind(ctx.tenant_id())
        .bind(files)
        .fetch_all(&self.pool)
        .await?;
        let jobs: HashMap<Uuid, String> = jobs.into_iter().collect();
        Ok(files
            .iter()
            .map(|f| {
                let state = if indexed.contains(f) {
                    IndexState::Indexed
                } else {
                    IndexState::Missing(index_miss_stage(jobs.get(f).map(String::as_str)))
                };
                (*f, state)
            })
            .collect())
    }

    /// 検索の段取りを 1 回なぞり、期待した文書ごとの最上位チャンクの行方を記録する。
    async fn trace_files(
        &self,
        ctx: &AuthContext,
        query: &str,
        files: &[Uuid],
    ) -> Result<HashMap<Uuid, FileDiagnosis>, RagError> {
        let top_k = self.config.default_top_k.clamp(1, self.config.max_top_k);
        let readable =
            readable_set(ctx, self.authz.as_ref(), self.config.readable_tags_max).await?;
        let prefilter = if readable.overflowed {
            PreFilter::TenantOnly
        } else {
            PreFilter::Tags(readable.tags)
        };
        let query_vector = self
            .embedder
            .embed(ctx, EmbedInput::Query, &[query.to_string()])
            .await?
            .vectors
            .into_iter()
            .next();
        let (dense, keyword) = self
            .retrieve(
                ctx,
                query,
                query_vector.as_deref(),
                SearchMode::Hybrid,
                MAX_FETCH_K,
                &prefilter,
                &[],
                &[],
            )
            .await?;

        let mut diag: HashMap<Uuid, FileDiagnosis> = files
            .iter()
            .map(|f| {
                (
                    *f,
                    FileDiagnosis {
                        file_id: *f,
                        stage: MissStage::NotRetrieved,
                        dense_rank: best_rank(&dense, *f),
                        keyword_rank: best_rank(&keyword, *f),
                        rerank_rank: None,
                        score: best_score(&dense, *f),
                    },
                )
            })
            .collect();

        // 取得された文書は、以降の段で落ちるまで「権限・削除で落ちた」扱いにしておく。
        let fused = rrf_fuse(&[&dense, &keyword], RRF_K);
        for c in &fused {
            if let Some(d) = diag.get_mut(&c.node_id) {
                d.stage = MissStage::Dropped;
            }
        }
        let allowed = post_filter_by_file(ctx, self.authz.as_ref(), fused)
            .await?
            .allowed;
        let live = self.live_chunk_ids(ctx, &allowed).await?;
        let mut allowed: Vec<ScoredChunk> = allowed
            .into_iter()
            .filter(|c| live.contains(&c.chunk_id))
            .collect();
        allowed.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.chunk_id.cmp(&b.chunk_id))
        });
        for c in &allowed {
            if let Some(d) = diag.get_mut(&c.node_id) {
                d.stage = MissStage::OutsideRerankPool;
            }
        }
        allowed.truncate(self.config.rerank_pool.max(top_k));
        let rows = self.hydrate(ctx, &allowed).await?;
        allowed.retain(|c| rows.contains_key(&c.chunk_id));
        let ranked = self.rerank(ctx, query, &allowed, &rows).await?;
        let node_of: HashMap<Uuid, Uuid> =
            allowed.iter().map(|c| (c.chunk_id, c.node_id)).collect();
        let min = self.config.min_rerank_score;
        let mut kept = 0usize;
        for (i, (chunk, score)) in ranked.iter().enumerate() {
            let above = min.is_none_or(|m| *score >= m);
            if above {
                kept += 1;
            }
            let Some(d) = node_of.get(chunk).and_then(|n| diag.get_mut(n)) else {
                continue;
            };
            if d.rerank_rank.is_some() {
                continue; // その文書の最上位チャンクだけを見る。
            }
            d.rerank_rank = Some((i + 1) as u32);
            d.score = Some(*score);
            d.stage = if !above {
                MissStage::BelowMinScore
            } else if kept > top_k {
                MissStage::OutsideTopK
            } else {
                MissStage::Included
            };
        }

        // 窓の外の文書は、その文書だけに絞った dense 検索で最良の類似度を出す（どれだけ遠いか）。
        if let Some(vector) = query_vector.as_deref() {
            for d in diag.values_mut() {
                if d.stage == MissStage::NotRetrieved && d.score.is_none() {
                    let tag = ctx.ns().file(&d.file_id.to_string()).as_str().to_string();
                    let hit = self
                        .vector
                        .search(
                            ctx,
                            &VectorSearch {
                                vector,
                                limit: 1,
                                prefilter: &prefilter,
                                scope_tags: std::slice::from_ref(&tag),
                                exclude: &[],
                            },
                        )
                        .await?;
                    d.score = hit.first().map(|c| c.score);
                }
            }
        }
        Ok(diag)
    }

    /// 診断の監査（検索語は HMAC だけ。引用としては記録しない）。
    async fn audit_diagnosis(
        &self,
        ctx: &AuthContext,
        query: &str,
        out: &[FileDiagnosis],
        trail: crate::AuditTrail<'_>,
    ) -> Result<(), RagError> {
        let query_hmac = self.query_hash_key.digest(ctx.tenant_id(), query);
        let mut metadata = serde_json::json!({
            "query_hmac": query_hmac,
            "expected": out
                .iter()
                .map(|d| serde_json::json!({"file_id": d.file_id, "stage": d.stage.as_str()}))
                .collect::<Vec<_>>(),
        });
        trail.annotate(&mut metadata);
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::RagDiagnose,
                    object_type: "rag_query",
                    object_id: &query_hmac,
                    decision: Decision::Allow,
                    trace_id: trail.trace_id,
                    metadata,
                },
            )
            .await?;
        Ok(())
    }
}

/// 索引ジョブの最新の状態 → 索引に無い理由。
fn index_miss_stage(job_status: Option<&str>) -> MissStage {
    match job_status {
        Some("running") => MissStage::Indexing,
        Some("failed" | "dead") => MissStage::IndexFailed,
        // succeeded / skipped でチャンクが無い（空の文書・未対応の形式）か、ジョブ自体が無い。
        _ => MissStage::NotIndexed,
    }
}

/// その文書の最上位チャンクの順位（1 始まり）。
fn best_rank(hits: &[ScoredChunk], file: Uuid) -> Option<u32> {
    hits.iter()
        .position(|c| c.node_id == file)
        .map(|i| (i + 1) as u32)
}

/// その文書の最良スコア（並びは降順の前提なので最初の一致）。
fn best_score(hits: &[ScoredChunk], file: Uuid) -> Option<f32> {
    hits.iter().find(|c| c.node_id == file).map(|c| c.score)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(node: Uuid, score: f32) -> ScoredChunk {
        ScoredChunk {
            chunk_id: Uuid::new_v4(),
            node_id: node,
            score,
        }
    }

    #[test]
    fn stage_strings_round_trip() {
        for s in MissStage::ALL {
            assert_eq!(MissStage::parse(s.as_str()), Some(*s));
            let json = serde_json::to_value(s).unwrap();
            assert_eq!(json, serde_json::json!(s.as_str()));
        }
        assert_eq!(MissStage::parse("ghost"), None);
    }

    #[test]
    fn index_job_status_maps_to_stage() {
        assert_eq!(index_miss_stage(Some("running")), MissStage::Indexing);
        assert_eq!(index_miss_stage(Some("failed")), MissStage::IndexFailed);
        assert_eq!(index_miss_stage(Some("dead")), MissStage::IndexFailed);
        assert_eq!(index_miss_stage(Some("succeeded")), MissStage::NotIndexed);
        assert_eq!(index_miss_stage(None), MissStage::NotIndexed);
    }

    #[test]
    fn rank_is_the_best_chunk_of_the_file() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let hits = vec![hit(a, 0.9), hit(b, 0.8), hit(b, 0.7)];
        assert_eq!(best_rank(&hits, b), Some(2));
        assert_eq!(best_score(&hits, b), Some(0.8));
        assert_eq!(best_rank(&hits, Uuid::new_v4()), None);
    }
}
