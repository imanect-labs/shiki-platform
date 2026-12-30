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
use uuid::Uuid;

use crate::model::PendingApproval;
use crate::ChatError;

/// 1 回に返す件数の上限（ホームに出すのは数件。全件取得はしない）。
const MAX_PENDING: i64 = 20;
/// editor の確認にかける候補の数。確認で落ちた分だけ古い承認待ちが繰り上がるよう、`limit` より
/// 多めに引く（1 ユーザーの承認待ちは保留の上限で数件に収まる・batch_check 1 往復の 50 件）。
pub const PENDING_CANDIDATES: i64 = 50;

/// 承認待ちとみなす条件と並び（一覧と本人への知らせで同じ）。$1 = テナント・$2 = 組織・$3 = 本人・$4 = 件数。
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

#[derive(sqlx::FromRow)]
struct PendingKeyRow {
    thread_id: Uuid,
    run_id: Uuid,
    tool_call_id: String,
    requested_at: DateTime<Utc>,
}

/// 承認待ちの見分けに要る分だけ（中身を持たない・本人への知らせが使う）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApprovalKey {
    pub thread_id: Uuid,
    pub run_id: Uuid,
    pub tool_call_id: String,
    pub requested_at: DateTime<Utc>,
    /// 本人がいま承認できるか（会話の editor か）。false は件数にも知らせにも出さない。
    pub allowed: bool,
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
            )
            .await?;
        let threads: Vec<Uuid> = rows.iter().map(|r| r.thread_id).collect();
        let allowed = self.approvable(ctx, &threads).await?;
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

    /// [`Self::list_pending_approvals`] と同じ候補と同じ確認の、id と日時だけの形（件数と知らせの材料）。
    /// 会話の題名・元のノート・ツール名は DB からも引かない。
    pub async fn pending_approval_keys(
        &self,
        ctx: &AuthContext,
    ) -> Result<Vec<PendingApprovalKey>, ChatError> {
        let rows: Vec<PendingKeyRow> = self
            .pending_candidates(
                ctx,
                "r.thread_id, r.run_id, r.pending_approval->>'tool_call_id' AS tool_call_id",
            )
            .await?;
        let threads: Vec<Uuid> = rows.iter().map(|r| r.thread_id).collect();
        let allowed = self.approvable(ctx, &threads).await?;
        Ok(rows
            .into_iter()
            .zip(allowed)
            .map(|(r, allowed)| PendingApprovalKey {
                thread_id: r.thread_id,
                run_id: r.run_id,
                tool_call_id: r.tool_call_id,
                requested_at: r.requested_at,
                allowed,
            })
            .collect())
    }

    /// 承認待ちの候補の、`columns` の列（新しい順・[`PENDING_CANDIDATES`] 件まで・**認可の前**）。
    async fn pending_candidates<R>(
        &self,
        ctx: &AuthContext,
        columns: &'static str,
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
            .bind(PENDING_CANDIDATES)
            .fetch_all(&self.db)
            .await
            .map_err(|e| ChatError::Internal(format!("db: {e}")))
    }

    /// 会話のそれぞれで、本人がいま承認できるか（入力順）。post-filter: 承認 API と同じく thread の editor を
    /// 要る（共有の剥奪は即時に効かせる）。候補が無ければ OpenFGA に聞かない。
    async fn approvable(
        &self,
        ctx: &AuthContext,
        threads: &[Uuid],
    ) -> Result<Vec<bool>, ChatError> {
        self.holds_on_threads(ctx, Relation::Editor, threads).await
    }
}
