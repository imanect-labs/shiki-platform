//! ワークフローの Webhook の受け口（発行・鍵と URL の作り直し・一覧・最近の受信・engine.md §5.7.2・§5.7.8）。
//!
//! どれもワークフローの **editor 以上**（viewer 以下は存在を明かさない 404）。鍵を見せるのは発行と鍵の作り直しの
//! 応答の 1 回だけで、一覧には URL だけを返す（URL だけでは起動できない）。受け口の行の読み書きは
//! [`workflow_engine::webhook::WebhookStore`] に閉じる（テナントの文脈の Tx・行に縛った暗号）。

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use storage::audit::{AuditAction, AuditEntry, Decision};
use utoipa::ToSchema;
use uuid::Uuid;
use workflow_engine::webhook::{WebhookError, WebhookStore};

use super::registration::require_editor;
use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

/// 受け口 1 つ（鍵は含めない）。
#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookSummary {
    pub webhook_id: Uuid,
    /// 送り手に設定する URL（`<hooks_base_url>/w/<token>`）。
    pub url: String,
    pub created_at: DateTime<Utc>,
    /// 鍵か URL を最後に作り直した時刻。
    pub rotated_at: Option<DateTime<Utc>>,
    /// 前の鍵を受け付ける期限（鍵の作り直しの猶予中だけ）。
    pub prev_secret_expires_at: Option<DateTime<Utc>>,
}

/// ワークフローの受け口の一覧と、発行できるか。
#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookListResponse {
    /// この環境が Webhook を受けるか（デプロイの設定 `gateway.hooks_port`）。偽なら発行できない。
    pub available: bool,
    /// テナントの管理者が Webhook を許可しているか（停止スイッチ）。偽なら発行と作り直しができない。
    pub tenant_enabled: bool,
    pub webhooks: Vec<WebhookSummary>,
}

/// 発行の結果（鍵を見せるのはこの 1 回だけ）。
#[derive(Debug, Serialize, ToSchema)]
pub struct IssuedWebhookResponse {
    pub webhook_id: Uuid,
    pub url: String,
    /// 署名の鍵（`whsec_…`）。HMAC の鍵はこの文字列の UTF-8 のバイト列そのもの。
    pub secret: String,
}

/// 鍵の作り直しの指定。
#[derive(Debug, Deserialize, ToSchema)]
pub struct RotateSecretRequest {
    /// 前の鍵をすぐに無効にする（漏れたとき）。偽なら前の鍵も 24 時間受け付ける。
    #[serde(default)]
    pub revoke_previous: bool,
}

/// 鍵の作り直しの結果（新しい鍵を見せるのはこの 1 回だけ）。
#[derive(Debug, Serialize, ToSchema)]
pub struct RotatedSecretResponse {
    pub secret: String,
}

/// URL の作り直しの結果。
#[derive(Debug, Serialize, ToSchema)]
pub struct RotatedUrlResponse {
    pub url: String,
}

/// 最近の受信 1 件（本文は出さない）。
#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookDeliveryItem {
    pub delivery_id: Uuid,
    pub received_at: DateTime<Utc>,
    pub body_bytes: i32,
    /// `filtered`（filter に合わず起動しない）か、発火の結果（`pending`・`fired`・`skipped` など）。
    pub outcome: String,
}

/// 最近の受信（新しい順・直近 50 件）。
#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookDeliveriesResponse {
    pub deliveries: Vec<WebhookDeliveryItem>,
}

/// 受け口の base URL（受けない構成なら `None`）。
fn hooks_base(state: &AppState) -> Option<&str> {
    state.config.gateway.hooks_port?;
    state
        .config
        .gateway
        .hooks_base_url
        .as_deref()
        .map(|b| b.trim_end_matches('/'))
}

fn url_of(base: &str, token: &str) -> String {
    format!("{base}/w/{token}")
}

/// 受け口を扱える構成か（受けない構成では発行も作り直しもしない・409 `webhook_unavailable`）。
fn store_and_base(state: &AppState) -> Result<(&WebhookStore, &str), ApiError> {
    match (state.webhooks.as_deref(), hooks_base(state)) {
        (Some(store), Some(base)) => Ok((store, base)),
        _ => Err(ApiError::ConflictJson(json!({
            "code": "webhook_unavailable",
            "message": "この環境では Webhook を受けられません",
        }))),
    }
}

fn map_err(e: WebhookError) -> ApiError {
    match e {
        WebhookError::Disabled => ApiError::ConflictJson(json!({
            "code": "webhook_disabled",
            "message": "このテナントでは Webhook が許可されていません",
        })),
        WebhookError::NotFound => ApiError::NotFound,
        WebhookError::Crypto(e) => ApiError::Internal(format!("webhook crypto: {e}")),
        WebhookError::Internal(m) => ApiError::Internal(m),
    }
}

/// 操作の監査（鍵と URL の平文は載せない）。失敗しても結果は変えず、欠落をログに残す。
async fn audit(
    state: &AppState,
    ctx: &authz::AuthContext,
    trace: Option<&str>,
    action: AuditAction,
    workflow_id: Uuid,
    webhook_id: Uuid,
    extra: serde_json::Value,
) {
    let object_id = webhook_id.to_string();
    let mut metadata = json!({ "workflow_id": workflow_id });
    if let (Some(m), serde_json::Value::Object(e)) = (metadata.as_object_mut(), extra) {
        m.extend(e);
    }
    let entry = AuditEntry {
        action,
        object_type: "workflow_webhook",
        object_id: &object_id,
        decision: Decision::Allow,
        trace_id: trace,
        metadata,
    };
    if let Err(e) = state.audit.record(ctx, entry).await {
        tracing::warn!(error = %e, action = ?action, "Webhook の操作の監査を書けない");
    }
}

/// Webhook のトリガを持つ版の有効化を止める理由（材料を引いて
/// [`workflow_engine::webhook::webhook_enable_blockers`] に照らす・engine.md §5.7.1・§5.7.2）。
pub(super) async fn webhook_blockers(
    state: &AppState,
    ctx: &authz::AuthContext,
    workflow_id: Uuid,
    ir: &workflow_engine::WorkflowIr,
) -> Result<Vec<workflow_engine::ValidationError>, ApiError> {
    use workflow_engine::webhook::{webhook_enable_blockers, WebhookReadiness};
    let referenced = workflow_engine::referenced_webhooks(ir);
    if referenced.is_empty() {
        return Ok(Vec::new());
    }
    let readiness = match (state.webhooks.as_deref(), hooks_base(state)) {
        (Some(store), Some(_)) => {
            if store.tenant_enabled(ctx.tenant()).await.map_err(map_err)? {
                WebhookReadiness::Ready(
                    store
                        .ids_of_workflow(ctx.tenant(), ctx.org(), workflow_id)
                        .await
                        .map_err(map_err)?,
                )
            } else {
                WebhookReadiness::Disabled
            }
        }
        _ => WebhookReadiness::Unavailable,
    };
    Ok(webhook_enable_blockers(&referenced, &readiness))
}

/// ワークフローの受け口の一覧（URL つき・鍵は返さない）。
#[utoipa::path(
    get,
    path = "/workflows/{id}/webhooks",
    params(("id" = Uuid, Path, description = "ワークフロー id")),
    responses(
        (status = 200, description = "受け口の一覧", body = WebhookListResponse),
        (status = 404, description = "ワークフローが無い・editor でない"),
    ),
    tag = "workflows",
    security(("session" = [])),
)]
pub async fn list_webhooks(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    Path(id): Path<Uuid>,
) -> Result<Json<WebhookListResponse>, ApiError> {
    require_editor(&state, &ctx, id).await?;
    let Some(store) = state.webhooks.as_deref() else {
        return Ok(Json(WebhookListResponse {
            available: false,
            tenant_enabled: false,
            webhooks: Vec::new(),
        }));
    };
    let base = hooks_base(&state);
    let tenant_enabled = store.tenant_enabled(ctx.tenant()).await.map_err(map_err)?;
    let webhooks = match base {
        Some(base) => store
            .list(ctx.tenant(), ctx.org(), id)
            .await
            .map_err(map_err)?
            .into_iter()
            .map(|w| WebhookSummary {
                webhook_id: w.webhook_id,
                url: url_of(base, &w.token),
                created_at: w.created_at,
                rotated_at: w.rotated_at,
                prev_secret_expires_at: w.prev_secret_expires_at,
            })
            .collect(),
        None => Vec::new(),
    };
    Ok(Json(WebhookListResponse {
        available: base.is_some(),
        tenant_enabled,
        webhooks,
    }))
}

/// 受け口を発行する（URL と鍵を返す。鍵を見せるのはこの 1 回だけ）。
#[utoipa::path(
    post,
    path = "/workflows/{id}/webhooks",
    params(("id" = Uuid, Path, description = "ワークフロー id")),
    responses(
        (status = 201, description = "発行した", body = IssuedWebhookResponse),
        (status = 404, description = "ワークフローが無い・editor でない"),
        (status = 409, description = "テナントが許可していない（webhook_disabled）・この環境では受けない（webhook_unavailable）"),
    ),
    tag = "workflows",
    security(("session" = [])),
)]
pub async fn issue_webhook(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<IssuedWebhookResponse>), ApiError> {
    require_editor(&state, &ctx, id).await?;
    let (store, base) = store_and_base(&state)?;
    let issued = store
        .issue(ctx.tenant(), ctx.org(), id, &ctx.principal().id)
        .await
        .map_err(map_err)?;
    audit(
        &state,
        &ctx,
        trace.as_deref(),
        AuditAction::WorkflowWebhookIssue,
        id,
        issued.webhook_id,
        json!({}),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(IssuedWebhookResponse {
            webhook_id: issued.webhook_id,
            url: url_of(base, &issued.token),
            secret: issued.secret,
        }),
    ))
}

/// 署名の鍵を作り直す（新しい鍵を返す。前の鍵は 24 時間か、`revoke_previous` ならすぐに無効）。
#[utoipa::path(
    post,
    path = "/workflows/{id}/webhooks/{webhook_id}/rotate-secret",
    params(
        ("id" = Uuid, Path, description = "ワークフロー id"),
        ("webhook_id" = Uuid, Path, description = "受け口 id"),
    ),
    request_body = RotateSecretRequest,
    responses(
        (status = 200, description = "作り直した", body = RotatedSecretResponse),
        (status = 404, description = "受け口が無い・editor でない"),
        (status = 409, description = "テナントが許可していない・この環境では受けない"),
    ),
    tag = "workflows",
    security(("session" = [])),
)]
pub async fn rotate_webhook_secret(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path((id, webhook_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<RotateSecretRequest>,
) -> Result<Json<RotatedSecretResponse>, ApiError> {
    require_editor(&state, &ctx, id).await?;
    let (store, _) = store_and_base(&state)?;
    let secret = store
        .rotate_secret(ctx.tenant(), ctx.org(), id, webhook_id, req.revoke_previous)
        .await
        .map_err(map_err)?;
    audit(
        &state,
        &ctx,
        trace.as_deref(),
        AuditAction::WorkflowWebhookRotateSecret,
        id,
        webhook_id,
        json!({ "revoke_previous": req.revoke_previous }),
    )
    .await;
    Ok(Json(RotatedSecretResponse { secret }))
}

/// URL を作り直す（前の URL はすぐに引けなくなる・鍵はそのまま）。
#[utoipa::path(
    post,
    path = "/workflows/{id}/webhooks/{webhook_id}/rotate-url",
    params(
        ("id" = Uuid, Path, description = "ワークフロー id"),
        ("webhook_id" = Uuid, Path, description = "受け口 id"),
    ),
    responses(
        (status = 200, description = "作り直した", body = RotatedUrlResponse),
        (status = 404, description = "受け口が無い・editor でない"),
        (status = 409, description = "テナントが許可していない・この環境では受けない"),
    ),
    tag = "workflows",
    security(("session" = [])),
)]
pub async fn rotate_webhook_url(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path((id, webhook_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<RotatedUrlResponse>, ApiError> {
    require_editor(&state, &ctx, id).await?;
    let (store, base) = store_and_base(&state)?;
    let token = store
        .rotate_url(ctx.tenant(), ctx.org(), id, webhook_id)
        .await
        .map_err(map_err)?;
    audit(
        &state,
        &ctx,
        trace.as_deref(),
        AuditAction::WorkflowWebhookRotateUrl,
        id,
        webhook_id,
        json!({}),
    )
    .await;
    Ok(Json(RotatedUrlResponse {
        url: url_of(base, &token),
    }))
}

/// 最近の受信（直近 50 件・時刻・結果・大きさ。本文は出さない）。
#[utoipa::path(
    get,
    path = "/workflows/{id}/webhooks/{webhook_id}/deliveries",
    params(
        ("id" = Uuid, Path, description = "ワークフロー id"),
        ("webhook_id" = Uuid, Path, description = "受け口 id"),
    ),
    responses(
        (status = 200, description = "最近の受信", body = WebhookDeliveriesResponse),
        (status = 404, description = "受け口が無い・editor でない"),
    ),
    tag = "workflows",
    security(("session" = [])),
)]
pub async fn list_webhook_deliveries(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    Path((id, webhook_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<WebhookDeliveriesResponse>, ApiError> {
    require_editor(&state, &ctx, id).await?;
    let Some(store) = state.webhooks.as_deref() else {
        return Err(ApiError::NotFound);
    };
    let deliveries = store
        .recent_deliveries(ctx.tenant(), ctx.org(), id, webhook_id)
        .await
        .map_err(map_err)?
        .into_iter()
        .map(|d| WebhookDeliveryItem {
            delivery_id: d.delivery_id,
            received_at: d.received_at,
            body_bytes: d.body_bytes,
            outcome: d.outcome,
        })
        .collect();
    Ok(Json(WebhookDeliveriesResponse { deliveries }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_join_the_base_and_the_token() {
        assert_eq!(
            url_of("https://h.example", "tok"),
            "https://h.example/w/tok"
        );
    }

    #[test]
    fn store_errors_map_to_the_documented_answers() {
        let body = |e: ApiError| match e {
            ApiError::ConflictJson(v) => v["code"].as_str().unwrap_or_default().to_string(),
            ApiError::NotFound => "not_found".into(),
            ApiError::Internal(_) => "internal".into(),
            other => format!("{other:?}"),
        };
        assert_eq!(body(map_err(WebhookError::Disabled)), "webhook_disabled");
        assert_eq!(body(map_err(WebhookError::NotFound)), "not_found");
        assert_eq!(
            body(map_err(WebhookError::Internal("x".into()))),
            "internal"
        );
    }
}
