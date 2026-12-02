//! 取りこぼし診断: 「この文書はなぜ検索に出なかったか」を検索の段階ごとに判定する。
//!
//! **検索ロジックを複製しない。** 診断は通常検索と同じ [`SearchService::search_bounded`] を
//! 観測点（[`DiagnoseProbe`]）付きで回し、期待した文書（file_id）の各段階での位置を記録する。
//! 観測点は判定に関与しないので、同じ入力なら診断の「found・順位 n」は通常検索の n 番目と一致する。
//!
//! 認可: 依頼者本人の `AuthContext` だけで走らせる。冒頭で post-filter と同じ file 粒度の
//! OpenFGA 判定（[`file_decisions`]）と、org・削除済みの確認を行い、読めない／存在しない／
//! 別 org の文書はすべて同じ [`RagError::NotFound`] にする（応答で区別できない）。
//! 結果は段階・順位・スコアだけで、本文は返さない。実行は `rag.diagnose` として監査に残す。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use authz::AuthContext;
use storage::audit::{AuditAction, AuditEntry, Decision};
use uuid::Uuid;

use crate::authz_filter::{file_decisions, ReadableSet};
use crate::diagnose_types::{
    DiagnoseStage, FusionDiagnosis, IndexDiagnosis, ReadableDiagnosis, RerankDiagnosis,
    RetrievalDiagnosis, SearchDiagnosis,
};
use crate::error::RagError;
use crate::search::SearchService;
use crate::search_types::SearchMode;
use crate::vector_store::{PreFilter, ScoredChunk, VectorSearch};

/// 1 系統（dense / keyword）で最初に候補に入った位置。
#[derive(Debug, Clone, Copy)]
struct Hit {
    round: u32,
    rank: u32,
    score: f32,
}

/// 検索の観測点。期待した文書の各段階での位置を記録するだけで、判定には関与しない。
pub(crate) struct DiagnoseProbe {
    file_id: Uuid,
    /// 文書の検索対象チャンクが持つ構造タグ（file 自身＋祖先フォルダ）。
    file_tags: HashSet<String>,
    readable: Option<ReadableDiagnosis>,
    query_vector: Option<Vec<f32>>,
    dense: Option<Hit>,
    keyword: Option<Hit>,
    /// 候補に現れた、この文書のチャンク。
    file_chunks: HashSet<Uuid>,
    post_filter_allowed: Option<bool>,
    fusion: Option<FusionDiagnosis>,
    rerank: Option<RerankDiagnosis>,
    final_rank: Option<u32>,
}

/// 候補列の中で、文書の最良チャンク（列は降順なので最初の 1 件）の位置とスコア。
fn first_of(file_id: Uuid, list: &[ScoredChunk]) -> Option<(u32, f32)> {
    list.iter()
        .position(|c| c.node_id == file_id)
        .map(|i| (rank_of(i), list[i].score))
}

/// 0 始まりの添字 → 1 始まりの順位（候補数は MAX_FETCH_K 程度に有界）。
fn rank_of(index: usize) -> u32 {
    u32::try_from(index + 1).unwrap_or(u32::MAX)
}

impl DiagnoseProbe {
    fn new(file_id: Uuid, file_tags: HashSet<String>) -> Self {
        DiagnoseProbe {
            file_id,
            file_tags,
            readable: None,
            query_vector: None,
            dense: None,
            keyword: None,
            file_chunks: HashSet::new(),
            post_filter_allowed: None,
            fusion: None,
            rerank: None,
            final_rank: None,
        }
    }

    /// pre-filter の可読集合が決まった。
    pub(super) fn on_readable(&mut self, set: &ReadableSet) {
        self.readable = Some(if set.overflowed {
            ReadableDiagnosis {
                prefilter_mode: "tenant_only".into(),
                in_readable_tags: true,
            }
        } else {
            ReadableDiagnosis {
                prefilter_mode: "tags".into(),
                in_readable_tags: set.tags.iter().any(|t| self.file_tags.contains(t)),
            }
        });
    }

    /// クエリの埋め込み（圏外のときにスコアを補う検索で使い回す・再計算しない）。
    pub(super) fn on_query_vector(&mut self, vector: Option<&[f32]>) {
        self.query_vector = vector.map(<[f32]>::to_vec);
    }

    /// 取得ラウンドの dense / keyword の候補（各系統のスコア降順）。
    pub(super) fn on_retrieved(
        &mut self,
        round: u32,
        dense: &[ScoredChunk],
        keyword: &[ScoredChunk],
    ) {
        let file_id = self.file_id;
        for (slot, list) in [(&mut self.dense, dense), (&mut self.keyword, keyword)] {
            if slot.is_none() {
                *slot = first_of(file_id, list).map(|(rank, score)| Hit { round, rank, score });
            }
        }
        self.file_chunks.extend(
            dense
                .iter()
                .chain(keyword)
                .filter(|c| c.node_id == file_id)
                .map(|c| c.chunk_id),
        );
    }

    /// post-filter の判定と、認可済み候補を融合スコア順に並べた列（rerank プールへ切り詰める前）。
    pub(super) fn on_pool(
        &mut self,
        decisions: &HashMap<Uuid, bool>,
        sorted: &[ScoredChunk],
        pool_limit: usize,
    ) {
        self.post_filter_allowed = decisions.get(&self.file_id).copied();
        self.fusion = Some(FusionDiagnosis {
            rank: first_of(self.file_id, sorted).map(|(rank, _)| rank),
            pool_limit: u32::try_from(pool_limit).unwrap_or(u32::MAX),
        });
    }

    /// rerank 後の列（足切り前・スコア降順）。
    pub(super) fn on_reranked(&mut self, ranked: &[(Uuid, f32)], min_score: Option<f32>) {
        let best = ranked
            .iter()
            .position(|(id, _)| self.file_chunks.contains(id));
        self.rerank = Some(RerankDiagnosis {
            rank: best.map(rank_of),
            score: best.map(|i| ranked[i].1),
            min_score,
        });
    }

    /// 足切り後の列（この先頭 top_k 件が検索結果になる）。
    pub(super) fn on_final(&mut self, ranked: &[(Uuid, f32)]) {
        self.final_rank = ranked
            .iter()
            .position(|(id, _)| self.file_chunks.contains(id))
            .map(rank_of);
    }
}

/// 監査に残す診断の結末。
#[derive(Debug, Clone, Copy)]
enum Outcome {
    /// 判定まで届いた（落ちた段階）。
    Done(DiagnoseStage),
    /// 読めない・存在しない（deny）。
    NotFound,
    /// 認可を確かめた後、途中で失敗した（allow・failed）。
    Failed,
    /// 冒頭の認可判定そのものが失敗した（deny・failed）。
    FailedBeforeAuthz,
}

/// 索引の段階を通るか。検索対象チャンクが無ければ落ちる。埋め込みモデル版の不一致は dense
/// 単独のときだけ落とす（keyword は埋め込みを使わないので、hybrid / keyword では通常検索にも出る）。
fn index_passes(d: &SearchDiagnosis) -> bool {
    d.index.chunk_count > 0 && (d.index.model_matches || d.mode != SearchMode::Dense)
}

/// 索引のチャンクが文書の最新の内容版より古いか（新しい内容の取り込みが失敗・未完了）。
/// `indexed_version` は検索対象チャンクの最も古い版なので、新旧のチャンクが混在する途中の
/// 索引も古い版と判定する。
/// rename / move は `node.version` を進めるが内容は変わらず再チャンクもしないので、
/// `node.version` ではなく内容版（`node_version`）と比べる。内容版が分からなければ判定しない。
fn index_is_stale(d: &SearchDiagnosis) -> bool {
    matches!(
        (d.index.indexed_version, d.index.content_version),
        (Some(indexed), Some(content)) if indexed < content
    )
}

/// 記録から落ちた段階を決める。実際に結果に出ていれば何があっても [`DiagnoseStage::Found`]。
/// 出ていなければ、索引（チャンク無し）→ 権限・スコープの除外 → 古い版 → 検索の処理順に最初に
/// 外れた段階。
/// 古い版は旧版の内容で検索されているため、それより後の段階の順位は現行版の内容を表さない。
fn dropped_at(d: &SearchDiagnosis) -> DiagnoseStage {
    // 実際に結果に出ていれば、索引の記録（モデル版の不一致など）に関わらず found。
    if d.final_rank.is_some_and(|rank| rank <= d.top_k) {
        return DiagnoseStage::Found;
    }
    if !index_passes(d) {
        return DiagnoseStage::Index;
    }
    match dropped_in_search(d) {
        // 権限・スコープの除外は内容の版に関係なく起きるので、古い版より優先して返す。
        stage @ (DiagnoseStage::Readable | DiagnoseStage::PostFilter) => stage,
        _ if index_is_stale(d) => DiagnoseStage::StaleVersion,
        stage => stage,
    }
}

/// 検索の処理順に最初に外れた段階（索引を通った後）。
fn dropped_in_search(d: &SearchDiagnosis) -> DiagnoseStage {
    if d.readable.as_ref().is_some_and(|r| !r.in_readable_tags) {
        return DiagnoseStage::Readable;
    }
    let in_candidates =
        |r: &Option<RetrievalDiagnosis>| r.as_ref().is_some_and(|r| r.rank.is_some());
    if !in_candidates(&d.dense) && !in_candidates(&d.keyword) {
        return match d.mode {
            SearchMode::Dense => DiagnoseStage::Dense,
            SearchMode::Keyword => DiagnoseStage::Keyword,
            SearchMode::Hybrid => DiagnoseStage::Retrieval,
        };
    }
    if d.post_filter_allowed != Some(true) {
        return DiagnoseStage::PostFilter;
    }
    match &d.fusion {
        Some(FusionDiagnosis {
            rank: Some(rank),
            pool_limit,
        }) if rank <= pool_limit => {}
        _ => return DiagnoseStage::Fusion,
    }
    // rerank に回ったのに足切り後の列に無い = 下限未満で落ちた（足切りと同じ判定の結果を読む）。
    if d.rerank.as_ref().and_then(|r| r.rank).is_none() || d.final_rank.is_none() {
        return DiagnoseStage::Rerank;
    }
    match d.final_rank {
        Some(rank) if rank <= d.top_k => DiagnoseStage::Found,
        // 融合順位では top_k 以内だった = rerank の並べ替えで押し出された。
        _ if d
            .fusion
            .as_ref()
            .and_then(|f| f.rank)
            .is_some_and(|rank| rank <= d.top_k) =>
        {
            DiagnoseStage::RerankDemoted
        }
        _ => DiagnoseStage::TopK,
    }
}

impl SearchService {
    /// 期待した文書（`file_id`）が、この検索語の検索のどの段階で落ちたかを判定する。
    ///
    /// 依頼者本人の `ctx` だけで走らせる。読めない／存在しない／別 org／削除済みの文書は
    /// すべて同じ [`RagError::NotFound`]（区別しない）。結果に本文は含めない。
    /// 実行は `rag.diagnose`（file_id・落ちた段階・検索語の HMAC）として監査に残す。
    pub async fn diagnose(
        &self,
        ctx: &AuthContext,
        query: &str,
        file_id: Uuid,
        top_k: Option<u32>,
        mode: SearchMode,
        trace_id: Option<&str>,
    ) -> Result<SearchDiagnosis, RagError> {
        // 成否にかかわらず 1 回の診断につき 1 行の監査を残す（失敗した診断も追えるように）。
        // 冒頭の認可判定そのものが失敗したら、認可は確かめられていないので deny で残す。
        match self.can_view_live_file(ctx, file_id).await {
            Ok(true) => {}
            Ok(false) => {
                self.audit_diagnose(ctx, query, file_id, Outcome::NotFound, trace_id)
                    .await?;
                return Err(RagError::NotFound);
            }
            Err(err) => {
                self.audit_failure(ctx, query, file_id, Outcome::FailedBeforeAuthz, trace_id)
                    .await;
                return Err(err);
            }
        }
        match self
            .diagnose_inner(ctx, query, file_id, top_k, mode, trace_id)
            .await
        {
            Ok(Some(diagnosis)) => {
                self.audit_diagnose(
                    ctx,
                    query,
                    file_id,
                    Outcome::Done(diagnosis.dropped_at),
                    trace_id,
                )
                .await?;
                Ok(diagnosis)
            }
            Ok(None) => {
                self.audit_diagnose(ctx, query, file_id, Outcome::NotFound, trace_id)
                    .await?;
                Err(RagError::NotFound)
            }
            Err(err) => {
                self.audit_failure(ctx, query, file_id, Outcome::Failed, trace_id)
                    .await;
                Err(err)
            }
        }
    }

    /// 失敗した診断の監査。元のエラーを返すため、監査の失敗はログに残すだけにする。
    async fn audit_failure(
        &self,
        ctx: &AuthContext,
        query: &str,
        file_id: Uuid,
        outcome: Outcome,
        trace_id: Option<&str>,
    ) {
        if let Err(audit_err) = self
            .audit_diagnose(ctx, query, file_id, outcome, trace_id)
            .await
        {
            tracing::warn!(error = %audit_err, "rag.diagnose の失敗の監査を残せなかった");
        }
    }

    /// 診断の本体（冒頭の認可判定は呼び出し側で済ませる）。`Ok(None)` は途中で読めなくなった
    /// （呼び出し側で NotFound にする）。
    async fn diagnose_inner(
        &self,
        ctx: &AuthContext,
        query: &str,
        file_id: Uuid,
        top_k: Option<u32>,
        mode: SearchMode,
        trace_id: Option<&str>,
    ) -> Result<Option<SearchDiagnosis>, RagError> {
        let top_k = self.effective_top_k(top_k);
        let (index, file_tags) = self.diagnose_index_state(ctx, file_id).await?;
        let mut diagnosis = SearchDiagnosis {
            file_id,
            mode,
            top_k: u32::try_from(top_k).unwrap_or(u32::MAX),
            dropped_at: DiagnoseStage::Index,
            index,
            readable: None,
            dense: None,
            keyword: None,
            post_filter_allowed: None,
            fusion: None,
            rerank: None,
            final_rank: None,
        };
        // チャンクがあれば必ず検索を回す（モデル版の不一致で索引落ちと見ても、実際に結果に出て
        // いれば found を返すため。shadow index の切替中など、記録と索引がずれることがある）。
        // 記録の上で索引落ち（モデル版の不一致）と分かっているなら、検索の失敗（基盤の障害など）で
        // 診断全体を失敗させず、索引落ちの診断を返す（検索は found の確認のためだけに回している）。
        let probe = if diagnosis.index.chunk_count > 0 {
            let mut probe = DiagnoseProbe::new(file_id, file_tags);
            match self
                .search_bounded(
                    ctx,
                    query,
                    u32::try_from(top_k).ok(),
                    mode,
                    None,
                    &[],
                    trace_id.into(),
                    Some(&mut probe),
                )
                .await
            {
                Ok(_) => Some(probe),
                Err(err) if !index_passes(&diagnosis) => {
                    tracing::warn!(error = %err, "診断の検索に失敗したため、索引の記録で判定する");
                    None
                }
                Err(err) => return Err(err),
            }
        } else {
            None
        };
        // 冒頭の判定の後で剥奪・削除されたら、索引の情報も順位・スコアも返さない（索引で落ちた
        // 場合も含めて必ず確かめ直す）。post-filter で拒否された（検索中に剥奪された）場合も、
        // 読めない文書と同じ扱い。圏外のスコアの補完は、この確認を通ってから行う。
        if probe
            .as_ref()
            .is_some_and(|p| p.post_filter_allowed == Some(false))
            || !self.can_view_live_file(ctx, file_id).await?
        {
            return Ok(None);
        }
        if let Some(probe) = probe {
            self.fill_from_probe(ctx, query, mode, probe, &mut diagnosis)
                .await?;
        }
        diagnosis.dropped_at = dropped_at(&diagnosis);
        Ok(Some(diagnosis))
    }

    /// 本人が今その文書を読めるか: 存在・org・削除済みと、post-filter と同じ OpenFGA の判定を
    /// **両方とも**引いてからまとめて判定する（どちらで落ちても同じ仕事量・同じ結果）。
    pub(super) async fn can_view_live_file(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
    ) -> Result<bool, RagError> {
        let (exists, decisions) = futures::try_join!(
            self.live_file_exists(ctx, file_id),
            file_decisions(ctx, self.authz.as_ref(), vec![file_id]),
        )?;
        Ok(exists && decisions.get(&file_id).copied().unwrap_or(false))
    }

    /// 観測点の記録を結果へ移す。dense / keyword の候補に入らなかったら、同じ検索を文書だけに
    /// 絞って（`scope_tags=[file:<id>]`）回し、最良チャンクのスコアだけを補う。
    async fn fill_from_probe(
        &self,
        ctx: &AuthContext,
        query: &str,
        mode: SearchMode,
        probe: DiagnoseProbe,
        out: &mut SearchDiagnosis,
    ) -> Result<(), RagError> {
        let readable_ok = probe.readable.as_ref().is_some_and(|r| r.in_readable_tags);
        let file_tag = vec![ctx
            .ns()
            .file(&probe.file_id.to_string())
            .as_str()
            .to_string()];
        let to_diag = |hit: Option<Hit>| RetrievalDiagnosis {
            round: hit.map(|h| h.round),
            rank: hit.map(|h| h.rank),
            score: hit.map(|h| h.score),
        };
        if mode != SearchMode::Keyword {
            let mut dense = to_diag(probe.dense);
            if dense.rank.is_none() && readable_ok {
                if let Some(vector) = probe.query_vector.as_deref() {
                    dense.score = self
                        .vector
                        .search(
                            ctx,
                            &VectorSearch {
                                vector,
                                limit: 1,
                                prefilter: &PreFilter::TenantOnly,
                                scope_tags: &file_tag,
                                exclude: &[],
                            },
                        )
                        .await?
                        .first()
                        .map(|c| c.score);
                }
            }
            out.dense = Some(dense);
        }
        if mode != SearchMode::Dense {
            let mut keyword = to_diag(probe.keyword);
            if keyword.rank.is_none() && readable_ok {
                let fulltext = Arc::clone(&self.fulltext);
                let ctx = ctx.clone();
                let query = query.to_string();
                keyword.score = tokio::task::spawn_blocking(move || {
                    fulltext.search(&ctx, &query, 1, &PreFilter::TenantOnly, &file_tag, &[])
                })
                .await
                .map_err(|e| RagError::Fulltext(format!("spawn_blocking: {e}")))??
                .first()
                .map(|c| c.score);
            }
            out.keyword = Some(keyword);
        }
        out.readable = probe.readable;
        out.post_filter_allowed = probe.post_filter_allowed;
        out.fusion = probe.fusion;
        out.rerank = probe.rerank;
        out.final_rank = probe.final_rank;
        Ok(())
    }

    /// 本人の org にある、削除されていないファイルか（hydrate と同じ境界）。
    async fn live_file_exists(&self, ctx: &AuthContext, file_id: Uuid) -> Result<bool, RagError> {
        Ok(sqlx::query_scalar(
            "select exists(select 1 from node \
             where id = $1 and tenant_id = $2 and org = $3 and kind = 'file' \
               and deleted_at is null)",
        )
        .bind(file_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_one(&self.pool)
        .await?)
    }

    /// 索引の状態と、検索対象チャンクの構造タグ（pre-filter の判定に使う）。
    async fn diagnose_index_state(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
    ) -> Result<(IndexDiagnosis, HashSet<String>), RagError> {
        let job: Option<(String, i64, bool)> = sqlx::query_as(
            "select status, version, last_error is not null from rag_ingest_job \
             where tenant_id = $1 and org = $2 and node_id = $3 \
             order by version desc, updated_at desc, id desc limit 1",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(file_id)
        .fetch_optional(&self.pool)
        .await?;
        let (chunk_count, versions, indexed_version): (i64, Vec<String>, Option<i64>) =
            sqlx::query_as(
                "select count(*), \
                    coalesce(array_agg(distinct embedding_model_version) \
                             filter (where embedding_model_version is not null), '{}'), \
                    min(version) \
             from rag_chunk \
             where tenant_id = $1 and org = $2 and node_id = $3 and kind in ('leaf', 'table')",
            )
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(file_id)
            .fetch_one(&self.pool)
            .await?;
        // 最新の内容版。node_version は内容が変わった版だけを持つ（rename / move の版は欠番）。
        // 提案中の版（is_proposal）と、現行版より先の番号は内容としてまだ採用されていない。
        let content_version: Option<i64> = sqlx::query_scalar(
            "select max(v.version) from node_version v \
             join node n on n.id = v.node_id and n.tenant_id = v.tenant_id and n.org = v.org \
             where v.node_id = $1 and v.tenant_id = $2 and v.org = $3 \
               and not v.is_proposal and v.version <= n.version",
        )
        .bind(file_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_one(&self.pool)
        .await?;
        let tags: Vec<String> = sqlx::query_scalar(
            "select distinct t from rag_chunk c, unnest(c.authz_tags) t \
             where c.tenant_id = $1 and c.org = $2 and c.node_id = $3 \
               and c.kind in ('leaf', 'table')",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(file_id)
        .fetch_all(&self.pool)
        .await?;
        let model_matches = !versions.is_empty()
            && versions
                .iter()
                .all(|v| *v == self.config.embedding_model_version);
        let (job_status, job_version, job_has_error) = match job {
            Some((status, version, has_error)) => (Some(status), Some(version), has_error),
            None => (None, None, false),
        };
        Ok((
            IndexDiagnosis {
                job_status,
                job_version,
                job_has_error,
                chunk_count,
                embedding_model_versions: versions,
                model_matches,
                indexed_version,
                content_version,
            },
            tags.into_iter().collect(),
        ))
    }

    /// `rag.diagnose` の監査。検索語は `rag.search` と同じ鍵付き HMAC（本文・検索語は残さない）。
    /// 文書が見つからなかった（読めない・存在しない）ときは deny で段階なし。途中で失敗した
    /// 診断は allow・段階なし・`failed: true`（認可は通ったが判定まで届かなかった）。
    async fn audit_diagnose(
        &self,
        ctx: &AuthContext,
        query: &str,
        file_id: Uuid,
        outcome: Outcome,
        trace_id: Option<&str>,
    ) -> Result<(), RagError> {
        let stage = match outcome {
            Outcome::Done(stage) => Some(stage),
            Outcome::NotFound | Outcome::Failed | Outcome::FailedBeforeAuthz => None,
        };
        let query_hmac = self.query_hash_key.digest(ctx.tenant_id(), query);
        let file = file_id.to_string();
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::RagDiagnose,
                    object_type: "file",
                    object_id: &file,
                    decision: if matches!(outcome, Outcome::NotFound | Outcome::FailedBeforeAuthz) {
                        Decision::Deny
                    } else {
                        Decision::Allow
                    },
                    trace_id,
                    metadata: serde_json::json!({
                        "query_hmac": query_hmac,
                        "file_id": file_id,
                        "dropped_at": stage.map(DiagnoseStage::as_str),
                        "failed": matches!(outcome, Outcome::Failed | Outcome::FailedBeforeAuthz),
                    }),
                },
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> SearchDiagnosis {
        SearchDiagnosis {
            file_id: Uuid::nil(),
            mode: SearchMode::Hybrid,
            top_k: 3,
            dropped_at: DiagnoseStage::Index,
            index: IndexDiagnosis {
                job_status: Some("succeeded".into()),
                job_version: Some(1),
                job_has_error: false,
                chunk_count: 2,
                embedding_model_versions: vec!["m".into()],
                model_matches: true,
                indexed_version: Some(1),
                content_version: Some(1),
            },
            readable: Some(ReadableDiagnosis {
                prefilter_mode: "tags".into(),
                in_readable_tags: true,
            }),
            dense: Some(RetrievalDiagnosis {
                round: Some(1),
                rank: Some(2),
                score: Some(0.5),
            }),
            keyword: Some(RetrievalDiagnosis {
                round: None,
                rank: None,
                score: None,
            }),
            post_filter_allowed: Some(true),
            fusion: Some(FusionDiagnosis {
                rank: Some(2),
                pool_limit: 4,
            }),
            rerank: Some(RerankDiagnosis {
                rank: Some(2),
                score: Some(1.0),
                min_score: None,
            }),
            final_rank: Some(2),
        }
    }

    #[test]
    fn stages_follow_search_order() {
        assert_eq!(dropped_at(&base()), DiagnoseStage::Found);

        // 以降は結果に出なかった場合（実際に出ていれば常に found なので、段階を見るには外す）。
        let missed = || {
            let mut d = base();
            d.final_rank = None;
            d
        };

        // チャンクが無ければ検索は回さない（段階の記録も無い）。
        let mut d = missed();
        d.index.chunk_count = 0;
        d.final_rank = None;
        assert_eq!(dropped_at(&d), DiagnoseStage::Index);

        // モデル版の不一致は dense 単独だけ索引落ち（keyword は埋め込みを使わない）。
        let mut d = missed();
        d.index.model_matches = false;
        d.final_rank = Some(4);
        assert_eq!(dropped_at(&d), DiagnoseStage::RerankDemoted);
        d.mode = SearchMode::Dense;
        assert_eq!(dropped_at(&d), DiagnoseStage::Index);
        // 索引の記録が不一致でも、実際に結果に出ていれば found（索引より優先）。
        d.final_rank = Some(1);
        assert_eq!(dropped_at(&d), DiagnoseStage::Found);

        let mut d = missed();
        d.readable = Some(ReadableDiagnosis {
            prefilter_mode: "tags".into(),
            in_readable_tags: false,
        });
        assert_eq!(dropped_at(&d), DiagnoseStage::Readable);

        for (mode, stage) in [
            (SearchMode::Hybrid, DiagnoseStage::Retrieval),
            (SearchMode::Dense, DiagnoseStage::Dense),
            (SearchMode::Keyword, DiagnoseStage::Keyword),
        ] {
            let mut d = missed();
            d.mode = mode;
            if let Some(r) = d.dense.as_mut() {
                r.rank = None;
            }
            assert_eq!(dropped_at(&d), stage);
        }

        let mut d = missed();
        d.post_filter_allowed = Some(false);
        assert_eq!(dropped_at(&d), DiagnoseStage::PostFilter);

        let mut d = missed();
        d.fusion = Some(FusionDiagnosis {
            rank: Some(5),
            pool_limit: 4,
        });
        assert_eq!(dropped_at(&d), DiagnoseStage::Fusion);

        let mut d = missed();
        d.final_rank = None;
        assert_eq!(dropped_at(&d), DiagnoseStage::Rerank);

        // 融合順位の時点で top_k の外 → top_k で切られた。
        let mut d = missed();
        d.fusion = Some(FusionDiagnosis {
            rank: Some(4),
            pool_limit: 4,
        });
        d.final_rank = Some(4);
        assert_eq!(dropped_at(&d), DiagnoseStage::TopK);

        // 融合順位では top_k 以内だったのに rerank で押し出された。
        let mut d = missed();
        d.final_rank = Some(4);
        assert_eq!(dropped_at(&d), DiagnoseStage::RerankDemoted);
    }

    #[test]
    fn stale_version_unless_found() {
        // 旧版のままでも、実際に結果に出ていれば Found。
        let mut d = base();
        d.index.content_version = Some(2);
        assert_eq!(dropped_at(&d), DiagnoseStage::Found);

        // 結果に出ていなければ、後段の段階より古い版を原因にする。
        d.final_rank = Some(4);
        assert_eq!(dropped_at(&d), DiagnoseStage::StaleVersion);
        // 内容版が分からなければ古い版と判定しない（本来の段階を返す）。
        let mut unknown = d.clone();
        unknown.index.content_version = None;
        assert_eq!(dropped_at(&unknown), DiagnoseStage::RerankDemoted);
        // 権限・スコープの除外は古い版より優先する（内容の版に関係なく起きるため）。
        let mut excluded = d.clone();
        excluded.readable = Some(ReadableDiagnosis {
            prefilter_mode: "tags".into(),
            in_readable_tags: false,
        });
        assert_eq!(dropped_at(&excluded), DiagnoseStage::Readable);
        let mut denied = d.clone();
        denied.post_filter_allowed = Some(false);
        assert_eq!(dropped_at(&denied), DiagnoseStage::PostFilter);

        // チャンクが無ければ索引落ち（古い版より前）。
        d.index.chunk_count = 0;
        d.index.indexed_version = None;
        assert_eq!(dropped_at(&d), DiagnoseStage::Index);
    }
}
