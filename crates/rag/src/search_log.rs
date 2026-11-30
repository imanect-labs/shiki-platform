//! 検索 1 回ごとの記録（段階ごとの件数・所要時間・ゼロ件の理由）。
//!
//! 検索で欲しい文書が出なかった失敗を後から追えるようにする土台。`SearchService` が計算する
//! [`SearchDebug`] を、検索 1 回につき `rag_search_log` に 1 行残す（migration 0125）。
//!
//! - **検索の文言・チャンク本文・スニペットは保存しない**（FR-16 の既定）。残すのは件数・段階・
//!   返した文書とチャンクの id・trace_id・会話と回答の id だけ。テーブルにも自由文の列は無い。
//! - 書き込みは検索の応答を待たせない（別タスクで書く）。失敗しても検索は成功させ、warn を出す。
//! - 読み書きは [`storage::db_tenant::begin_tenant_tx`] 経由（RLS の厳格ポリシー）。読み出しは
//!   さらに `tenant_id` ＋ `org` で絞る。
//! - 保持期間は監査ログと同じ `tenant.audit_retention_days`（既定 365 日）。

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use authz::{AuthContext, TenantId};
use sqlx::PgPool;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::audit_trail::AuditTrail;
use crate::error::RagError;
use crate::search_types::{SearchDebug, SearchMode, SearchResult};

/// 検索の呼び出し元。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchCaller {
    /// エージェントの `doc_search` ツール。
    DocSearch,
    /// 通常チャットの古典 RAG 注入。
    ClassicRag,
    /// `POST /search`。
    Api,
    /// それ以外（ミニアプリ・ワークフロー等）。
    #[default]
    Other,
}

impl SearchCaller {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SearchCaller::DocSearch => "doc_search",
            SearchCaller::ClassicRag => "classic_rag",
            SearchCaller::Api => "api",
            SearchCaller::Other => "other",
        }
    }
}

/// 0 件だった検索の理由（段階ごとの件数から導く・[`zero_reason`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZeroReason {
    /// 知識スコープとモデル・会話の絞り込みの交差が空（検索していない）。
    NarrowEmpty,
    /// 可読集合が空（読める文書・フォルダが 1 つも無い）。
    NoReadable,
    /// 候補が 0（索引に一致するものが無い）。
    NoCandidates,
    /// 権限の post-filter で全部落ちた。
    AuthzDeniedAll,
    /// post-filter は通ったが、hydrate（別 org・削除済み）で全部落ちた。
    HydrateDroppedAll,
    /// 絞り込みの範囲を検索時点の木で再検証して全部落ちた。
    OutOfScope,
    /// rerank のスコア下限で全部落ちた。
    BelowMinScoreAll,
    /// 件数からは説明できない。
    Unknown,
}

impl ZeroReason {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ZeroReason::NarrowEmpty => "narrow_empty",
            ZeroReason::NoReadable => "no_readable",
            ZeroReason::NoCandidates => "no_candidates",
            ZeroReason::AuthzDeniedAll => "authz_denied_all",
            ZeroReason::HydrateDroppedAll => "hydrate_dropped_all",
            ZeroReason::OutOfScope => "out_of_scope",
            ZeroReason::BelowMinScoreAll => "below_min_score_all",
            ZeroReason::Unknown => "unknown",
        }
    }
}

/// 0 件の理由を段階ごとの件数から導く（`returned > 0` なら `None`）。
///
/// 早い段階から順に見る: 交差が空 → 可読集合が空 → 候補が 0 → 権限で全部 → hydrate で全部 →
/// 範囲外で全部 → スコア下限で全部。
#[must_use]
pub fn zero_reason(debug: &SearchDebug, returned: usize, narrow_empty: bool) -> Option<ZeroReason> {
    if returned > 0 {
        return None;
    }
    if narrow_empty {
        return Some(ZeroReason::NarrowEmpty);
    }
    // tenant_only は可読集合の上限超過（＝読めるものが多い）なので「空」ではない。
    if debug.prefilter_mode == "tags" && debug.readable_tags == 0 {
        return Some(ZeroReason::NoReadable);
    }
    if debug.fused == 0 {
        return Some(ZeroReason::NoCandidates);
    }
    let after_authz = debug.fused.saturating_sub(debug.authz_denied_chunks);
    if after_authz == 0 {
        return Some(ZeroReason::AuthzDeniedAll);
    }
    if debug.reranked == 0 {
        // hydrate で落ちなかった分は、範囲の再検証（bounds）で落ちている。
        return Some(if debug.hydrate_dropped >= after_authz {
            ZeroReason::HydrateDroppedAll
        } else {
            ZeroReason::OutOfScope
        });
    }
    if debug.below_min_score >= debug.reranked {
        return Some(ZeroReason::BelowMinScoreAll);
    }
    Some(ZeroReason::Unknown)
}

/// 記録 1 行（書き込み用）。文言・本文を持つ欄は無い。
#[derive(Debug, Clone)]
pub struct SearchLogEntry {
    pub trace_id: Option<String>,
    pub thread_id: Option<Uuid>,
    pub message_id: Option<Uuid>,
    pub caller: SearchCaller,
    pub mode: SearchMode,
    pub scoped: bool,
    pub top_k: usize,
    pub debug: SearchDebug,
    /// 返した結果（順位順）の (node_id, chunk_id)。
    pub results: Vec<(Uuid, Uuid)>,
    pub zero_reason: Option<ZeroReason>,
    /// 検索を始めた時刻（アプリの時計で取ったまま `started_at` に入れる。回の順と作り直した試行の
    /// 境界は同じ時計どうしで比べるので、DB への往復の遅れが混ざらない）。
    pub started: Option<std::time::SystemTime>,
}

impl SearchLogEntry {
    /// 検索の出力から記録を組む。`narrow_empty` は絞り込みの交差が空で検索しなかったとき。
    #[must_use]
    pub fn new(
        trail: &AuditTrail<'_>,
        mode: SearchMode,
        scoped: bool,
        top_k: usize,
        debug: &SearchDebug,
        results: &[SearchResult],
        narrow_empty: bool,
    ) -> Self {
        SearchLogEntry {
            trace_id: trail.trace_id.and_then(safe_trace_id),
            thread_id: trail.thread_id,
            message_id: trail.message_id,
            caller: trail.caller,
            mode,
            scoped,
            top_k,
            debug: debug.clone(),
            results: results.iter().map(|r| (r.file_id, r.chunk_id)).collect(),
            zero_reason: zero_reason(debug, results.len(), narrow_empty),
            // 開始時刻は回答の検索の回を数えるためだけに使う（回答のための検索でなければ残さない）。
            started: trail.message_id.and(trail.started),
        }
    }
}

/// 時刻 → Unix 紀元からの µs（`timestamptz 'epoch' + n µs` で DB の時刻にする）。
pub(crate) fn epoch_micros(t: std::time::SystemTime) -> i64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

/// trace_id として残してよい形か（32 桁の小文字 16 進だけ）。
///
/// サーバが振る trace_id は OTel のトレース ID（32 桁の 16 進）と、ワークフローの実行 ID
/// （UUID の 16 進 32 桁）だけ。それ以外の形は外から渡った値（検索語・トークン等）であり得るので
/// 残さない（migration の CHECK と同じ規則）。
#[must_use]
pub fn safe_trace_id(trace_id: &str) -> Option<String> {
    let ok = trace_id.len() == 32
        && trace_id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    ok.then(|| trace_id.to_owned())
}

fn mode_str(mode: SearchMode) -> &'static str {
    match mode {
        SearchMode::Hybrid => "hybrid",
        SearchMode::Dense => "dense",
        SearchMode::Keyword => "keyword",
    }
}

fn int(v: u32) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}

fn ms(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// 記録 1 行（読み出し用）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SearchLogRow {
    pub id: Uuid,
    pub principal: String,
    pub trace_id: Option<String>,
    pub thread_id: Option<Uuid>,
    pub message_id: Option<Uuid>,
    pub caller: String,
    pub mode: String,
    pub scoped: bool,
    pub top_k: i32,
    pub returned: i32,
    pub prefilter_mode: Option<String>,
    pub readable_tags: i32,
    pub dense_hits: i32,
    pub keyword_hits: i32,
    pub fused: i32,
    pub authz_denied_chunks: i32,
    pub authz_denied_files: i32,
    pub backfill_rounds: i32,
    pub hydrate_dropped: i32,
    pub reranked: i32,
    pub below_min_score: i32,
    pub readable_set_ms: i64,
    pub embed_ms: i64,
    pub retrieve_ms: i64,
    pub post_filter_ms: i64,
    pub rerank_ms: i64,
    pub hydrate_ms: i64,
    pub result_node_ids: Vec<Uuid>,
    pub result_chunk_ids: Vec<Uuid>,
    pub zero_reason: Option<String>,
    /// その回答の中で何回目の検索か（回答の確定で付く・2 以上が検索し直し）。
    pub search_round: Option<i32>,
    /// 返したチャンクが回答の引用に 1 つも入らなかったか（回答の確定で付く）。
    pub uncited: Option<bool>,
}

/// 保持期間の削除 1 回あたりの行数。
const SWEEP_BATCH: i64 = 5_000;
/// 監査ログの保持日数の既定（`tenant` 行が無いテナント向け・migration 0106 と同じ）。
const DEFAULT_RETENTION_DAYS: i32 = 365;

/// 書き込み待ちの記録の上限（DB が止まって溜まり続けたときだけ溢れる）。
const QUEUE_CAPACITY: usize = 4096;

/// 書き込み係へ渡す 1 件（記録の追加か、回答の印付け）。
///
/// 印付けも同じ係が順に処理するので、回答の確定より前に積んだ検索の記録は、印を付ける時点で
/// 必ず書き終わっている。
pub(crate) enum Job {
    Write(AuthContext, SearchLogEntry),
    Mark(AuthContext, crate::search_log_marks::AnswerMarks),
}

/// `rag_search_log` の読み書き。
#[derive(Clone)]
pub struct SearchLog {
    pub(crate) pool: PgPool,
    capacity: usize,
    /// 書き込み係（1 本・最初の記録で起動）への送り口。
    queue: Arc<OnceLock<mpsc::Sender<Job>>>,
}

impl SearchLog {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self::with_queue_capacity(pool, QUEUE_CAPACITY)
    }

    /// 書き込み待ちの上限を指定して作る（0 は 1 として扱う）。
    #[must_use]
    pub fn with_queue_capacity(pool: PgPool, capacity: usize) -> Self {
        SearchLog {
            pool,
            capacity: capacity.max(1),
            queue: Arc::new(OnceLock::new()),
        }
    }

    /// 1 行書く（テナント文脈つきのトランザクション）。
    ///
    /// # Errors
    ///
    /// DB への書き込みに失敗したとき。
    pub async fn write(&self, ctx: &AuthContext, entry: &SearchLogEntry) -> Result<(), RagError> {
        let d = &entry.debug;
        let t = &d.stage_ms;
        let (nodes, chunks): (Vec<Uuid>, Vec<Uuid>) = entry.results.iter().copied().unzip();
        let prefilter = Some(d.prefilter_mode.as_str()).filter(|m| !m.is_empty());
        let mut tx = storage::db_tenant::begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        // 撤去中・撤去済みのテナントには書かない。テナント行を共有ロックで読むので、撤去
        // （`mark_deleting` の UPDATE → 各データの消去）とは直列になり、消去の後に遅れて届いた
        // 書き込みが記録を復活させることはない（テナント行が無い構成は書く）。
        let status: Option<String> =
            sqlx::query_scalar("select status from tenant where tenant_id = $1 for share")
                .bind(ctx.tenant_id())
                .fetch_optional(&mut *tx)
                .await?;
        if status.is_some_and(|s| s != "active") {
            tracing::debug!("撤去中のテナントの検索は記録しない");
            return Ok(());
        }
        sqlx::query(
            "insert into rag_search_log (tenant_id, org, id, principal, trace_id, thread_id, \
               message_id, caller, mode, scoped, top_k, returned, prefilter_mode, readable_tags, \
               dense_hits, keyword_hits, fused, authz_denied_chunks, authz_denied_files, \
               backfill_rounds, hydrate_dropped, reranked, below_min_score, readable_set_ms, \
               embed_ms, retrieve_ms, post_filter_ms, rerank_ms, hydrate_ms, result_node_ids, \
               result_chunk_ids, zero_reason, started_at) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, \
               $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31, $32, \
               timestamptz 'epoch' + $33::bigint * interval '1 microsecond')",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(Uuid::new_v4())
        .bind(&ctx.principal().id)
        .bind(entry.trace_id.as_deref())
        .bind(entry.thread_id)
        .bind(entry.message_id)
        .bind(entry.caller.as_str())
        .bind(mode_str(entry.mode))
        .bind(entry.scoped)
        .bind(i32::try_from(entry.top_k).unwrap_or(i32::MAX))
        .bind(i32::try_from(nodes.len()).unwrap_or(i32::MAX))
        .bind(prefilter)
        .bind(int(d.readable_tags))
        .bind(int(d.dense_hits))
        .bind(int(d.keyword_hits))
        .bind(int(d.fused))
        .bind(int(d.authz_denied_chunks))
        .bind(int(d.authz_denied_files))
        .bind(int(d.backfill_rounds))
        .bind(int(d.hydrate_dropped))
        .bind(int(d.reranked))
        .bind(int(d.below_min_score))
        .bind(ms(t.readable_set_ms))
        .bind(ms(t.embed_ms))
        .bind(ms(t.retrieve_ms))
        .bind(ms(t.post_filter_ms))
        .bind(ms(t.rerank_ms))
        .bind(ms(t.hydrate_ms))
        .bind(&nodes)
        .bind(&chunks)
        .bind(entry.zero_reason.map(ZeroReason::as_str))
        // 開始時刻（Unix 紀元からの µs）。開始が分からなければ NULL。
        .bind(entry.started.map(epoch_micros))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 検索の応答を待たせずに書く。失敗しても検索には影響させず warn を出す。
    ///
    /// 記録は 1 本の書き込み係が順に書く（DB の接続は同時に 1 本しか使わない・検索の接続を
    /// 奪わない）。書き込み待ちが上限（既定 4096 件）に達したとき（DB が止まっている等）だけ、
    /// 書かずに warn を出して `false` を返す。
    pub fn spawn_write(&self, ctx: &AuthContext, entry: SearchLogEntry) -> bool {
        if self.enqueue(Job::Write(ctx.clone(), entry)) {
            return true;
        }
        tracing::warn!("検索の記録の書き込み待ちが溢れたため、この検索は記録しません");
        false
    }

    /// 書き込み係へ 1 件積む（係は最初の 1 件で起動）。待ちが上限なら `false`。
    pub(crate) fn enqueue(&self, job: Job) -> bool {
        let tx = self.queue.get_or_init(|| {
            let (tx, rx) = mpsc::channel(self.capacity);
            tokio::spawn(Self::run_writer(self.clone(), rx));
            tx
        });
        tx.try_send(job).is_ok()
    }

    /// 書き込み係: 届いた順に 1 件ずつ処理する。
    async fn run_writer(log: SearchLog, mut rx: mpsc::Receiver<Job>) {
        while let Some(job) = rx.recv().await {
            match job {
                Job::Write(ctx, entry) => {
                    if let Err(e) = log.write(&ctx, &entry).await {
                        tracing::warn!(
                            error = %e,
                            trace_id = entry.trace_id.as_deref().unwrap_or(""),
                            "検索の記録（rag_search_log）の書き込みに失敗しました（検索は成功扱い）"
                        );
                    }
                }
                Job::Mark(ctx, marks) => {
                    if let Err(e) = log.mark_answer(&ctx, &marks).await {
                        tracing::warn!(
                            error = %e,
                            message_id = %marks.message_id,
                            "検索の記録への回答の印付けに失敗しました（回答は確定済み）"
                        );
                    }
                }
            }
        }
    }

    /// 自分の検索の記録を trace_id で引く（呼び出し元の `tenant_id` ＋ `org` ＋ 本人の行だけ）。
    ///
    /// 他人の記録は返さない。管理者が組織の記録を見る経路は、権限の検査と一緒に別に足す。
    ///
    /// # Errors
    ///
    /// DB の読み出しに失敗したとき。
    pub async fn by_trace(
        &self,
        ctx: &AuthContext,
        trace_id: &str,
    ) -> Result<Vec<SearchLogRow>, RagError> {
        let mut tx = storage::db_tenant::begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let rows = sqlx::query_as::<_, SearchLogRow>(
            "select id, principal, trace_id, thread_id, message_id, caller, mode, scoped, top_k, \
               returned, prefilter_mode, readable_tags, dense_hits, keyword_hits, fused, \
               authz_denied_chunks, authz_denied_files, backfill_rounds, hydrate_dropped, reranked, \
               below_min_score, readable_set_ms, embed_ms, retrieve_ms, post_filter_ms, rerank_ms, \
               hydrate_ms, result_node_ids, result_chunk_ids, zero_reason, search_round, uncited \
             from rag_search_log \
             where tenant_id = $1 and org = $2 and principal = $3 and trace_id = $4 \
             order by created_at, id",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .bind(trace_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// テナント消去（SAAS.2）: そのテナントの記録を全て消す。
    ///
    /// # Errors
    ///
    /// tenant_id が不正なとき・DB の削除に失敗したとき。
    pub async fn purge_tenant(&self, tenant_id: &str) -> Result<u64, RagError> {
        let tenant =
            TenantId::parse(tenant_id).map_err(|e| RagError::InvalidTenant(e.to_string()))?;
        let mut tx = storage::db_tenant::begin_tenant_tx(&self.pool, &tenant).await?;
        let n = sqlx::query("delete from rag_search_log where tenant_id = $1")
            .bind(tenant.as_str())
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(n)
    }

    /// 保持期間（テナントの `audit_retention_days`）を過ぎた行を全テナントで消す。消した行数を返す。
    ///
    /// # Errors
    ///
    /// DB の削除に失敗したとき。
    pub async fn sweep(&self) -> Result<u64, RagError> {
        let mut total = 0u64;
        loop {
            let mut tx =
                storage::db_tenant::begin_cross_tenant_tx(&self.pool, "rag_search_log_retention")
                    .await?;
            let n = sqlx::query(
                "delete from rag_search_log where ctid = any(array( \
                   select l.ctid from rag_search_log l \
                   left join tenant t on t.tenant_id = l.tenant_id \
                   where l.created_at < now() - make_interval(days => coalesce(t.audit_retention_days, $1)) \
                      or t.status = 'deleted' \
                   limit $2))",
            )
            .bind(DEFAULT_RETENTION_DAYS)
            .bind(SWEEP_BATCH)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tx.commit().await?;
            total += n;
            if i64::try_from(n).unwrap_or(i64::MAX) < SWEEP_BATCH {
                return Ok(total);
            }
        }
    }

    /// 保持期間の削除をバックグラウンドで回す（起動直後にも 1 回）。
    pub fn spawn_retention_timer(self, interval: Duration) -> tokio::task::JoinHandle<()> {
        let interval = interval.max(Duration::from_mins(10));
        tokio::spawn(async move {
            loop {
                match self.sweep().await {
                    Ok(0) => {}
                    Ok(n) => {
                        tracing::info!(rows = n, "検索の記録の保持期間を過ぎた行を削除しました");
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "検索の記録の保持期間の適用に失敗しました");
                    }
                }
                tokio::time::sleep(interval).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn debug(prefilter: &str, readable: u32) -> SearchDebug {
        SearchDebug {
            prefilter_mode: prefilter.into(),
            readable_tags: readable,
            ..SearchDebug::default()
        }
    }

    #[test]
    fn returned_results_have_no_reason() {
        assert_eq!(zero_reason(&debug("tags", 0), 1, true), None);
    }

    #[test]
    fn narrow_empty_wins() {
        assert_eq!(
            zero_reason(&SearchDebug::default(), 0, true),
            Some(ZeroReason::NarrowEmpty)
        );
    }

    #[test]
    fn empty_readable_set() {
        assert_eq!(
            zero_reason(&debug("tags", 0), 0, false),
            Some(ZeroReason::NoReadable)
        );
        // tenant_only（上限超過）は空ではない。
        assert_eq!(
            zero_reason(&debug("tenant_only", 0), 0, false),
            Some(ZeroReason::NoCandidates)
        );
    }

    #[test]
    fn no_candidates() {
        assert_eq!(
            zero_reason(&debug("tags", 3), 0, false),
            Some(ZeroReason::NoCandidates)
        );
    }

    #[test]
    fn all_denied_by_post_filter() {
        let d = SearchDebug {
            fused: 4,
            authz_denied_chunks: 4,
            ..debug("tags", 3)
        };
        assert_eq!(zero_reason(&d, 0, false), Some(ZeroReason::AuthzDeniedAll));
    }

    #[test]
    fn all_dropped_by_hydrate() {
        let d = SearchDebug {
            fused: 4,
            authz_denied_chunks: 1,
            hydrate_dropped: 3,
            ..debug("tags", 3)
        };
        assert_eq!(
            zero_reason(&d, 0, false),
            Some(ZeroReason::HydrateDroppedAll)
        );
    }

    #[test]
    fn all_out_of_scope() {
        let d = SearchDebug {
            fused: 4,
            hydrate_dropped: 1,
            ..debug("tags", 3)
        };
        assert_eq!(zero_reason(&d, 0, false), Some(ZeroReason::OutOfScope));
    }

    #[test]
    fn all_below_min_score() {
        let d = SearchDebug {
            fused: 4,
            reranked: 4,
            below_min_score: 4,
            ..debug("tags", 3)
        };
        assert_eq!(
            zero_reason(&d, 0, false),
            Some(ZeroReason::BelowMinScoreAll)
        );
        let d = SearchDebug {
            below_min_score: 1,
            ..d
        };
        assert_eq!(zero_reason(&d, 0, false), Some(ZeroReason::Unknown));
    }

    #[test]
    fn trace_id_keeps_only_token_like_values() {
        assert_eq!(
            safe_trace_id("4bf92f3577b34da6a3ce929d0e0e4736").as_deref(),
            Some("4bf92f3577b34da6a3ce929d0e0e4736")
        );
        // 英数字だけの検索語・トークン・大文字の 16 進も残さない。
        assert_eq!(safe_trace_id("quarterlysalesforecast"), None);
        assert_eq!(safe_trace_id("ghp0123456789abcdefABCDEF01234567"), None);
        assert_eq!(safe_trace_id("4BF92F3577B34DA6A3CE929D0E0E4736"), None);
        assert_eq!(safe_trace_id("trace-a.b:c_d"), None);
        assert_eq!(safe_trace_id(""), None);
        assert_eq!(safe_trace_id("四半期売上"), None);
        assert_eq!(safe_trace_id("sales forecast"), None);
        assert_eq!(safe_trace_id(&"a".repeat(129)), None);
    }

    #[tokio::test]
    async fn writes_beyond_the_queue_capacity_are_dropped() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
            .unwrap();
        let ctx = AuthContext::new(
            authz::Principal {
                kind: authz::PrincipalKind::User,
                id: "u".into(),
                email: None,
                groups: vec![],
                roles: vec![],
                tenant_id: Some("t".into()),
            },
            "o".into(),
            TenantId::parse("t").unwrap(),
        );
        let entry = SearchLogEntry::new(
            &AuditTrail::default(),
            SearchMode::Hybrid,
            false,
            1,
            &SearchDebug::default(),
            &[],
            false,
        );
        // 書き込み係が到達できない DB で詰まっている間に、待ちの上限（1）を超えた分は捨てる。
        let log = SearchLog::with_queue_capacity(pool, 1);
        let results: Vec<bool> = (0..4)
            .map(|_| log.spawn_write(&ctx, entry.clone()))
            .collect();
        assert!(results[0], "最初の 1 件は受け付ける");
        assert!(
            results.iter().any(|ok| !ok),
            "上限を超えた分は捨てる: {results:?}"
        );
    }

    #[test]
    fn epoch_micros_is_exact() {
        use std::time::{Duration, UNIX_EPOCH};
        let t = UNIX_EPOCH + Duration::from_micros(1_795_000_000_123_456);
        assert_eq!(epoch_micros(t), 1_795_000_000_123_456);
        assert_eq!(epoch_micros(UNIX_EPOCH - Duration::from_secs(1)), 0);
    }

    #[test]
    fn only_answer_searches_keep_their_start_time() {
        let started = std::time::SystemTime::now();
        let new = |trail: AuditTrail<'_>| {
            SearchLogEntry::new(
                &trail,
                SearchMode::Hybrid,
                false,
                1,
                &SearchDebug::default(),
                &[],
                false,
            )
        };
        let api = AuditTrail {
            started: Some(started),
            ..AuditTrail::default()
        };
        assert_eq!(new(api).started, None, "回答のための検索でなければ残さない");
        let answer = AuditTrail {
            started: Some(started),
            ..AuditTrail::for_answer(None, Uuid::new_v4(), Uuid::new_v4())
        };
        assert_eq!(new(answer).started, Some(started));
    }

    #[test]
    fn vocabularies_match_the_migration() {
        let sql = include_str!("../../../migrations/0125_rag_search_log.sql");
        for r in [
            ZeroReason::NarrowEmpty,
            ZeroReason::NoReadable,
            ZeroReason::NoCandidates,
            ZeroReason::AuthzDeniedAll,
            ZeroReason::HydrateDroppedAll,
            ZeroReason::OutOfScope,
            ZeroReason::BelowMinScoreAll,
            ZeroReason::Unknown,
        ] {
            assert!(sql.contains(&format!("'{}'", r.as_str())), "{r:?}");
        }
        for c in [
            SearchCaller::DocSearch,
            SearchCaller::ClassicRag,
            SearchCaller::Api,
            SearchCaller::Other,
        ] {
            assert!(sql.contains(&format!("'{}'", c.as_str())), "{c:?}");
        }
        for m in [SearchMode::Hybrid, SearchMode::Dense, SearchMode::Keyword] {
            assert!(sql.contains(&format!("'{}'", mode_str(m))), "{m:?}");
        }
    }
}
