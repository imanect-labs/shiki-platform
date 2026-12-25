//! `SearchService` — permission-aware ハイブリッド検索（Task 2.6/2.7/2.10）。
//!
//! 段取り（docs/design.md §4.3）:
//! 1. 可読集合の算出（pre-filter・上限超過で tenant-only 縮退）
//! 2. クエリ埋め込み → dense（Qdrant）/ keyword（Tantivy）並列取得（over-fetch）
//! 3. RRF 融合・重複排除
//! 4. **post-filter（OpenFGA file 粒度・HigherConsistency）を reranker の前に**（PIT-2）
//! 5. ハイドレーション（node JOIN・org 境界と `deleted_at is null` を強制）— **ループ内**。
//!    ここで落ちた候補は最終結果に出せないので、採択せずバックフィルの対象にする（#377）
//! 6. 不足時バックフィル（fetch_k 倍増・最大 3 ラウンド・候補が尽きるまで top_k を保証）
//! 7. rerank（認可済み・生存候補の上位 rerank_pool 件のみ）＋親チャンク展開
//! 8. 引用監査（chunk_id 群＋file 粒度の認可判定を audit_log へ・trace_id 付き）

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use storage::audit::AuditAction;

use authz::{AuthContext, AuthzClient};
use sqlx::PgPool;
use storage::audit::{AuditEntry, AuditRecorder, Decision};
use tracing::{field::Empty, Instrument};
use uuid::Uuid;

use crate::authz_filter::{post_filter_by_file, readable_set, PostFilterOutcome};
use crate::config::RagConfig;
use crate::embedding::{EmbedInput, EmbeddingProvider};
use crate::error::RagError;
use crate::fulltext::FulltextIndex;
use crate::fusion::{rrf_fuse, RRF_K};
use crate::rerank::Reranker;
use crate::search_types::{SearchDebug, SearchMode, SearchResult, SearchScope, StageTimings};
use crate::telemetry;
use crate::vector_store::{PreFilter, ScoredChunk, VectorSearch, VectorStore};

mod blocks;
mod chunks;
mod diagnose;
mod expected;
mod hydrate;
pub(crate) mod index_state;
mod narrow;
mod read;
pub(crate) mod reingest;
mod reread;

pub use blocks::MAX_BLOCKS_PER_PAGE;
pub use expected::{DiagnoseOutcome, FileDiagnosis, MissStage, MAX_DIAGNOSE_FILES};
pub use index_state::IndexState;
pub use read::{
    Cursor, DocRead, DocReadPage, ReadFrom, ReadSource, DEFAULT_READ_CHARS, MAX_READ_CHARS,
    MAX_TEXT_CHARS,
};
pub use reingest::{
    BackfillState, BackfillStatus, NotIndexable, ReindexOutcome, SearchIngestStatus,
    WAITING_COUNT_CAP,
};
pub use reread::Reread;

/// 知識スコープ → 構造タグ（`folder:<t>|<id>` は配下全体をカバー）。
/// 空スコープは「絞らない」として扱う（skill 側の保存時検証が空を拒否する前提の防御）。
/// 交差が空になった絞り込みは、呼び出し側が検索せずに 0 件を返す（`narrow_scope` の契約）。
fn scope_tags(ctx: &AuthContext, scope: Option<&SearchScope>) -> Vec<String> {
    scope.map_or_else(Vec::new, |s| {
        let ns = ctx.ns();
        s.folders
            .iter()
            .map(|id| ns.folder(&id.to_string()).as_str().to_string())
            .chain(
                s.files
                    .iter()
                    .map(|id| ns.file(&id.to_string()).as_str().to_string()),
            )
            .collect()
    })
}

/// 融合スコアの降順（同点は chunk_id 順で決定的に）。
fn sort_by_fused_score(chunks: &mut [ScoredChunk]) {
    chunks.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.chunk_id.cmp(&b.chunk_id))
    });
}

/// 診断の観測点があれば記録する（通常の検索では何もしない）。
fn observe(
    probe: &mut Option<&mut diagnose::DiagnoseProbe>,
    f: impl FnOnce(&mut diagnose::DiagnoseProbe),
) {
    if let Some(p) = probe.as_deref_mut() {
        f(p);
    }
}

/// 検索 1 回の分類を観測へ出す（span 属性・カウンタ・zero/low のログ・[`crate::search_observe`]）。
fn observe_outcome(
    span: &tracing::Span,
    ctx: &AuthContext,
    trail: &crate::AuditTrail<'_>,
    output: &SearchOutput,
    top_k: usize,
) {
    record_answer_id(span, trail);
    crate::search_observe::finish(
        span,
        ctx.tenant_id(),
        trail.source,
        &output.debug,
        (output.results.len(), top_k),
        output.outcome(top_k),
        trail.trace_id,
    );
}

/// 回答のための検索なら、`rag.search` span にその回答の ID を刻む（回答 span と対応づける）。
fn record_answer_id(span: &tracing::Span, trail: &crate::AuditTrail<'_>) {
    if let Some(id) = trail.message_id {
        span.record("rag.search.message_id", id.to_string().as_str());
    }
}

/// バックフィルの上限（PIT-2: 候補が尽きるまで最終件数が top_k を下回らない）。
const MAX_BACKFILL_ROUNDS: u32 = 3;
/// 1 回の取得数（fetch_k）の上限。
const MAX_FETCH_K: usize = 256;

pub struct SearchService {
    pool: PgPool,
    config: RagConfig,
    embedder: Arc<dyn EmbeddingProvider>,
    reranker: Arc<dyn Reranker>,
    vector: Arc<dyn VectorStore>,
    fulltext: Arc<dyn FulltextIndex>,
    authz: Arc<dyn AuthzClient>,
    audit: AuditRecorder,
    /// 監査に残す検索語ハッシュの鍵（#833）。
    query_hash_key: crate::QueryHashKey,
    /// 検索 1 回ごとの記録（段階ごとの件数・ゼロ件の理由・文言は残さない）。
    search_log: crate::search_log::SearchLog,
}

/// 検索の内部出力（API 層が debug の出し分けを行う）。
pub struct SearchOutput {
    pub results: Vec<SearchResult>,
    pub debug: SearchDebug,
}

impl SearchOutput {
    /// ゼロ件・少数件の分類（観測用・[`crate::search_outcome::classify`]）。`top_k` は要求件数。
    #[must_use]
    pub fn outcome(&self, top_k: usize) -> crate::search_outcome::SearchOutcome {
        crate::search_outcome::classify(
            &self.debug,
            self.results.len(),
            top_k,
            self.results.first().map(|r| r.relevance),
        )
    }
}

impl SearchService {
    /// 検索が使う埋め込み（ツール・skill の検索の融合にも同じものを使う・#517）。
    #[must_use]
    pub fn embedder(&self) -> Arc<dyn EmbeddingProvider> {
        Arc::clone(&self.embedder)
    }

    /// 件数を指定しない検索で返す件数（設定 `default_top_k`）。
    #[must_use]
    pub fn default_top_k(&self) -> usize {
        self.config.default_top_k
    }

    /// reranker の生スコア → 関連度の段階（設定の閾値・#424）。
    #[must_use]
    pub fn relevance(&self, rerank_score: f32) -> crate::search_types::Relevance {
        crate::search_types::Relevance::from_score(
            rerank_score,
            self.config.relevance_high,
            self.config.relevance_low,
        )
    }

    /// 1 回の検索で返せる件数の上限（ツールの入力スキーマに出す・#423）。
    #[must_use]
    pub fn max_top_k(&self) -> usize {
        self.config.max_top_k
    }

    #[allow(clippy::too_many_arguments)] // 依存束の注入点（AppState からの一回きり）。
    pub fn new(
        pool: PgPool,
        config: RagConfig,
        embedder: Arc<dyn EmbeddingProvider>,
        reranker: Arc<dyn Reranker>,
        vector: Arc<dyn VectorStore>,
        fulltext: Arc<dyn FulltextIndex>,
        authz: Arc<dyn AuthzClient>,
        audit: AuditRecorder,
    ) -> Self {
        let (high, low) = (config.relevance_high, config.relevance_low);
        if !high.is_finite() || !low.is_finite() || low > high {
            tracing::warn!(
                high,
                low,
                "関連度の閾値が有限の relevance_low <= relevance_high になっていない"
            );
        }
        let query_hash_key = config.query_hash_key.clone().unwrap_or_else(|| {
            tracing::warn!(
                "rag.query_hash_key 未設定: 起動時乱数鍵を使用（再起動・別レプリカとは同じ検索語でも監査のハッシュが揃わない）"
            );
            crate::QueryHashKey::random()
        });
        SearchService {
            search_log: crate::search_log::SearchLog::new(pool.clone()),
            pool,
            config,
            embedder,
            reranker,
            vector,
            fulltext,
            authz,
            audit,
            query_hash_key,
        }
    }

    /// 検索の記録の書き込み先を差し替える（既定は検索と同じ DB）。
    #[must_use]
    pub fn with_search_log(mut self, log: crate::search_log::SearchLog) -> Self {
        self.search_log = log;
        self
    }

    /// 回答の確定で、その回答のための検索の記録に印（検索し直し・引用されなかった）を付ける。
    ///
    /// 検索の記録と同じ書き込み係へ積むので、回答を待たせず、先に積んだ記録の後に処理される。
    pub fn mark_answer(&self, ctx: &AuthContext, marks: crate::AnswerMarks) -> bool {
        self.search_log.spawn_mark(ctx, marks)
    }

    /// 検索結果の分類（[`SearchOutput::outcome`]）。`top_k` は検索に渡したのと同じ値（未指定なら
    /// 設定の既定）で、観測（`rag.search.results`）と同じ丸めで分類する。
    #[must_use]
    pub fn outcome_of(
        &self,
        output: &SearchOutput,
        top_k: Option<u32>,
    ) -> crate::search_outcome::SearchOutcome {
        output.outcome(self.effective_top_k(top_k))
    }

    /// 要求された件数を設定の範囲に丸める。
    pub(super) fn effective_top_k(&self, top_k: Option<u32>) -> usize {
        (top_k.unwrap_or(self.config.default_top_k as u32) as usize).clamp(1, self.config.max_top_k)
    }

    /// 検索 1 回の記録を、応答を待たせずに書く（失敗しても検索は成功・warn だけ）。
    #[allow(clippy::too_many_arguments)] // 記録に載せる文脈の束（呼び出しは本モジュール内）。
    pub(super) fn record_search(
        &self,
        ctx: &AuthContext,
        trail: &crate::AuditTrail<'_>,
        mode: SearchMode,
        scoped: bool,
        top_k: usize,
        debug: &SearchDebug,
        results: &[SearchResult],
        narrow_empty: bool,
    ) {
        let entry = crate::search_log::SearchLogEntry::new(
            trail,
            mode,
            scoped,
            top_k,
            debug,
            results,
            narrow_empty,
        );
        self.search_log.spawn_write(ctx, entry);
    }

    /// 検索の出力を記録してから返す（[`Self::record_search`]）。
    #[allow(clippy::too_many_arguments)] // 記録に載せる文脈の束（呼び出しは本モジュール内）。
    fn recorded(
        &self,
        ctx: &AuthContext,
        trail: &crate::AuditTrail<'_>,
        (mode, top_k): (SearchMode, usize),
        scope: Option<&SearchScope>,
        bounds: &[&SearchScope],
        results: Vec<SearchResult>,
        debug: SearchDebug,
    ) -> SearchOutput {
        let scoped = scope.is_some_and(|s| !s.is_empty()) || !bounds.is_empty();
        self.record_search(ctx, trail, mode, scoped, top_k, &debug, &results, false);
        SearchOutput { results, debug }
    }

    /// permission-aware 検索。`scope` は知識スコープ（skill・Task 6.8）、またはそれとモデルの
    /// 絞り込みの交差（[`Self::narrow_scope`]・#423）による**絞り込み**で、`None` は従来どおり
    /// 全可読範囲。スコープを広く設定しても最終可読性は post-filter
    /// （OpenFGA file check）が常に再検証する（広げる方向には一切働かない）。
    pub async fn search(
        &self,
        ctx: &AuthContext,
        query: &str,
        top_k: Option<u32>,
        mode: SearchMode,
        scope: Option<&SearchScope>,
        trail: impl Into<crate::AuditTrail<'_>>,
    ) -> Result<SearchOutput, RagError> {
        let trail = trail.into().started_now();
        self.search_bounded(ctx, query, top_k, mode, scope, &[], trail, None)
            .await
    }

    /// [`Self::search`] の本体。`bounds` は**検索時点の木で**候補を再検証するスコープ群で、
    /// 候補のファイルは全部の内側になければならない（モデルの絞り込みを交差させた検索で、元の
    /// 知識スコープと絞り込みを渡す・[`Self::search_narrowed`]）。`scope` は索引のタグで絞るため、
    /// 交差を取った後のフォルダ移動や、移動後の非同期な再タグ付けが済む前の古いタグで範囲を外れ得る。
    ///
    /// `probe` は取りこぼし診断（[`Self::diagnose`]）の観測点で、期待した文書の各段階での位置を
    /// 記録するだけ（判定には一切関与しない）。`None`（通常の検索）なら従来と全く同じ動きをする。
    /// `Some` のときは引用ではないので `rag.search` の引用監査も検索の記録（`rag_search_log`）も
    /// 残さない（診断側が `rag.diagnose` を残す）。
    ///
    /// 検索全体を `rag.search` span で包み、pre-filter／post-filter 前後の件数とヒット件数を
    /// 刻む（[`crate::telemetry`]・本文は載せない）。通常の検索（probe なし）は終わったら結果を
    /// 1 回だけ分類して観測へ出す（[`crate::search_observe`]）。診断は検索ではないので出さない。
    #[allow(clippy::too_many_arguments)] // search の引数＋上限・観測点（呼び出しは本モジュール内）。
    pub(super) async fn search_bounded(
        &self,
        ctx: &AuthContext,
        query: &str,
        top_k: Option<u32>,
        mode: SearchMode,
        scope: Option<&SearchScope>,
        bounds: &[&SearchScope],
        trail: crate::AuditTrail<'_>,
        probe: Option<&mut diagnose::DiagnoseProbe>,
    ) -> Result<SearchOutput, RagError> {
        let top_k = self.effective_top_k(top_k);
        let observed = probe.is_none();
        let span = crate::telemetry::search_span(top_k, mode, scope.is_some());
        let res = self
            .search_traced(ctx, query, top_k, mode, scope, bounds, trail, probe)
            .instrument(span.clone())
            .await;
        match &res {
            Ok(out) => {
                crate::telemetry::record_search(&span, &out.debug, out.results.len());
                if observed {
                    observe_outcome(&span, ctx, &trail, out, top_k);
                }
            }
            Err(e) => {
                crate::telemetry::record_error(&span, e);
                if observed {
                    record_answer_id(&span, &trail);
                    crate::search_observe::fail(&span, ctx.tenant_id(), trail.source, e);
                }
            }
        }
        res
    }

    /// [`Self::search_bounded`] の本体（`top_k` は丸め済み）。
    #[allow(clippy::too_many_arguments)]
    async fn search_traced(
        &self,
        ctx: &AuthContext,
        query: &str,
        top_k: usize,
        mode: SearchMode,
        scope: Option<&SearchScope>,
        bounds: &[&SearchScope],
        trail: crate::AuditTrail<'_>,
        mut probe: Option<&mut diagnose::DiagnoseProbe>,
    ) -> Result<SearchOutput, RagError> {
        let mut debug = SearchDebug::default();
        let mut timings = StageTimings::default();

        let scope_tags = scope_tags(ctx, scope);

        // 1. 可読集合（pre-filter）。クエリごとに算出＝grant 即時反映（PIT-3）。
        let t = Instant::now();
        let max_tags = self.config.readable_tags_max;
        let readable =
            telemetry::pre_filter(readable_set(ctx, self.authz.as_ref(), max_tags)).await?;
        timings.readable_set_ms = t.elapsed().as_millis() as u64;
        debug.readable_tags = readable.tags.len() as u32;
        observe(&mut probe, |p| p.on_readable(&readable));
        let (prefilter, over_fetch) = if readable.overflowed {
            debug.prefilter_mode = "tenant_only".into();
            (PreFilter::TenantOnly, self.config.over_fetch_tenant_only)
        } else {
            debug.prefilter_mode = "tags".into();
            (PreFilter::Tags(readable.tags), self.config.over_fetch_tags)
        };

        // 2. クエリ埋め込み（keyword 単独モードでは不要）。
        let t = Instant::now();
        let query_vector = self.embed_query(ctx, query, mode).await?;
        // 埋め込みが得られないと dense は黙って飛ばされる（keyword だけの縮退）。分類用に残す。
        debug.embedding_degraded = mode != SearchMode::Keyword && query_vector.is_none();
        timings.embed_ms = t.elapsed().as_millis() as u64;
        observe(&mut probe, |p| p.on_query_vector(query_vector.as_deref()));

        // 3〜5. 取得 → RRF → post-filter → **hydrate** → バックフィル。
        //
        // hydrate をループ**内**に置くのが #377 の要点。hydrate は org 境界（`n.org = ctx.org`・
        // PIT-45）と `deleted_at is null` を課すので、ここで行が引けない候補は最終結果に出ない。
        // ループ後に 1 回だけ hydrate していた頃は、それらが pool を埋めたまま黙って落ちるため、
        // マルチ org テナントで別 org の file に直接 viewer を持つユーザーだと、別 org の高スコア
        // チャンクが枠を食って要求 `top_k` より少ない（最悪 0 件）結果になり得た（漏洩はしない）。
        // 「行が引けたか」を採択条件にすると、既存の `exclude`／`fetch_k` 倍化機構がそのまま
        // 埋め直しに働く（索引側の変更＝再インデックスを要さない）。
        let pool_target = top_k.max(self.config.rerank_pool);
        let mut fetch_k = (pool_target * over_fetch.max(1)).min(MAX_FETCH_K);
        let mut allowed: Vec<ScoredChunk> = Vec::new();
        let mut seen: HashSet<Uuid> = HashSet::new();
        let mut file_decisions: HashMap<Uuid, bool> = HashMap::new();
        let t_retrieve = Instant::now();
        let mut post_filter_ms = 0u64;
        let mut liveness_ms = 0u64;
        loop {
            debug.backfill_rounds += 1;
            let exclude: Vec<Uuid> = seen.iter().copied().collect();
            let (dense, keyword) = self
                .retrieve(
                    ctx,
                    query,
                    query_vector.as_deref(),
                    mode,
                    fetch_k,
                    &prefilter,
                    &scope_tags,
                    &exclude,
                )
                .await?;
            debug.dense_hits += dense.len() as u32;
            debug.keyword_hits += keyword.len() as u32;
            observe(&mut probe, |p| {
                p.on_retrieved(debug.backfill_rounds, &dense, &keyword);
            });
            // 両系統とも fetch_k 未満 = 候補が尽きた（これ以上のバックフィルは無意味）。
            let exhausted = dense.len() < fetch_k && keyword.len() < fetch_k;

            let fused: Vec<ScoredChunk> = rrf_fuse(&[&dense, &keyword], RRF_K)
                .into_iter()
                .filter(|c| seen.insert(c.chunk_id))
                .collect();
            debug.fused += fused.len() as u32;

            let t_pf = Instant::now();
            let PostFilterOutcome {
                allowed: round_allowed,
                denied_chunks,
                denied_files,
                file_decisions: decisions,
            } = crate::telemetry::post_filter(
                debug.backfill_rounds,
                fused.len(),
                post_filter_by_file(ctx, self.authz.as_ref(), fused),
            )
            .await?;
            post_filter_ms += t_pf.elapsed().as_millis() as u64;
            debug.authz_denied_chunks += denied_chunks as u32;
            debug.authz_denied_files += denied_files as u32;
            file_decisions.extend(decisions);

            // このラウンドの許可候補のうち、**最終結果に出せるものだけ**を採択する（#377）。
            // 判定は id だけを引く軽量クエリで行う（本文は truncate 後にまとめて読む・Codex P2:
            // ここで content を引くと fetch_k 件ぶんの本文転送が毎ラウンド走り、従来の
            // 「最終プール 32 件だけ hydrate」より DB 負荷が大幅に増える）。
            // 落ちた分（他 org / 削除済み）は `seen` に入っているので再取得されず、次ラウンドが
            // fetch_k を倍にして同 org の生存チャンクで枠を埋め直す。
            let t_h = Instant::now();
            let live = self.live_chunk_ids(ctx, &round_allowed).await?;
            liveness_ms += t_h.elapsed().as_millis() as u64;
            debug.hydrate_dropped += (round_allowed.len().saturating_sub(live.len())) as u32;
            let mut round_live: Vec<ScoredChunk> = round_allowed
                .into_iter()
                .filter(|c| live.contains(&c.chunk_id))
                .collect();
            // 上限スコープの再検証も採択条件に含める（落ちた分は `seen` に入っているので、
            // 次ラウンドのバックフィルが上限内の候補で埋め直す・Codex）。
            let before_bounds = round_live.len();
            for bound in bounds {
                let inside = self.files_within(ctx, bound, &round_live).await?;
                round_live.retain(|c| inside.contains(&c.node_id));
            }
            debug.scope_dropped += (before_bounds - round_live.len()) as u32;
            allowed.extend(round_live);

            if allowed.len() >= pool_target
                || exhausted
                || debug.backfill_rounds >= MAX_BACKFILL_ROUNDS
            {
                break;
            }
            fetch_k = (fetch_k * 2).min(MAX_FETCH_K);
        }
        timings.retrieve_ms =
            t_retrieve.elapsed().as_millis() as u64 - post_filter_ms - liveness_ms;
        timings.post_filter_ms = post_filter_ms;

        // 融合スコア順で rerank プールへ。
        sort_by_fused_score(&mut allowed);
        let pool_limit = self.config.rerank_pool.max(top_k);
        observe(&mut probe, |p| {
            p.on_pool(&file_decisions, &allowed, pool_limit);
        });
        allowed.truncate(pool_limit);

        // 本文の hydration は**プール確定後に 1 回だけ**（従来どおりの転送量）。ここでも org /
        // deleted_at の述語が再評価されるので、ループ中に soft-delete された node の本文が
        // 早いラウンドのスナップショット経由で結果に残ることもない（Codex P2）。
        let t = Instant::now();
        let rows = self.hydrate(ctx, &allowed).await?;
        timings.hydrate_ms = t.elapsed().as_millis() as u64 + liveness_ms;
        // 最終 hydration で落ちた分も採択から外す（rerank/build_results の filter_map と揃える）。
        // ラウンド判定〜ここまでの間に org 不一致・削除が判明した分も `hydrate_dropped` に含める
        // （除外件数を 1 つの指標で一貫して説明できるようにする・CodeRabbit）。
        let before_final_hydrate = allowed.len();
        allowed.retain(|c| rows.contains_key(&c.chunk_id));
        debug.hydrate_dropped += before_final_hydrate.saturating_sub(allowed.len()) as u32;

        // 6. rerank（認可済み・生存チャンクのみ）。
        let t = Instant::now();
        let ranked = self.rerank(ctx, query, &allowed, &rows).await?;
        debug.reranked = ranked.len() as u32;
        timings.rerank_ms = t.elapsed().as_millis() as u64;
        observe(&mut probe, |p| {
            p.on_reranked(&ranked, self.config.min_rerank_score);
        });

        let ranked = self.cut_below_min_score(ranked, &mut debug);
        observe(&mut probe, |p| p.on_final(&ranked));

        // 7(後半). 上位 top_k を確定し、親チャンクを展開する。
        let ranked: Vec<(Uuid, f32)> = ranked.into_iter().take(top_k).collect();
        let results = self.build_results(ctx, &ranked, &rows).await?;

        // 8. 引用監査（Task 2.7 受入条件: 引用 chunk と認可判定が監査ログに残る）と検索の記録。
        // 診断（probe あり）は引用でも利用者の検索でもないので、引用監査も検索ごとの記録
        // （rag_search_log・件数とゼロ件の集計）も残さない（診断側が `rag.diagnose` を残す）。
        debug.stage_ms = timings;
        if probe.is_some() {
            return Ok(SearchOutput { results, debug });
        }
        self.audit_citations(ctx, query, &results, &file_decisions, scope, trail)
            .await?;
        Ok(self.recorded(ctx, &trail, (mode, top_k), scope, bounds, results, debug))
    }

    /// 足切り（#100）: reranker の生スコアが下限未満のヒットは返さない（top_k を割っても
    /// 埋めない）。下限が未設定なら何もしない。落とした件数はデバッグに出す。
    fn cut_below_min_score(
        &self,
        ranked: Vec<(Uuid, f32)>,
        debug: &mut SearchDebug,
    ) -> Vec<(Uuid, f32)> {
        let Some(min) = self.config.min_rerank_score else {
            return ranked;
        };
        let before = ranked.len();
        let kept: Vec<(Uuid, f32)> = ranked.into_iter().filter(|(_, s)| *s >= min).collect();
        debug.below_min_score = before.saturating_sub(kept.len()) as u32;
        kept
    }

    /// クエリ埋め込み（keyword 単独モードでは不要なので `None`）。計装は [`crate::telemetry::embed`]。
    async fn embed_query(
        &self,
        ctx: &AuthContext,
        query: &str,
        mode: SearchMode,
    ) -> Result<Option<Vec<f32>>, RagError> {
        if mode == SearchMode::Keyword {
            return Ok(None);
        }
        let texts = [query.to_string()];
        let resp =
            crate::telemetry::embed(self.embedder.as_ref(), ctx, EmbedInput::Query, &texts).await?;
        Ok(resp.vectors.into_iter().next())
    }

    /// dense / keyword を並列取得する。
    #[allow(clippy::too_many_arguments)]
    async fn retrieve(
        &self,
        ctx: &AuthContext,
        query: &str,
        query_vector: Option<&[f32]>,
        mode: SearchMode,
        fetch_k: usize,
        prefilter: &PreFilter,
        scope_tags: &[String],
        exclude: &[Uuid],
    ) -> Result<(Vec<ScoredChunk>, Vec<ScoredChunk>), RagError> {
        let dense_fut = async {
            match (mode, query_vector) {
                (SearchMode::Keyword, _) | (_, None) => Ok(Vec::new()),
                (_, Some(vector)) => {
                    let span = tracing::info_span!(
                        "rag.vector.search",
                        "rag.search.limit" = fetch_k,
                        "rag.search.hits" = Empty,
                        "otel.status_code" = Empty,
                        "error.type" = Empty,
                    );
                    let res = self
                        .vector
                        .search(
                            ctx,
                            &VectorSearch {
                                vector,
                                limit: fetch_k,
                                prefilter,
                                scope_tags,
                                exclude,
                            },
                        )
                        .instrument(span.clone())
                        .await;
                    record_hits(&span, &res);
                    res
                }
            }
        };
        let keyword_fut = async {
            if mode == SearchMode::Dense {
                return Ok(Vec::new());
            }
            // Tantivy は同期 API のため blocking スレッドで実行する。
            let fulltext = Arc::clone(&self.fulltext);
            let ctx = ctx.clone();
            let query = query.to_string();
            let prefilter = prefilter.clone();
            let scope_tags = scope_tags.to_vec();
            let exclude = exclude.to_vec();
            let span = tracing::info_span!(
                "rag.keyword.search",
                "rag.search.limit" = fetch_k,
                "rag.search.hits" = Empty,
                "otel.status_code" = Empty,
                "error.type" = Empty,
            );
            let res = tokio::task::spawn_blocking(move || {
                fulltext.search(&ctx, &query, fetch_k, &prefilter, &scope_tags, &exclude)
            })
            .instrument(span.clone())
            .await
            .map_err(|e| RagError::Fulltext(format!("spawn_blocking: {e}")))
            .and_then(|r| r);
            record_hits(&span, &res);
            res
        };
        futures::try_join!(dense_fut, keyword_fut)
    }

    /// 引用監査: LLM/UI に出す chunk_id 群とその時の file 粒度認可判定を記録する。
    #[allow(clippy::too_many_arguments)] // 監査に載せる文脈の束（呼び出しは本モジュール内）。
    pub(super) async fn audit_citations(
        &self,
        ctx: &AuthContext,
        query: &str,
        results: &[SearchResult],
        file_decisions: &HashMap<Uuid, bool>,
        scope: Option<&SearchScope>,
        trail: crate::AuditTrail<'_>,
    ) -> Result<(), RagError> {
        // 検索語はサーバだけが持つ鍵で HMAC する（#833）。監査閲覧者は管理者でなくてもなれるので、
        // 鍵なしのハッシュだと「この語で検索した人がいるか」を自分で計算して確かめられてしまう。
        // 旧方式（鍵なしの sha256・`query_sha256`）の行とは突き合わせられない（キー名で区別する）。
        let query_hmac = self.query_hash_key.digest(ctx.tenant_id(), query);
        let (allowed_files, denied_files): (Vec<&Uuid>, Vec<&Uuid>) = {
            let mut allowed = Vec::new();
            let mut denied = Vec::new();
            for (file, ok) in file_decisions {
                if *ok {
                    allowed.push(file);
                } else {
                    denied.push(file);
                }
            }
            (allowed, denied)
        };
        let mut metadata = serde_json::json!({
            "query_hmac": query_hmac,
            "cited_chunk_ids": results.iter().map(|r| r.chunk_id).collect::<Vec<_>>(),
            "cited_file_ids": results.iter().map(|r| r.file_id).collect::<Vec<_>>(),
            "file_decisions": { "allowed": allowed_files, "denied": denied_files },
        });
        // 知識スコープ（skill・Task 6.8/6.12）を適用した検索であることを監査に残す。
        // モデルの絞り込み（#423）があれば交差後の実効スコープ（実際に検索した範囲）になる。
        if let Some(scope) = scope {
            metadata["scope"] = serde_json::json!({
                "folders": scope.folders,
                "files": scope.files,
            });
        }
        // チャットの回答のための検索なら、会話と回答を残す（1 回答の判定と引用を引ける・#829）。
        trail.annotate(&mut metadata);
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::RagSearch,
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

/// 取得系の span にヒット件数か失敗を刻む。
fn record_hits(span: &tracing::Span, res: &Result<Vec<ScoredChunk>, RagError>) {
    match res {
        Ok(hits) => {
            span.record("rag.search.hits", hits.len());
        }
        Err(e) => crate::telemetry::record_error(span, e),
    }
}
