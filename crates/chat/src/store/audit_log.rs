//! 会話の操作ができたことを、変更と同じ Tx で監査に残す。

use authz::AuthContext;
use serde_json::Value;
use sqlx::PgConnection;
use storage::audit::{record_on, AuditAction, AuditEntry, Chain, Decision};
use uuid::Uuid;

use crate::error::ChatError;

/// 1 行残す。`ids` にはメッセージ・run・ワークフローの ID と、操作の種類を表す固定の語だけを入れる（発言の本文や評価の理由は入れない）。
///
/// 会話の操作は数が多いので、チェーンにはつながない（組織ごとのロックで応答を待たせない）。
pub(super) async fn record_done(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    action: AuditAction,
    thread_id: Uuid,
    ids: Value,
    trace_id: Option<&str>,
) -> Result<(), ChatError> {
    record_on(
        conn,
        ctx,
        AuditEntry {
            action,
            object_type: "thread",
            object_id: &thread_id.to_string(),
            decision: Decision::Allow,
            trace_id,
            metadata: ids,
        },
        Chain::No,
    )
    .await
    .map_err(|e| ChatError::Internal(format!("audit: {e}")))
}
