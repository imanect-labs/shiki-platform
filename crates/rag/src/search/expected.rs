//! 👎「見つからなかった」で本人が選んだ「出てほしかった文書」（複数）の診断。
//!
//! 判定そのものは取りこぼし診断（[`SearchService::diagnose`]・`diagnose.rs`）をそのまま使い、
//! ここでは次の 2 つだけを足す。
//!
//! - **全件を先に確かめる。** 選ばれた文書がひとつでも本人に読めなければ（存在しない・別 org・
//!   削除済みを含む）、どの文書も診断せずに [`DiagnoseOutcome::Unreadable`] を返す（呼び出し側は
//!   404）。読める文書だけ先に診断してしまうと、途中で止まった件数から読めない文書の有無が分かる。
//! - **保存用の要約にする。** 診断の詳細（[`SearchDiagnosis`]）から、フィードバックに残す
//!   段階・順位・スコアだけを取り出す（[`FileDiagnosis`]）。本文・質問は含まない。

use authz::AuthContext;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::diagnose_types::{DiagnoseStage, SearchDiagnosis};
use crate::error::RagError;
use crate::search::SearchService;
use crate::search_types::SearchMode;

/// 1 回に診断できる文書の上限。
pub const MAX_DIAGNOSE_FILES: usize = 5;

/// 期待した文書が落ちた段階（フィードバックに残す要約・早い段から順）。
///
/// 取りこぼし診断の [`DiagnoseStage`] を、本人に一言で伝えられる粒度にまとめたもの。索引落ちは
/// 取り込みジョブの状態で「準備中」「失敗」「対象外」に分ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MissStage {
    /// 索引に行が無く、取り込みも進んでいない（未対応の形式など）。
    NotIndexed,
    /// 取り込みの処理中（検索の準備中）。
    Indexing,
    /// 取り込みが失敗した。
    IndexFailed,
    /// 検索の取得（dense / keyword）の候補に入らなかった。
    NotRetrieved,
    /// 読める範囲（pre-filter）や権限の最終判定（post-filter）で落ちた。本人には出さない。
    Dropped,
    /// 候補には入ったが、rerank に渡す上位（rerank プール）に入らなかった。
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

    /// すべての段階（保存値の検証・表示順に使う）。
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

/// 期待した文書 1 件の診断の要約（本文・質問は含まない）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FileDiagnosis {
    pub file_id: Uuid,
    pub stage: MissStage,
    /// dense（ベクトル）検索での順位（1 始まり・その文書の最良チャンク）。圏外は None。
    pub dense_rank: Option<u32>,
    /// keyword（全文）検索での順位。圏外は None。
    pub keyword_rank: Option<u32>,
    /// rerank 後の順位。rerank に届かなかったら None。
    pub rerank_rank: Option<u32>,
    /// 最も良いスコア。rerank に届いたら rerank の生スコア、届かなければ dense の類似度。
    pub score: Option<f32>,
}

impl FileDiagnosis {
    /// 取りこぼし診断の結果を、フィードバックに残す要約にする。
    ///
    /// `ingest_pending` は、取り込みがまだ始まっていない（outbox・取り込みキューで待っている）か。
    /// 取り込みジョブの行は処理が始まるまで作られないので、待っている文書を「対象外」と誤らないために
    /// 別に渡す。待っていれば、前の版のジョブの状態より優先して「準備中」にする。
    #[must_use]
    pub fn from_diagnosis(d: &SearchDiagnosis, ingest_pending: bool) -> Self {
        let stage = match d.dropped_at {
            DiagnoseStage::Index | DiagnoseStage::StaleVersion if ingest_pending => {
                MissStage::Indexing
            }
            DiagnoseStage::Index => match d.index.job_status.as_deref() {
                Some("running") => MissStage::Indexing,
                Some("failed" | "dead") => MissStage::IndexFailed,
                // succeeded / skipped でチャンクが無い（空・未対応の形式）か、ジョブ自体が無い。
                _ => MissStage::NotIndexed,
            },
            // 最新の内容がまだ索引に入っていない（旧版のまま）。新しい版の取り込みが待ち・実行中なら
            // 「準備中」、失敗していれば「準備に失敗」。状態が分からなければ「準備中」とみなす。
            DiagnoseStage::StaleVersion => match d.index.job_status.as_deref() {
                Some("failed" | "dead") => MissStage::IndexFailed,
                _ => MissStage::Indexing,
            },
            DiagnoseStage::Readable | DiagnoseStage::PostFilter => MissStage::Dropped,
            DiagnoseStage::Dense | DiagnoseStage::Keyword | DiagnoseStage::Retrieval => {
                MissStage::NotRetrieved
            }
            DiagnoseStage::Fusion => MissStage::OutsideRerankPool,
            DiagnoseStage::Rerank => MissStage::BelowMinScore,
            // rerank で押し出された分も、利用者から見れば「上位の件数に入らなかった」。
            DiagnoseStage::TopK | DiagnoseStage::RerankDemoted => MissStage::OutsideTopK,
            DiagnoseStage::Found => MissStage::Included,
        };
        let rerank_score = d.rerank.as_ref().and_then(|r| r.score);
        FileDiagnosis {
            file_id: d.file_id,
            stage,
            dense_rank: d.dense.as_ref().and_then(|r| r.rank),
            keyword_rank: d.keyword.as_ref().and_then(|r| r.rank),
            rerank_rank: d.rerank.as_ref().and_then(|r| r.rank),
            score: rerank_score.or_else(|| d.dense.as_ref().and_then(|r| r.score)),
        }
    }
}

/// 複数文書の診断の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum DiagnoseOutcome {
    /// 期待した文書の中に、本人が読めない（または存在しない・別 org・削除済み）ものがあった。
    Unreadable,
    /// 文書ごとの要約（入力の順・重複は除く）。
    Done(Vec<FileDiagnosis>),
}

impl SearchService {
    /// 期待した文書（1〜[`MAX_DIAGNOSE_FILES`] 件）を、本人の権限で同じ質問について診断する。
    ///
    /// 全件の読み取り可否を先に確かめ、ひとつでも読めなければ何も診断しない。読める場合は文書ごとに
    /// [`Self::diagnose`] を回す（監査は 1 文書 1 行の `rag.diagnose`）。
    pub async fn diagnose_expected(
        &self,
        ctx: &AuthContext,
        query: &str,
        files: &[Uuid],
        trace_id: Option<&str>,
    ) -> Result<DiagnoseOutcome, RagError> {
        // 重複を除く前に件数で弾く（呼び出し側が大量の ID を渡しても重複除去に時間を使わない）。
        if files.len() > MAX_DIAGNOSE_FILES * 2 {
            return Err(RagError::Config(format!(
                "診断する文書は 1〜{MAX_DIAGNOSE_FILES} 件です"
            )));
        }
        let mut seen = std::collections::HashSet::with_capacity(files.len());
        let uniq: Vec<Uuid> = files.iter().copied().filter(|f| seen.insert(*f)).collect();
        if uniq.is_empty() || uniq.len() > MAX_DIAGNOSE_FILES {
            return Err(RagError::Config(format!(
                "診断する文書は 1〜{MAX_DIAGNOSE_FILES} 件です"
            )));
        }
        for f in &uniq {
            if !self.can_view_live_file(ctx, *f).await? {
                return Ok(DiagnoseOutcome::Unreadable);
            }
        }
        let mut out = Vec::with_capacity(uniq.len());
        for f in uniq {
            match self
                .diagnose(ctx, query, f, None, SearchMode::Hybrid, trace_id)
                .await
            {
                Ok(d) => {
                    let pending = matches!(
                        d.dropped_at,
                        DiagnoseStage::Index | DiagnoseStage::StaleVersion
                    ) && self.ingest_pending(ctx, f).await?;
                    out.push(FileDiagnosis::from_diagnosis(&d, pending));
                }
                // 先の確認と診断の間に権限が剥奪された・削除された。
                Err(RagError::NotFound) => return Ok(DiagnoseOutcome::Unreadable),
                Err(e) => return Err(e),
            }
        }
        Ok(DiagnoseOutcome::Done(out))
    }

    /// 文書の取り込みが、まだ始まらずに待っているか（outbox で relay 待ち・`rag_ingest` キューで
    /// consumer 待ち）。`rag_ingest_job` の行は consumer が処理を始めるまで作られない。
    async fn ingest_pending(&self, ctx: &AuthContext, file: Uuid) -> Result<bool, RagError> {
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM storage_event_outbox \
                             WHERE tenant_id = $1 AND node_id = $2 AND processed_at IS NULL) \
                 OR EXISTS (SELECT 1 FROM job_queue \
                             WHERE queue = $3 AND tenant_id = $1 AND payload ->> 'node_id' = $4)",
        )
        .bind(ctx.tenant_id())
        .bind(file)
        .bind(crate::pipeline::RAG_INGEST_QUEUE)
        .bind(file.to_string())
        .fetch_one(&self.pool)
        .await?;
        Ok(pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnose_types::{IndexDiagnosis, RerankDiagnosis, RetrievalDiagnosis};

    fn diag(stage: DiagnoseStage, job: Option<&str>) -> SearchDiagnosis {
        SearchDiagnosis {
            file_id: Uuid::nil(),
            mode: SearchMode::Hybrid,
            top_k: 5,
            dropped_at: stage,
            index: IndexDiagnosis {
                job_status: job.map(str::to_string),
                job_version: None,
                job_has_error: false,
                chunk_count: 0,
                embedding_model_versions: vec![],
                model_matches: false,
                content_version: None,
                indexed_version: None,
            },
            readable: None,
            dense: Some(RetrievalDiagnosis {
                round: Some(1),
                rank: Some(7),
                score: Some(0.4),
            }),
            keyword: None,
            post_filter_allowed: None,
            fusion: None,
            rerank: None,
            final_rank: None,
        }
    }

    #[test]
    fn stage_strings_round_trip() {
        for s in MissStage::ALL {
            assert_eq!(MissStage::parse(s.as_str()), Some(*s));
            assert_eq!(
                serde_json::to_value(s).unwrap(),
                serde_json::json!(s.as_str())
            );
        }
        assert_eq!(MissStage::parse("ghost"), None);
    }

    #[test]
    fn stale_version_is_indexing_unless_the_new_version_failed() {
        let s = |job, pending| {
            FileDiagnosis::from_diagnosis(&diag(DiagnoseStage::StaleVersion, job), pending).stage
        };
        assert_eq!(s(None, false), MissStage::Indexing);
        assert_eq!(s(Some("running"), false), MissStage::Indexing);
        assert_eq!(s(Some("succeeded"), false), MissStage::Indexing);
        assert_eq!(s(Some("failed"), false), MissStage::IndexFailed);
        assert_eq!(s(Some("dead"), false), MissStage::IndexFailed);
        // 新しい版が待っていれば、前の失敗より準備中を優先する。
        assert_eq!(s(Some("failed"), true), MissStage::Indexing);
    }

    #[test]
    fn index_stage_splits_by_job_status() {
        let s = |job| FileDiagnosis::from_diagnosis(&diag(DiagnoseStage::Index, job), false).stage;
        assert_eq!(s(Some("running")), MissStage::Indexing);
        assert_eq!(s(Some("failed")), MissStage::IndexFailed);
        assert_eq!(s(Some("dead")), MissStage::IndexFailed);
        assert_eq!(s(Some("succeeded")), MissStage::NotIndexed);
        assert_eq!(s(None), MissStage::NotIndexed);
        // 取り込みが始まらずに待っていれば、ジョブが無くても・前の版が失敗していても準備中。
        let pending =
            |job| FileDiagnosis::from_diagnosis(&diag(DiagnoseStage::Index, job), true).stage;
        assert_eq!(pending(None), MissStage::Indexing);
        assert_eq!(pending(Some("failed")), MissStage::Indexing);
        // 索引落ち以外の段では待ちを見ない。
        assert_eq!(
            FileDiagnosis::from_diagnosis(&diag(DiagnoseStage::Rerank, None), true).stage,
            MissStage::BelowMinScore
        );
    }

    #[test]
    fn search_stages_map_and_keep_ranks() {
        let cases = [
            (DiagnoseStage::Readable, MissStage::Dropped),
            (DiagnoseStage::PostFilter, MissStage::Dropped),
            (DiagnoseStage::Dense, MissStage::NotRetrieved),
            (DiagnoseStage::Keyword, MissStage::NotRetrieved),
            (DiagnoseStage::Retrieval, MissStage::NotRetrieved),
            (DiagnoseStage::Fusion, MissStage::OutsideRerankPool),
            (DiagnoseStage::Rerank, MissStage::BelowMinScore),
            (DiagnoseStage::TopK, MissStage::OutsideTopK),
            (DiagnoseStage::RerankDemoted, MissStage::OutsideTopK),
            (DiagnoseStage::Found, MissStage::Included),
        ];
        for (from, to) in cases {
            assert_eq!(
                FileDiagnosis::from_diagnosis(&diag(from, None), false).stage,
                to,
                "{from:?}"
            );
        }
        // rerank に届かなければ dense のスコア、届けば rerank の生スコア。
        let mut d = diag(DiagnoseStage::Rerank, None);
        let f = FileDiagnosis::from_diagnosis(&d, false);
        assert_eq!(
            (f.dense_rank, f.rerank_rank, f.score),
            (Some(7), None, Some(0.4))
        );
        d.rerank = Some(RerankDiagnosis {
            rank: Some(3),
            score: Some(0.1),
            min_score: Some(0.3),
        });
        let f = FileDiagnosis::from_diagnosis(&d, false);
        assert_eq!((f.rerank_rank, f.score), (Some(3), Some(0.1)));
    }
}
