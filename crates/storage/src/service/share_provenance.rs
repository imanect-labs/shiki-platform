//! 直接の共有が、ドライブの共有（[`super::StorageService::share_node`]）として続いているかを確かめる。
//!
//! 同じ相手・同じ権限のタプルは 1 本なので、タプルだけでは誰が付けたか分からない。会話の共有（chat）は、自分が付けた分を
//! 外す前にここで確かめ、ドライブで明示的に付けた分を残す。
//!
//! 判定は監査で行う。写し（`node_direct_share`）は表示用なので使わない（`sharing.rs` の補償と同じ）。監査が保持期間で
//! 消えていれば「続いていない」になる（権限が多く残る側に倒さない）。

use authz::AuthContext;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::audit::AuditAction;
use crate::error::StorageError;
use crate::model::{ShareRole, ShareTarget};

/// ノードの共有の付け外しを、この Tx が終わるまで待たせる（[`super::share_lease::ShareLease`] と同じキー）。
///
/// フォルダのタプルを `StorageService` の外で変える処理（chat）が使う。
pub async fn lock_node_shares(conn: &mut PgConnection, node_id: Uuid) -> Result<(), StorageError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('node_share:' || $1, 0))")
        .bind(node_id.to_string())
        .execute(conn)
        .await?;
    Ok(())
}

/// いま確定している、変更の監査の最後の id。後から付いた共有を見分ける目印にする。[`lock_node_shares`] の中で呼ぶ。
pub async fn share_audit_mark(
    conn: &mut PgConnection,
    ctx: &AuthContext,
) -> Result<i64, StorageError> {
    let last: Option<i64> = sqlx::query_scalar(
        "SELECT max(id) FROM audit_log WHERE tenant_id = $1 AND org = $2 AND chained",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .fetch_one(conn)
    .await?;
    Ok(last.unwrap_or(0))
}

/// フォルダの直接の共有が、ドライブで最後に付けられたまま解除されていなければ、その監査の id を返す。
/// [`lock_node_shares`] の中で呼ぶ。
pub async fn explicit_folder_share(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    folder_id: Uuid,
    target: &ShareTarget,
    role: ShareRole,
) -> Result<Option<i64>, StorageError> {
    let last: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, action FROM audit_log \
         WHERE tenant_id = $1 AND org = $2 AND object_type = 'folder' AND object_id = $3 \
           AND action IN ($4, $5) AND decision = 'allow' \
           AND metadata -> 'target' = $6 AND metadata -> 'role' = $7 \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(folder_id.to_string())
    .bind(AuditAction::NodeShare.as_str())
    .bind(AuditAction::NodeUnshare.as_str())
    .bind(json!(target))
    .bind(json!(role))
    .fetch_optional(conn)
    .await?;
    Ok(last
        .filter(|(_, action)| action == AuditAction::NodeShare.as_str())
        .map(|(id, _)| id))
}
