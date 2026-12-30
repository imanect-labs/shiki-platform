//! 本人が頼んだ回答のうち、前回の取得より後に終わったもの（自分あての通知・`GET /me/notifications`）。
//!
//! 中身（題名・質問・回答・失敗の理由）は引かない。終わった run の行は書き換えない
//! （確定・状態の更新・停止・イベントの追記のどれも、終わっていない run だけを対象にする）ので、行を最後に書いた Tx が
//! 範囲に入るか（[`CommitWindow`]）で「1 回だけ」を決める。本人が止めた回答は `cancelled` で終わるので載らない。
//! 止めるのと失敗が重なったもの（`cancel_requested` の `failed`）も載せない。

#[allow(clippy::wildcard_imports)]
use super::*;

use authz::{AuthContext, Consistency, Relation};
use chrono::{DateTime, Utc};
use storage::CommitWindow;
use uuid::Uuid;

use crate::ChatError;

/// 終わった回答 1 件。
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct FinishedAnswer {
    pub run_id: Uuid,
    pub thread_id: Uuid,
    /// 失敗で終わったか（false は回答ができた）。
    pub failed: bool,
    pub at: DateTime<Utc>,
}

impl ChatStore {
    /// 範囲の中で終わった本人の回答を、（時刻, run）の順に `after` より後から `limit` 件まで返す（**認可の前の候補**）。
    /// 返す前に [`Self::viewable_threads`] で確かめること。消した会話のものは返さない。
    pub async fn finished_answers(
        &self,
        ctx: &AuthContext,
        window: &CommitWindow,
        after: Option<(DateTime<Utc>, Uuid)>,
        limit: i64,
    ) -> Result<Vec<FinishedAnswer>, ChatError> {
        sqlx::query_as(
            "SELECT r.run_id, r.thread_id, r.status = 'failed' AS failed, r.updated_at AS at \
             FROM generation_run r \
             JOIN thread t ON t.tenant_id = r.tenant_id AND t.id = r.thread_id \
                          AND t.org = $2 AND t.deleted_at IS NULL \
             WHERE r.tenant_id = $1 AND r.org = $2 AND r.actor = $3 \
               AND r.status IN ('done', 'failed') \
               AND NOT (r.status = 'failed' AND r.cancel_requested) \
               AND r.updated_at >= $4 \
               AND shiki_committed_between(r.xmin, $5::pg_snapshot, $6::pg_snapshot) \
               AND ($7::timestamptz IS NULL OR (r.updated_at, r.run_id) > ($7, $8)) \
             ORDER BY r.updated_at, r.run_id LIMIT $9",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .bind(window.since)
        .bind(&window.after)
        .bind(&window.upto)
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1))
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(|e| ChatError::Internal(format!("db: {e}")))
    }

    /// 会話のそれぞれを本人がいま見られるか（入力順・候補が無ければ OpenFGA に聞かない）。
    pub async fn viewable_threads(
        &self,
        ctx: &AuthContext,
        threads: &[Uuid],
    ) -> Result<Vec<bool>, ChatError> {
        self.holds_on_threads(ctx, Relation::Viewer, threads).await
    }

    /// 会話のそれぞれに本人が `relation` を持つか（入力順・剥奪を即時に効かせる・確かめられなければ `Unavailable`）。
    pub(super) async fn holds_on_threads(
        &self,
        ctx: &AuthContext,
        relation: Relation,
        threads: &[Uuid],
    ) -> Result<Vec<bool>, ChatError> {
        let objects: Vec<_> = threads
            .iter()
            .map(|id| ctx.ns().thread(&id.to_string()))
            .collect();
        authz::visible::holds_any(
            self.authz.as_ref(),
            &ctx.subject(),
            &[relation],
            &objects,
            Consistency::HigherConsistency,
        )
        .await
        .map_err(|e| ChatError::Unavailable(format!("authz: {e}")))
    }
}
