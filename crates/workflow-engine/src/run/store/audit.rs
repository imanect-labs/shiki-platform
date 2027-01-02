//! 実行（run）の操作を監査に残す（engine.md §6.7）。
//!
//! どれも、状態を変える Tx の中で呼ぶ。載せるのは ID・版・種類・件数だけで、実行の入力やきっかけの内容は載せない。

use authz::AuthContext;
use serde_json::json;
use sqlx::PgConnection;
use storage::audit::{actor_ctx, record_on, AuditAction, AuditEntry, Chain, Decision};
use uuid::Uuid;

use super::gc::{UnauditedPurge, WEBHOOK_DELIVERY_RETENTION_DAYS};
use super::{map_db, RunStoreError};

/// 保持期間の掃除の主体（監査の actor）。
pub(super) const RETENTION_ACTOR: &str = "system:workflow-retention";

#[allow(clippy::needless_pass_by_value)]
fn map_audit(e: storage::StorageError) -> RunStoreError {
    RunStoreError::Internal(format!("audit: {e}"))
}

/// 監査に残す、作った run の素性。
pub(super) struct RunStart<'a> {
    pub tenant_id: &'a str,
    pub org: &'a str,
    pub workflow_id: Uuid,
    pub version: i64,
    pub run_id: Uuid,
    pub trigger_kind: &'a str,
    pub trigger_id: Option<&'a str>,
    pub principal: &'a str,
    pub principal_kind: &'a str,
    pub parent_run_id: Option<Uuid>,
    pub rerun_of: Option<Uuid>,
}

/// run を作ったことを残す。
///
/// 自動実行は数が多いので、チェーンにはつながない（組織ごとのロックで起動を待たせない）。委譲した人は、ワークフローの
/// 主体で動く run だけに付く（利用者の主体で動く run は、本人の権限で動くので委譲が無い）。
pub(super) async fn record_start(
    conn: &mut PgConnection,
    start: &RunStart<'_>,
) -> Result<(), RunStoreError> {
    let delegators: Vec<String> = if start.principal_kind == "workflow" {
        sqlx::query_scalar(
            "SELECT DISTINCT delegator FROM workflow_delegation \
             WHERE tenant_id = $1 AND workflow_id = $2 AND revoked_at IS NULL ORDER BY delegator",
        )
        .bind(start.tenant_id)
        .bind(start.workflow_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(map_db)?
    } else {
        Vec::new()
    };
    let ctx = actor_ctx(start.tenant_id, start.org, start.principal).map_err(map_audit)?;
    record_on(
        conn,
        &ctx,
        AuditEntry {
            action: AuditAction::WorkflowRunStart,
            object_type: "workflow",
            object_id: &start.workflow_id.to_string(),
            decision: Decision::Allow,
            trace_id: Some(&start.run_id.simple().to_string()),
            metadata: json!({
                "run_id": start.run_id,
                "version": start.version,
                "trigger_kind": start.trigger_kind,
                "trigger_id": start.trigger_id,
                "principal": start.principal,
                "principal_kind": start.principal_kind,
                "delegators": delegators,
                "parent_run_id": start.parent_run_id,
                "rerun_of": start.rerun_of,
            }),
        },
        Chain::No,
    )
    .await
    .map_err(map_audit)
}

/// 人が run の状態を変えたこと（取り消し・再開）を残す。`ctx` は操作した人。
pub(super) async fn record_operation(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    action: AuditAction,
    workflow_id: Uuid,
    run_id: Uuid,
    trace_id: Option<&str>,
) -> Result<(), RunStoreError> {
    record_on(
        conn,
        ctx,
        AuditEntry {
            action,
            object_type: "workflow",
            object_id: &workflow_id.to_string(),
            decision: Decision::Allow,
            trace_id,
            metadata: json!({ "run_id": run_id }),
        },
        Chain::Yes,
    )
    .await
    .map_err(map_audit)
}

/// 保持期間の掃除で消した件数を、組織ごとに 1 行残す（`purges` は同じ組織の控え・消したときの保持日数ごと）。
pub(super) async fn record_purge(
    conn: &mut PgConnection,
    tenant_id: &str,
    purges: &[UnauditedPurge],
    truncated: bool,
) -> Result<(), RunStoreError> {
    let Some(first) = purges.first() else {
        return Ok(());
    };
    let sum = |of: fn(&UnauditedPurge) -> i64| purges.iter().map(of).sum::<i64>();
    let org = first.org.as_str();
    let ctx = actor_ctx(tenant_id, org, RETENTION_ACTOR).map_err(map_audit)?;
    record_on(
        conn,
        &ctx,
        AuditEntry {
            action: AuditAction::WorkflowRetentionPurge,
            object_type: "organization",
            object_id: org,
            decision: Decision::Allow,
            trace_id: None,
            metadata: json!({
                "runs": sum(|p| p.runs),
                "journal": sum(|p| p.journal),
                "decision_cache": sum(|p| p.decision_cache),
                "webhook_deliveries": sum(|p| p.webhook_deliveries),
                "by_retention_days": purges,
                "webhook_delivery_retention_days": WEBHOOK_DELIVERY_RETENTION_DAYS,
                "truncated": truncated,
            }),
        },
        Chain::Yes,
    )
    .await
    .map_err(map_audit)
}
