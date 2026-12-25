//! エージェントの回答の保存。文脈に使った発言の版の確認と、回答の保存・チャットへの投入を直列化する。

use authz::AuthContext;
use chat::model::ContentBlock;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::Error;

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
/// （確かめた後に確定した編集を、古い文脈のまま保存しない）。
pub(crate) async fn context_still_valid(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    versions: &[(Uuid, Option<DateTime<Utc>>)],
) -> Result<bool, Error> {
    /// 発言の id・編集の時刻・削除か期限切れか。
    type Version = (Uuid, Option<DateTime<Utc>>, bool);
    let ids: Vec<Uuid> = versions.iter().map(|(id, _)| *id).collect();
    let now: Vec<Version> = sqlx::query_as(
        "SELECT id, edited_at, (deleted_at IS NOT NULL OR expired_at IS NOT NULL) FROM channel_message \
         WHERE tenant_id = $1 AND org = $2 AND id = ANY($3) ORDER BY id FOR SHARE",
    )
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
