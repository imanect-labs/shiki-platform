//! 書き込みの前のチャンネルの確認（アーカイブとの直列化）。

use authz::AuthContext;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{Error, MessagingService};

impl MessagingService {
    /// チャンネルがアーカイブされていないことを、アーカイブ（`set_archived` の UPDATE）と競合する共有ロックで
    /// 確かめ直す。書き込みと同じトランザクションで、書き込みの直前に呼ぶ（読んだ後・生成を待つ間にアーカイブ
    /// されたチャンネルへ、確定前の書き込みが入り込まない・design §4.14 の読み取り専用）。
    pub(crate) async fn lock_writable(
        conn: &mut PgConnection,
        ctx: &AuthContext,
        channel: Uuid,
    ) -> Result<(), Error> {
        Self::lock_writable_as(conn, ctx, channel, false).await
    }

    /// チャンネルの行そのものを書き換える前の確認。`FOR SHARE` から `UPDATE` へ昇格すると、
    /// 同じチャンネルの並行の更新どうしがデッドロックするので、最初から更新用の行ロックを取る。
    pub(crate) async fn lock_writable_for_update(
        conn: &mut PgConnection,
        ctx: &AuthContext,
        channel: Uuid,
    ) -> Result<(), Error> {
        Self::lock_writable_as(conn, ctx, channel, true).await
    }

    async fn lock_writable_as(
        conn: &mut PgConnection,
        ctx: &AuthContext,
        channel: Uuid,
        for_update: bool,
    ) -> Result<(), Error> {
        let sql = if for_update {
            "SELECT archived_at FROM channel WHERE tenant_id = $1 AND org = $2 AND id = $3 FOR UPDATE"
        } else {
            "SELECT archived_at FROM channel WHERE tenant_id = $1 AND org = $2 AND id = $3 FOR SHARE"
        };
        let archived: Option<Option<DateTime<Utc>>> = sqlx::query_scalar(sql)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(channel)
            .fetch_optional(conn)
            .await?;
        match archived {
            None => Err(Error::NotFound),
            Some(Some(_)) => Err(Error::Forbidden(
                "アーカイブされたチャンネルは読み取り専用です",
            )),
            Some(None) => Ok(()),
        }
    }
}
