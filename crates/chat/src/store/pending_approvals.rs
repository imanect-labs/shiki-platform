//! 自分の承認を待っている run の一覧（ホームの「今日のこと」・#965）。
//!
//! 承認できるのは run の actor 本人だけ（[`ChatStore::submit_approval`] の confused-deputy 対策）
//! なので、一覧は **自分が actor の run** に限る。SQL で tenant / org / actor / 承認待ちに絞って
//! 1 本で引き（pre-filter）、返す前に thread への editor 権限を OpenFGA でまとめて確かめる
//! （post-filter・承認 API と同じ relation）。共有を外された thread の承認待ちは出さない。

#[allow(clippy::wildcard_imports)]
use super::*;

use authz::{AuthContext, Relation};
use chrono::{DateTime, Utc};
use storage::CommitWindow;
use uuid::Uuid;

use crate::model::PendingApproval;
use crate::ChatError;

/// 1 回に返す件数の上限（ホームに出すのは数件。全件取得はしない）。
const MAX_PENDING: i64 = 20;
/// editor の確認にかける候補の数。確認で落ちた分だけ古い承認待ちが繰り上がるよう、`limit` より
/// 多めに引く（1 ユーザーの承認待ちは保留の上限で数件に収まる・batch_check 1 往復の 50 件）。
const CANDIDATES: i64 = 50;

/// 承認待ちとみなす条件と並び（件数の [`ChatStore::count_pending_approvals`] も同じ条件にする）。$1 = テナント・$2 = 組織・$3 = 本人・$4 = 件数。
///
/// pending_approval は status を waiting_approval にする直前に書かれる（sink → approver）。両方そろった run だけを
/// 「承認待ち」とみなす。並びは承認を求めた時刻（run の updated_at は待機中もハートビートで進むので使わない）。
/// 読めない旧形式は run の作成時刻で代える（[`REQUESTED_AT`]）。
const WAITING: &str = "FROM generation_run r \
     JOIN thread t ON t.tenant_id = r.tenant_id AND t.id = r.thread_id \
                      AND t.org = r.org AND t.deleted_at IS NULL \
     WHERE r.tenant_id = $1 AND r.org = $2 AND r.actor = $3 \
       AND r.status = 'waiting_approval' AND r.pending_approval IS NOT NULL \
       AND r.pending_approval ? 'tool_call_id' AND r.pending_approval ? 'tool_name' \
     ORDER BY requested_at DESC, r.run_id DESC LIMIT $4";
const REQUESTED_AT: &str = "COALESCE((r.pending_approval->>'requested_at')::timestamptz, \
     r.created_at) AS requested_at";

#[derive(sqlx::FromRow)]
struct PendingRow {
    thread_id: Uuid,
    thread_title: String,
    origin_note_id: Option<Uuid>,
    origin_note_name: Option<String>,
    run_id: Uuid,
    tool_call_id: String,
    tool_name: String,
    requested_at: DateTime<Utc>,
}

/// 承認待ちに入った run の見分け（id と日時だけ）。
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ArrivedApproval {
    pub thread_id: Uuid,
    pub run_id: Uuid,
    /// 承認を求めた時刻。
    pub at: DateTime<Utc>,
}

impl ChatStore {
    /// 自分の承認を待っている run を、承認を求めた時刻の新しい順に返す（最大 `limit` 件）。
    pub async fn list_pending_approvals(
        &self,
        ctx: &AuthContext,
        limit: i64,
    ) -> Result<Vec<PendingApproval>, ChatError> {
        let limit = limit.clamp(1, MAX_PENDING);
        // ツールの入力・理由は引かない（ホームでは出さない。中身は会話の承認カードで確かめる）。
        let rows: Vec<PendingRow> = self
            .pending_candidates(
                ctx,
                "r.thread_id, t.title AS thread_title, t.origin_note_id, t.origin_note_name, \
                 r.run_id, r.pending_approval->>'tool_call_id' AS tool_call_id, \
                 r.pending_approval->>'tool_name' AS tool_name",
                CANDIDATES,
            )
            .await?;
        let threads: Vec<Uuid> = rows.iter().map(|r| r.thread_id).collect();
        let allowed = self
            .approvable_threads(ctx, &threads)
            .await
            .map_err(|e| ChatError::Internal(e.to_string()))?;
        Ok(rows
            .into_iter()
            .zip(allowed)
            .filter_map(|(r, ok)| ok.then_some(r))
            .take(usize::try_from(limit).unwrap_or(1))
            .map(|r| PendingApproval {
                thread_id: r.thread_id,
                thread_title: r.thread_title,
                origin_note_id: r.origin_note_id,
                origin_note_name: r.origin_note_name,
                run_id: r.run_id,
                tool_call_id: r.tool_call_id,
                tool_name: r.tool_name,
                requested_at: r.requested_at,
            })
            .collect())
    }

    /// 本人がいま承認できる承認待ちの数（[`Self::list_pending_approvals`] と同じ条件と確認）。会話ごとにまとめて全部を
    /// 数える（途中で打ち切ると、権限を失った会話の分に押されて、承認できるものを落とす）。
    pub async fn count_pending_approvals(&self, ctx: &AuthContext) -> Result<u64, ChatError> {
        let rows: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT r.thread_id, count(*) FROM generation_run r \
             JOIN thread t ON t.tenant_id = r.tenant_id AND t.id = r.thread_id \
                          AND t.org = $2 AND t.deleted_at IS NULL \
             WHERE r.tenant_id = $1 AND r.org = $2 AND r.actor = $3 \
               AND r.status = 'waiting_approval' AND r.pending_approval IS NOT NULL \
               AND r.pending_approval ? 'tool_call_id' AND r.pending_approval ? 'tool_name' \
             GROUP BY r.thread_id",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .fetch_all(&self.db)
        .await
        .map_err(|e| ChatError::Internal(format!("db: {e}")))?;
        let (threads, counts): (Vec<Uuid>, Vec<i64>) = rows.into_iter().unzip();
        let allowed = self.approvable_threads(ctx, &threads).await?;
        Ok(counts
            .into_iter()
            .zip(allowed)
            .filter(|(_, ok)| *ok)
            .map(|(n, _)| u64::try_from(n).unwrap_or(0))
            .sum())
    }

    /// 範囲の中で本人の承認を待ち始めた run（（求めた時刻, run）の順・`after` より後から `limit` 件・**認可の前の
    /// 候補**。返す前に [`Self::approvable_threads`] で確かめる）。もう決まったものは載せない。
    ///
    /// 待ちに入った Tx の番号（`waiting_xid`）で見分ける。待っている間の書き換えでは変わらず、別のワーカーの待ち直しは
    /// 前の番号を引き継ぐので、もう一度載ることはない。待ち直しの途中で状態が running に戻っている間も載せる（生成し
    /// 直して承認が要らなくなることはあり得る。開いた先の画面が今の状態を出す）。決定の記録があるものは、ワーカーが
    /// 拾う前でも載せない。
    pub async fn arrived_approvals(
        &self,
        ctx: &AuthContext,
        window: &CommitWindow,
        after: Option<(DateTime<Utc>, Uuid)>,
        limit: i64,
    ) -> Result<Vec<ArrivedApproval>, ChatError> {
        sqlx::query_as(
            "SELECT p.thread_id, p.run_id, p.at FROM ( \
                 SELECT r.thread_id, r.run_id, \
                        COALESCE((r.pending_approval->>'requested_at')::timestamptz, r.created_at) AS at \
                 FROM generation_run r \
                 JOIN thread t ON t.tenant_id = r.tenant_id AND t.id = r.thread_id \
                              AND t.org = $2 AND t.deleted_at IS NULL \
                 WHERE r.tenant_id = $1 AND r.org = $2 AND r.actor = $3 \
                   AND r.pending_approval IS NOT NULL \
                   AND r.status IN ('running', 'waiting_approval') \
                   AND NOT EXISTS (SELECT 1 FROM run_approval a \
                                   WHERE a.tenant_id = $1 AND a.org = $2 AND a.run_id = r.run_id \
                                     AND a.tool_call_id = r.pending_approval->>'tool_call_id' \
                                     AND a.request_id IS NOT DISTINCT FROM \
                                         (r.pending_approval->>'request_id')::uuid) \
                   AND pg_visible_in_snapshot( \
                           (r.pending_approval->>'waiting_xid')::xid8, $5::pg_snapshot) \
                   AND NOT pg_visible_in_snapshot( \
                           (r.pending_approval->>'waiting_xid')::xid8, $4::pg_snapshot)) p \
             WHERE $6::timestamptz IS NULL OR (p.at, p.run_id) > ($6, $7) \
             ORDER BY p.at, p.run_id LIMIT $8",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .bind(&window.after)
        .bind(&window.upto)
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1))
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(|e| ChatError::Internal(format!("db: {e}")))
    }

    /// 承認待ちの候補の、`columns` と承認を求めた時刻（新しい順・`limit` 件まで・**認可の前**）。
    async fn pending_candidates<R>(
        &self,
        ctx: &AuthContext,
        columns: &'static str,
        limit: i64,
    ) -> Result<Vec<R>, ChatError>
    where
        R: for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> + Send + Unpin,
    {
        let sql = format!("SELECT {columns}, {REQUESTED_AT} {WAITING}");
        // querylint: allow(injection/format-sql) 差し込むのはこのファイルの定数の列名と条件だけ
        sqlx::query_as(&sql)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(&ctx.principal().id)
            .bind(limit)
            .fetch_all(&self.db)
            .await
            .map_err(|e| ChatError::Internal(format!("db: {e}")))
    }

    /// 会話のそれぞれで、本人がいま承認できるか（入力順）。post-filter: 承認 API と同じく thread の editor を
    /// 要る（共有の剥奪は即時に効かせる）。候補が無ければ OpenFGA に聞かない。
    pub async fn approvable_threads(
        &self,
        ctx: &AuthContext,
        threads: &[Uuid],
    ) -> Result<Vec<bool>, ChatError> {
        self.holds_on_threads(ctx, Relation::Editor, threads).await
    }
}
