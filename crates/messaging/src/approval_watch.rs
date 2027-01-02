//! AI が作ったチャットの承認待ちを、照会者への DM で知らせる（design §4.14・Task 14.17）。
//!
//! 見張りの対象は `channel_agent_reply` に残した行（`chat_thread_id` があるもの）のうち、いま承認待ちの run が
//! あるチャットで、周期タスクが拾う（作ってからの経過時間では切らない）。プロセスが再起動しても止まらず、複数のレプリカが動いても
//! `notified_approvals` への追記を先に取った 1 つだけが知らせる（二重通知しない）。
//! 承認できるのは従来どおり照会者本人だけで、DM は承認カードへの案内だけを運ぶ。

use authz::{AuthContext, Principal, PrincipalKind, TenantId};
use std::sync::Arc;
use std::time::Duration;
use storage::db_tenant::{begin_cross_tenant_tx, begin_tenant_tx};
use uuid::Uuid;

use crate::{AgentRuntime, Error, MessagingService};

/// 見張りの周期。
const TICK: Duration = Duration::from_secs(10);
/// 1 周で見る行の上限。
const BATCH: i64 = 500;

#[derive(sqlx::FromRow)]
struct WatchRow {
    tenant_id: String,
    org: String,
    id: Uuid,
    invoked_by: String,
    chat_thread_id: Uuid,
    chat_title: Option<String>,
    created_at: chrono::DateTime<chrono::Utc>,
}

impl MessagingService {
    /// 承認待ちの見張りを起動する（AI が構成されている構成だけ）。
    pub fn spawn_approval_watcher(
        self: &Arc<Self>,
        runtime: Arc<dyn AgentRuntime>,
    ) -> tokio::task::JoinHandle<()> {
        let svc = Arc::clone(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if let Err(e) = svc.watch_approvals_once(&runtime).await {
                    tracing::warn!(error = %e, "messaging: 承認待ちの見張りに失敗");
                }
            }
        })
    }

    /// 見張りを 1 周する。知らせた件数を返す。
    ///
    /// # Errors
    ///
    /// DB の失敗（チャット側の失敗は行ごとに飛ばす）。
    pub async fn watch_approvals_once(
        &self,
        runtime: &Arc<dyn AgentRuntime>,
    ) -> Result<usize, Error> {
        self.fail_unstarted_chats().await?;
        let mut sent = 0;
        // 承認待ちのある対象を、古い順にページを送って全部見る（上限で新しい分だけに偏らない）。
        let mut cursor: Option<(chrono::DateTime<chrono::Utc>, Uuid)> = None;
        loop {
            let rows = self.watch_page(cursor).await?;
            let last = rows.last().map(|r| (r.created_at, r.id));
            for r in &rows {
                sent += self.watch_one(runtime, r).await?;
            }
            if rows.len() < BATCH as usize {
                break;
            }
            cursor = last;
        }
        Ok(sent)
    }

    /// 依頼を投入しないまま止まった（投入の前にプロセスが落ちた）チャットへの移管を、本人への失敗の知らせに
    /// 変える（「作業を始めた」と表示しない・空のチャットへ案内しない）。投入は同じ行を「始めた」にするのと
    /// 同じトランザクションで確定するので、ここで変えた行に後から投入されることはない。
    async fn fail_unstarted_chats(&self) -> Result<(), Error> {
        type Stale = (String, String, Uuid, Uuid, String);
        let mut tx = begin_cross_tenant_tx(
            &self.pool,
            "messaging unstarted chat hand-off enumeration only",
        )
        .await?;
        // tenant-sql: allow(準備中のまま残った移管の有界列挙だけ。本文は読まない。更新は tenant tx で行う)
        // querylint: allow(scope/missing-predicate) 全 org を横断する列挙。行ごとの tenant_id・org で後段を絞る
        let rows: Vec<Stale> = sqlx::query_as(
            "SELECT tenant_id, org, id, channel_id, invoked_by FROM channel_agent_reply \
             WHERE chat_thread_id IS NOT NULL AND chat_started_at IS NULL AND visibility = 'private' \
               AND created_at < now() - make_interval(mins => $1) \
             ORDER BY created_at, id LIMIT $2",
        )
        .bind(crate::agent_save::CHAT_PREPARING_TIMEOUT_MINUTES)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for (tenant_id, org, id, channel, user) in rows {
            let Ok(tenant) = TenantId::parse(&tenant_id) else {
                continue;
            };
            let blocks = vec![chat::model::ContentBlock::Text {
                text: "チャットへ作業を移せませんでした（依頼を投入する前に処理が止まりました）。もう一度呼んでください。"
                    .into(),
            }];
            let mut tx = begin_tenant_tx(&self.pool, &tenant).await?;
            let changed = sqlx::query(
                "UPDATE channel_agent_reply SET visibility = 'failed', chat_thread_id = NULL, chat_title = NULL, \
                   blocks = $4, updated_at = now() \
                 WHERE tenant_id = $1 AND org = $2 AND id = $3 AND chat_started_at IS NULL",
            )
            .bind(&tenant_id)
            .bind(&org)
            .bind(id)
            .bind(sqlx::types::Json(&blocks))
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            if changed.rows_affected() > 0 {
                self.hub
                    .publish(
                        &tenant_id,
                        channel,
                        crate::pubsub::Signal::AgentReply { user_id: user },
                    )
                    .await;
            }
        }
        Ok(())
    }

    async fn watch_page(
        &self,
        after: Option<(chrono::DateTime<chrono::Utc>, Uuid)>,
    ) -> Result<Vec<WatchRow>, Error> {
        let mut tx =
            begin_cross_tenant_tx(&self.pool, "messaging approval watch enumeration only").await?;
        let (at, id) = after.unzip();
        // 対象は「いま承認を待っている run がある」AI のチャット（作ってからの経過時間では切らない。数日後の
        // 追加の依頼で承認待ちになっても知らせる）。承認待ちの run は少ないので、そこから引く
        // （generation_run_waiting_actor_idx・channel_agent_reply_chat_thread）。読むのは状態だけで本文は読まない。
        // tenant-sql: allow(AI が作ったチャットの有界列挙だけ。本文は読まない。通知は tenant tx と照会者の権限)
        // querylint: allow(scope/missing-predicate) 全 org を横断する見張りの列挙。行ごとの tenant_id・org で後段を絞る
        let rows: Vec<WatchRow> = sqlx::query_as(
            "SELECT tenant_id, org, id, invoked_by, chat_thread_id, chat_title, created_at \
             FROM channel_agent_reply WHERE chat_thread_id IS NOT NULL \
               AND (tenant_id, org, chat_thread_id) IN ( \
                 SELECT tenant_id, org, thread_id FROM generation_run WHERE status = 'waiting_approval') \
               AND ($2::timestamptz IS NULL OR (created_at, id) > ($2, $3)) \
             ORDER BY created_at, id LIMIT $1",
        )
        .bind(BATCH)
        .bind(at)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn watch_one(
        &self,
        runtime: &Arc<dyn AgentRuntime>,
        r: &WatchRow,
    ) -> Result<usize, Error> {
        let Ok(tenant) = TenantId::parse(&r.tenant_id) else {
            return Ok(0);
        };
        // 照会者の AuthContext（チャットの持ち主＝照会者・権限は増えない）。
        let ctx = AuthContext::new(
            Principal {
                kind: PrincipalKind::User,
                id: r.invoked_by.clone(),
                email: None,
                groups: vec![],
                roles: vec![],
                tenant_id: Some(r.tenant_id.clone()),
            },
            r.org.clone(),
            tenant,
        );
        let Ok((pending, _active)) = runtime.chat_status(&ctx, r.chat_thread_id).await else {
            return Ok(0);
        };
        // 題名は元の発言の保存期間で消える（見張りは続く）。
        let chat = r
            .chat_title
            .as_deref()
            .map_or_else(|| "チャット".to_string(), |t| format!("チャット「{t}」"));
        let mut sent = 0;
        for p in pending {
            let text = format!(
                "{chat}で承認が必要です（{}）。内容を確かめてから承認してください: [チャットを開く](/c/{})",
                p.tool_name, r.chat_thread_id
            );
            match self.notify_once(&ctx, r.id, &p.approval_id, &text).await {
                Ok(true) => sent += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!(error = %e, "messaging: 承認待ちを DM で知らせられません"),
            }
        }
        Ok(sent)
    }

    /// 承認待ちを 1 度だけ知らせる。「知らせた」の記録と DM の書込を同じトランザクションで確定する
    /// （途中で落ちても、記録だけ残って通知が失われる状態を作らない・複数レプリカでも 1 つだけが書く）。
    async fn notify_once(
        &self,
        ctx: &AuthContext,
        reply: Uuid,
        approval: &str,
        text: &str,
    ) -> Result<bool, Error> {
        let channel = self.agent_dm(ctx).await?;
        let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let claimed = sqlx::query(
            "UPDATE channel_agent_reply SET notified_approvals = array_append(notified_approvals, $4) \
             WHERE tenant_id = $1 AND org = $2 AND id = $3 AND NOT ($4 = ANY(notified_approvals))",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(reply)
        .bind(approval)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if !claimed {
            return Ok(false);
        }
        self.write_owner_notice(&mut tx, ctx, channel, text).await?;
        tx.commit().await?;
        self.hub
            .publish(ctx.tenant_id(), channel, crate::pubsub::Signal::Changed)
            .await;
        Ok(true)
    }
}
