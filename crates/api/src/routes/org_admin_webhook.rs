//! テナントの Webhook の停止スイッチ（`/org-admin/workflow-webhook`・組織管理者のみ・engine.md §5.7.1）。
//!
//! 既定はオフ。オフの間は URL の発行と作り直しを 409、Webhook のトリガを持つ版の有効化を 409 `not_ready` で止め、
//! 受信を 404 にする。オンからオフにしても受け口の行と有効化は残し、オンに戻せば同じ URL で受ける。
//! 管理者チェックはルート表のポリシー（`AccessPolicy::OrgAdmin`）が一律に掛ける。変わったときだけ監査に残す。

use axum::{extract::State, routing::get, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;
use storage::audit::{AuditAction, AuditEntry, Decision};
use utoipa::ToSchema;

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    server::{AccessPolicy, RouteDecl},
    state::AppState,
};

pub(crate) fn org_admin_webhook_route_decls() -> Vec<RouteDecl> {
    vec![RouteDecl::new(
        "/org-admin/workflow-webhook",
        &["GET", "PUT"],
        AccessPolicy::OrgAdmin,
        || get(get_workflow_webhook).put(update_workflow_webhook),
    )]
}

/// テナントの Webhook の設定。
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkflowWebhookSettings {
    /// テナントが Webhook を許可しているか（既定 false）。
    pub enabled: bool,
    /// この環境が Webhook を受けるか（デプロイの設定 `gateway.hooks_port`）。偽ならオンにしても受けない。
    pub available: bool,
}

/// 停止スイッチの更新。
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateWorkflowWebhookRequest {
    pub enabled: bool,
}

fn available(state: &AppState) -> bool {
    state.webhooks.is_some() && state.config.gateway.hooks_port.is_some()
}

fn store(state: &AppState) -> Result<&workflow_engine::webhook::WebhookStore, ApiError> {
    state.webhooks.as_deref().ok_or_else(|| {
        ApiError::ConflictJson(json!({
            "code": "webhook_unavailable",
            "message": "この環境では Webhook を受けられません",
        }))
    })
}

/// テナントの Webhook の設定を返す。
#[utoipa::path(
    get,
    path = "/org-admin/workflow-webhook",
    responses(
        (status = 200, description = "設定", body = WorkflowWebhookSettings),
        (status = 403, description = "組織管理者でない"),
    ),
    security(("session" = [])),
)]
pub async fn get_workflow_webhook(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
) -> Result<Json<WorkflowWebhookSettings>, ApiError> {
    let enabled = match state.webhooks.as_deref() {
        Some(s) => s
            .tenant_enabled(ctx.tenant())
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?,
        None => false,
    };
    Ok(Json(WorkflowWebhookSettings {
        enabled,
        available: available(&state),
    }))
}

/// テナントの Webhook を許可する・止める（変わったときだけ監査）。
#[utoipa::path(
    put,
    path = "/org-admin/workflow-webhook",
    request_body = UpdateWorkflowWebhookRequest,
    responses(
        (status = 200, description = "更新後の設定", body = WorkflowWebhookSettings),
        (status = 403, description = "組織管理者でない"),
        (status = 409, description = "この環境では受けない（webhook_unavailable）"),
    ),
    security(("session" = [])),
)]
pub async fn update_workflow_webhook(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Json(req): Json<UpdateWorkflowWebhookRequest>,
) -> Result<Json<WorkflowWebhookSettings>, ApiError> {
    let changed = store(&state)?
        .set_tenant_enabled(ctx.tenant(), req.enabled, &ctx.principal().id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let action = if req.enabled {
        AuditAction::TenantWorkflowWebhookEnable
    } else {
        AuditAction::TenantWorkflowWebhookDisable
    };
    if changed {
        let entry = AuditEntry {
            action,
            object_type: "tenant",
            object_id: ctx.tenant_id(),
            decision: Decision::Allow,
            trace_id: trace.as_deref(),
            metadata: json!({ "enabled": req.enabled }),
        };
        if let Err(e) = state.audit.record(&ctx, entry).await {
            tracing::warn!(error = %e, "Webhook の停止スイッチの監査を書けない");
        }
    } else {
        storage::audit_trail::mark_unchanged(action, "今と同じ設定");
    }
    Ok(Json(WorkflowWebhookSettings {
        enabled: req.enabled,
        available: available(&state),
    }))
}
