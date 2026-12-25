//! エージェントの回答の保存。文脈に使った発言の版の確認と、回答の保存・チャットへの投入を直列化する。

use std::sync::Arc;

use authz::AuthContext;
use chat::model::ContentBlock;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use sqlx::PgConnection;
use storage::db_tenant::{begin_tenant_tx, set_tenant_on};
use uuid::Uuid;

use crate::agent::{AgentAnswer, AgentRequest, AgentRuntime, ChatGuard};
use crate::pubsub::Signal;
use crate::{Error, MessagingService};

/// 保存期間の見張り（approval_watch）が、投入されないままのチャットの案内を失敗に変えるまでの時間。
pub(crate) const CHAT_PREPARING_TIMEOUT_MINUTES: i32 = 5;

/// `guard` を、投入と同じトランザクションの接続を受け取る確認として型を合わせる。
fn chat_guard<F>(f: F) -> F
where
    F: for<'c> Fn(&'c mut PgConnection) -> BoxFuture<'c, Result<(), Error>> + Send + Sync,
{
    f
}

impl MessagingService {
    /// 作業をチャットへ移す。
    ///
    /// 1. チャットを作り（依頼はまだ入れない）、承認待ちの見張りの行を「準備中」で残す（実行より先・D11）。
    /// 2. 依頼の投入と一緒に（同じトランザクションで）、文脈の版を確かめて見張りの行を「作業を始めた」にする
    ///    （確かめた後の編集を待たせる・別の接続を持ったまま投入を待たない・D19・D21）。
    /// 3. 投入できなかったら見張りの行を消す。投入の前に止まったら、準備中のまま残った行を見張りが失敗に
    ///    変える（作業を始めたと表示しない・D22）。
    pub(crate) async fn hand_off_to_chat(
        &self,
        ctx: &AuthContext,
        runtime: &Arc<dyn AgentRuntime>,
        channel: Uuid,
        trigger_id: Uuid,
        req: &AgentRequest,
        answer: &AgentAnswer,
    ) -> Result<(), Error> {
        let title = answer
            .create_chat
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| req.question.chars().take(40).collect());
        let thread = runtime.create_chat(ctx, &title).await?;
        let preparing = vec![ContentBlock::Text {
            text: format!("チャット「{title}」を準備しています…"),
        }];
        let reply = self
            .save_reply_for_invoker(
                ctx,
                channel,
                trigger_id,
                "private",
                preparing,
                &[],
                Some((thread, title.as_str())),
                Some(req),
            )
            .await?;
        let started = vec![ContentBlock::Text {
            text: format!(
                "チャット「{title}」を作成して作業を始めました。人の承認が必要になったら、あなたへの DM でお知らせします。"
            ),
        }];
        let gctx = ctx.clone();
        let versions = req.context_versions.clone();
        let guard: Arc<ChatGuard> = Arc::new(chat_guard(move |conn: &mut PgConnection| {
            let gctx = gctx.clone();
            let versions = versions.clone();
            let started = started.clone();
            Box::pin(async move {
                // チャットの投入のトランザクションに、メッセージの表のテナント文脈を足す（RLS）。
                set_tenant_on(&mut *conn, gctx.tenant()).await?;
                if !context_still_valid(conn, &gctx, &versions).await? {
                    return Err(context_changed());
                }
                mark_chat_started(conn, &gctx, reply, &started).await
            })
        }));
        let posted = runtime.post_to_chat(ctx, thread, req, guard).await;
        if posted.is_err() {
            let mut tx = begin_tenant_tx(&self.pool, ctx.tenant()).await?;
            delete_reply(&mut tx, ctx, reply).await?;
            tx.commit().await?;
        }
        self.hub
            .publish(
                ctx.tenant_id(),
                channel,
                Signal::AgentReply {
                    user_id: ctx.principal().id.clone(),
                },
            )
            .await;
        posted
    }
}

/// 見張りの行を「作業を始めた」にする（依頼の投入と同じトランザクションで呼ぶ）。
async fn mark_chat_started(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    reply: Uuid,
    blocks: &[ContentBlock],
) -> Result<(), Error> {
    let done = sqlx::query(
        // 見張りが失敗に変えた行（visibility = 'failed'・チャットを外した）には投入しない。
        "UPDATE channel_agent_reply SET chat_started_at = now(), updated_at = now(), blocks = $4 \
         WHERE tenant_id = $1 AND org = $2 AND id = $3 AND chat_started_at IS NULL \
           AND visibility = 'private' AND chat_thread_id IS NOT NULL",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(reply)
    .bind(sqlx::types::Json(blocks))
    .execute(conn)
    .await?;
    if done.rows_affected() == 0 {
        // 見張りが準備中の行を失敗に変えた・保存期間で消えた。投入しない。
        return Err(Error::Conflict(
            "チャットの準備が取り消されました。もう一度呼んでください",
        ));
    }
    Ok(())
}

/// 文脈が変わったので回答を使わない（[`Error::Conflict`]）。
pub(crate) fn context_changed() -> Error {
    Error::Conflict(
        "回答を作っている間に元の発言が編集・削除されたため、回答を破棄しました。もう一度呼んでください",
    )
}

/// 文脈に使った発言が、読んだ時の版のままか（編集・削除・期限切れがない）。
///
/// 行を `FOR SHARE` で読むので、確かめたトランザクションが終わるまで編集・削除・期限切れ（いずれも
/// 行の `UPDATE`）を待たせる。回答の保存・チャットへの投入は同じトランザクションの中で行う
/// （確かめた後に確定した編集を、古い文脈のまま保存しない）。行は保存期間の処理（`retention`）と同じ
/// `(created_at, id)` の順にロックする（逆の順で互いを待たない）。
pub(crate) async fn context_still_valid(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    versions: &[(Uuid, Option<DateTime<Utc>>)],
) -> Result<bool, Error> {
    lock_context(conn, ctx, versions, None).await
}

/// [`context_still_valid`] の、スレッドの親を更新する保存（公開返信）用。親と文脈の行を最初から
/// `FOR UPDATE` で取る（共有ロックから返信の `UPDATE` へ上げると、同じスレッドの並行の返信どうしが
/// デッドロックする）。順序は同じく `(created_at, id)`。
pub(crate) async fn context_still_valid_for_reply(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    versions: &[(Uuid, Option<DateTime<Utc>>)],
    parent: Uuid,
) -> Result<bool, Error> {
    lock_context(conn, ctx, versions, Some(parent)).await
}

async fn lock_context(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    versions: &[(Uuid, Option<DateTime<Utc>>)],
    parent: Option<Uuid>,
) -> Result<bool, Error> {
    /// 発言の id・編集の時刻・削除か期限切れか。
    type Version = (Uuid, Option<DateTime<Utc>>, bool);
    let mut ids: Vec<Uuid> = versions.iter().map(|(id, _)| *id).collect();
    ids.extend(parent);
    let sql = if parent.is_some() {
        "SELECT id, edited_at, (deleted_at IS NOT NULL OR expired_at IS NOT NULL) FROM channel_message \
         WHERE tenant_id = $1 AND org = $2 AND id = ANY($3) ORDER BY created_at, id FOR UPDATE"
    } else {
        "SELECT id, edited_at, (deleted_at IS NOT NULL OR expired_at IS NOT NULL) FROM channel_message \
         WHERE tenant_id = $1 AND org = $2 AND id = ANY($3) ORDER BY created_at, id FOR SHARE"
    };
    let now: Vec<Version> = sqlx::query_as(sql)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ids)
        .fetch_all(conn)
        .await?;
    let now: std::collections::HashMap<Uuid, (Option<DateTime<Utc>>, bool)> = now
        .into_iter()
        .map(|(id, e, gone)| (id, (e, gone)))
        .collect();
    Ok(versions
        .iter()
        .all(|(id, edited)| now.get(id).is_some_and(|(e, gone)| !gone && e == edited)))
}

/// 回答を公開する前に、起動した発言とスレッドの親の行を `(created_at, id)` の順に `FOR UPDATE` で取る
/// （保存期間の処理と同じ順・親への返信の `UPDATE` も先に取っておく）。回答が無ければ何もしない
/// （呼び出し側が回答を読み直して NotFound にする）。
pub(crate) async fn lock_reply_messages(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    reply: Uuid,
) -> Result<(), Error> {
    let ids: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT m.id, m.parent_id FROM channel_agent_reply r \
         JOIN channel_message m ON m.tenant_id = $1 AND m.org = $2 AND m.id = r.trigger_message_id \
         WHERE r.tenant_id = $1 AND r.org = $2 AND r.id = $3",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(reply)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((trigger, parent)) = ids else {
        return Ok(());
    };
    let mut lock = vec![trigger];
    lock.extend(parent);
    sqlx::query(
        "SELECT id FROM channel_message WHERE tenant_id = $1 AND org = $2 AND id = ANY($3) \
         ORDER BY created_at, id FOR UPDATE",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(&lock)
    .execute(conn)
    .await?;
    Ok(())
}

/// 本人だけの回答の行を消す（チャットへの投入をやめたとき）。
pub(crate) async fn delete_reply(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    id: Uuid,
) -> Result<(), Error> {
    sqlx::query("DELETE FROM channel_agent_reply WHERE tenant_id = $1 AND org = $2 AND id = $3")
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_reply(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    channel: Uuid,
    trigger: Uuid,
    visibility: &str,
    blocks: &[ContentBlock],
    sources: &[Uuid],
    chat: Option<(Uuid, &str)>,
    posted: Option<Uuid>,
) -> Result<Uuid, Error> {
    // 起動した発言が保存期間で消されていないことを、消す側（retention の FOR UPDATE）と競合する
    // 共有ロックで確かめる。回答を作っている間に期限切れになった発言へ、回答を残さない。
    let live: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM channel_message WHERE tenant_id = $1 AND org = $2 AND id = $3 \
           AND expired_at IS NULL FOR SHARE",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(trigger)
    .fetch_optional(&mut *conn)
    .await?;
    if live.is_none() {
        return Err(Error::NotFound);
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO channel_agent_reply (tenant_id, org, id, channel_id, trigger_message_id, invoked_by, \
            visibility, blocks, sources, chat_thread_id, posted_message_id, chat_title) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(id)
    .bind(channel)
    .bind(trigger)
    .bind(&ctx.principal().id)
    .bind(visibility)
    .bind(sqlx::types::Json(blocks))
    .bind(sqlx::types::Json(sources))
    .bind(chat.map(|(id, _)| id))
    .bind(posted)
    .bind(chat.map(|(_, title)| title))
    .execute(conn)
    .await?;
    Ok(id)
}
