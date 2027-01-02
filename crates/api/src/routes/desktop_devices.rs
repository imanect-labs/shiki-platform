//! 登録した PC の一覧と失効（本人: `/me/devices`・組織の管理者: `/org-admin/devices`）。
//!
//! `/me/sessions` の端末は Keycloak のログインで、こちらは Shiki Desktop として登録した PC。

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post, put},
    Json,
};
use chrono::{DateTime, Utc};
use device::{Device, DeviceState, ListState, RevokeReason};
use serde::{Deserialize, Serialize};
use serde_json::json;
use storage::audit::{AuditAction, AuditEntry, Decision};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    config::Tenancy,
    device::{audit, audit_revoked, DeviceRuntime},
    error::ApiError,
    extract::{group_layout, org_of_groups, AuthContextExt, SessionAccessToken, TraceIdExt},
    keycloak_account::KeycloakAccount,
    keycloak_admin::KeycloakAdmin,
    server::{AccessPolicy, RouteDecl},
    state::AppState,
};

/// 本人の一覧に出す、失効した PC の数の上限。
const REVOKED_LIMIT: i64 = 20;
/// 本人の一覧に出す、登録中の PC の数の上限（台数の上限を後から下げても全部出せる大きさ）。
const REGISTERED_LIMIT: i64 = 200;
/// 組織の一覧の 1 ページ。
const PAGE: usize = 50;

pub(crate) fn desktop_device_route_decls() -> Vec<RouteDecl> {
    use AccessPolicy::{OrgAdmin, Session};
    let r = RouteDecl::new;
    vec![
        r("/me/devices", &["GET"], Session, || get(list_my_devices)),
        r("/me/devices/{id}/revoke", &["POST"], Session, || {
            post(revoke_my_device)
        }),
        r("/org-admin/devices", &["GET"], OrgAdmin, || {
            get(list_org_devices)
        }),
        r("/org-admin/devices/policy", &["GET"], OrgAdmin, || {
            get(get_device_policy)
        }),
        r("/org-admin/devices/policy", &["PUT"], OrgAdmin, || {
            put(update_device_policy)
        }),
        r(
            "/org-admin/devices/{id}/revoke",
            &["POST"],
            OrgAdmin,
            || post(revoke_org_device),
        ),
    ]
}

/// 登録した PC の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DesktopDeviceState {
    /// 使える。
    Active,
    /// 登録は残っているが、もう一度ログインするまで使えない。
    LoginRequired,
    /// 外した。
    Revoked,
}

/// 登録した PC。
#[derive(Debug, Serialize, ToSchema)]
pub struct DesktopDevice {
    pub id: Uuid,
    /// 持ち主の利用者の id。
    pub user_id: String,
    pub name: String,
    /// `windows` か `macos`。
    pub platform: String,
    pub os_version: String,
    pub app_version: String,
    pub state: DesktopDeviceState,
    pub registered_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

/// 自分の PC の一覧。
#[derive(Debug, Serialize, ToSchema)]
pub struct MyDevicesResponse {
    /// この環境で PC を登録できるか。偽なら画面に出さない。
    pub available: bool,
    pub devices: Vec<DesktopDevice>,
    /// 最近外した PC。
    pub revoked: Vec<DesktopDevice>,
}

/// 組織の PC の一覧の 1 ページ。
#[derive(Debug, Serialize, ToSchema)]
pub struct OrgDevicesResponse {
    pub devices: Vec<DesktopDevice>,
    /// 続きがあれば、次の要求の `cursor`。
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct OrgDevicesQuery {
    /// 外した PC を見る（既定は登録中の PC）。
    #[serde(default)]
    pub revoked: bool,
    pub cursor: Option<String>,
}

/// PC を外す。
#[derive(Debug, Deserialize, ToSchema)]
pub struct RevokeDeviceRequest {
    /// 持ち主の、ブラウザも含めた全部のログインも切る（PC をなくしたとき）。
    #[serde(default)]
    pub sign_out_everywhere: bool,
}

/// PC の登録の組織の設定。
#[derive(Debug, Serialize, ToSchema)]
pub struct DevicePolicy {
    /// この環境で PC を登録できるか（デプロイの設定）。
    pub available: bool,
    /// 組織のメンバーが、自分の PC を登録できるか。
    pub registration_allowed: bool,
}

/// PC の登録の組織の設定の更新。
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateDevicePolicyRequest {
    pub registration_allowed: bool,
}

fn view(runtime: &DeviceRuntime, d: Device) -> DesktopDevice {
    DesktopDevice {
        state: match runtime.ledger.state_of(&d) {
            DeviceState::Active => DesktopDeviceState::Active,
            DeviceState::LoginRequired => DesktopDeviceState::LoginRequired,
            DeviceState::Revoked => DesktopDeviceState::Revoked,
        },
        id: d.id,
        user_id: d.principal.id,
        name: d.name,
        platform: d.platform.as_str().into(),
        os_version: d.os_version,
        app_version: d.app_version,
        registered_at: d.registered_at,
        last_used_at: d.last_used_at,
        revoked_at: d.revoked_at,
    }
}

/// 自分の登録した PC の一覧。
#[utoipa::path(
    get,
    path = "/me/devices",
    responses(
        (status = 200, description = "登録した PC", body = MyDevicesResponse),
        (status = 401, description = "未認証"),
    ),
    security(("session" = [])),
)]
pub async fn list_my_devices(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
) -> Result<Json<MyDevicesResponse>, ApiError> {
    let Some(runtime) = state.devices.as_deref() else {
        return Ok(Json(MyDevicesResponse {
            available: false,
            devices: vec![],
            revoked: vec![],
        }));
    };
    let user = &ctx.principal().id;
    let list = async |listed, limit| {
        let rows = runtime
            .ledger
            .list_for_user(ctx.tenant(), user, listed, limit)
            .await?;
        Ok::<Vec<_>, ApiError>(rows.into_iter().map(|d| view(runtime, d)).collect())
    };
    Ok(Json(MyDevicesResponse {
        available: true,
        devices: list(ListState::Registered, REGISTERED_LIMIT).await?,
        revoked: list(ListState::Revoked, REVOKED_LIMIT).await?,
    }))
}

/// 自分の PC を外す。次の要求から使えなくなり、その PC の Web のログインも切れる。
#[utoipa::path(
    post,
    path = "/me/devices/{id}/revoke",
    params(("id" = Uuid, Path, description = "PC の id")),
    request_body = RevokeDeviceRequest,
    responses(
        (status = 204, description = "外した"),
        (status = 401, description = "未認証"),
        (status = 404, description = "自分の登録中の PC ではない"),
        (status = 503, description = "PC は外したが、全部のログインを切れなかった（同じ要求でやり直せる）"),
    ),
    security(("session" = [])),
)]
pub async fn revoke_my_device(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    SessionAccessToken(token): SessionAccessToken,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Json(req): Json<RevokeDeviceRequest>,
) -> Result<StatusCode, ApiError> {
    let runtime = state.devices.as_deref().ok_or(ApiError::NotFound)?;
    let device = runtime.ledger.device(ctx.tenant(), id).await?;
    let device = device
        .filter(|d| d.principal.id == ctx.principal().id)
        .ok_or(ApiError::NotFound)?;
    let revoked = runtime
        .ledger
        .revoke_own(ctx.tenant(), &ctx.principal().id, id)
        .await?;
    match revoked {
        Some(d) => audit_revoked(&state, &ctx, &[d], RevokeReason::User, trace.as_deref()).await,
        // もう外れている。全部のログインを切る方だけが前に失敗したときは、やり直せるようにする。
        None if req.sign_out_everywhere => {}
        None => return Err(ApiError::NotFound),
    }
    if req.sign_out_everywhere {
        sign_out_everywhere(&state, runtime, &ctx, &device, Some(&token), &trace).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 組織の PC の一覧（新しい順）。
#[utoipa::path(
    get,
    path = "/org-admin/devices",
    params(OrgDevicesQuery),
    responses(
        (status = 200, description = "組織の PC", body = OrgDevicesResponse),
        (status = 400, description = "cursor が正しくない"),
        (status = 403, description = "組織管理者でない"),
        (status = 404, description = "この環境では PC を登録できない"),
    ),
    security(("session" = [])),
)]
pub async fn list_org_devices(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    Query(query): Query<OrgDevicesQuery>,
) -> Result<Json<OrgDevicesResponse>, ApiError> {
    let runtime = state.devices.as_deref().ok_or(ApiError::NotFound)?;
    let after = match &query.cursor {
        Some(c) => Some(
            parse_cursor(c)
                .ok_or_else(|| ApiError::invalid_input("続きの位置が正しくありません"))?,
        ),
        None => None,
    };
    let listed = if query.revoked {
        ListState::Revoked
    } else {
        ListState::Registered
    };
    let page = runtime
        .ledger
        .list_for_org(ctx.tenant(), ctx.org(), listed, after, PAGE)
        .await?;
    Ok(Json(OrgDevicesResponse {
        devices: page.devices.into_iter().map(|d| view(runtime, d)).collect(),
        next_cursor: page
            .next
            .map(|(at, id)| format!("{}_{id}", at.timestamp_micros())),
    }))
}

/// 一覧の続きの位置（登録の時刻と id）。値を変えても、組織の外の行は見えない。
fn parse_cursor(cursor: &str) -> Option<(DateTime<Utc>, Uuid)> {
    let (at, id) = cursor.split_once('_')?;
    Some((
        DateTime::from_timestamp_micros(at.parse().ok()?)?,
        id.parse().ok()?,
    ))
}

/// 組織の PC を外す。
#[utoipa::path(
    post,
    path = "/org-admin/devices/{id}/revoke",
    params(("id" = Uuid, Path, description = "PC の id")),
    request_body = RevokeDeviceRequest,
    responses(
        (status = 204, description = "外した"),
        (status = 403, description = "組織管理者でない。または、全部のログインを切ろうとした人が今は組織にいない（`owner_left_organization`）か、所属を確かめられない（`membership_unverifiable`）"),
        (status = 404, description = "組織の登録中の PC ではない"),
        (status = 503, description = "PC は外したが、全部のログインを切れなかった（同じ要求でやり直せる）"),
    ),
    security(("session" = [])),
)]
pub async fn revoke_org_device(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Json(req): Json<RevokeDeviceRequest>,
) -> Result<StatusCode, ApiError> {
    let runtime = state.devices.as_deref().ok_or(ApiError::NotFound)?;
    let device = runtime.ledger.device(ctx.tenant(), id).await?;
    let device = device
        .filter(|d| d.org == ctx.org())
        .ok_or(ApiError::NotFound)?;
    // PC は登録した組織の管理者が外せるが、全部のログインは今の所属先にも効くので、今この組織にいる人に限る。
    // やり直し（PC はもう外れている）でも、毎回確かめる。断るときは PC も外さない。
    if req.sign_out_everywhere {
        let allowed = require_current_member(&state, &ctx, &device.principal.id).await;
        if let Err(e) = allowed {
            let reason = match &e {
                ApiError::ForbiddenJson(body) => body["code"].as_str().unwrap_or("forbidden"),
                _ => "unavailable",
            };
            let detail = json!({ "owner": device.principal.id, "reason": reason });
            audit_sign_out(&state, &ctx, &device, Decision::Deny, detail, &trace).await;
            return Err(e);
        }
    }
    let revoked = runtime
        .ledger
        .revoke_in_org(ctx.tenant(), ctx.org(), id, &ctx.principal().id)
        .await?;
    match revoked {
        Some(d) => audit_revoked(&state, &ctx, &[d], RevokeReason::Admin, trace.as_deref()).await,
        // もう外れている。全部のログインを切る方だけが前に失敗したときは、やり直せるようにする。
        None if req.sign_out_everywhere => {}
        None => return Err(ApiError::NotFound),
    }
    if req.sign_out_everywhere {
        sign_out_everywhere(&state, runtime, &ctx, &device, None, &trace).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 利用者が今、管理者（`ctx`）の組織にいなければ断る。
///
/// 組織の member（OpenFGA）と、Keycloak の今の所属の両方で確かめる（OpenFGA の側は、移った人の次のログインか定期の
/// 照合まで古いことがある）。provisioner の設定が無く、Keycloak に聞けない環境では、確かめられないので断る。
async fn require_current_member(
    state: &AppState,
    ctx: &authz::AuthContext,
    user_id: &str,
) -> Result<(), ApiError> {
    let refused = |code: &str, message: &str| {
        Err(ApiError::ForbiddenJson(json!({
            "status": 403,
            "title": "Forbidden",
            "code": code,
            "message": message,
        })))
    };
    let Ok(admin) = KeycloakAdmin::from_config(&state.http, &state.config.auth) else {
        return refused(
            "membership_unverifiable",
            "この環境では、管理者は全部のログインを切れません。PC だけを外してください",
        );
    };
    if is_current_member(state, ctx, &admin, user_id).await? {
        return Ok(());
    }
    refused(
        "owner_left_organization",
        "この人は今この組織にいないので、全部のログインは切れません。PC だけを外してください",
    )
}

async fn is_current_member(
    state: &AppState,
    ctx: &authz::AuthContext,
    admin: &KeycloakAdmin<'_>,
    user_id: &str,
) -> Result<bool, ApiError> {
    let member = state
        .authz
        .check(
            &ctx.ns().user(user_id),
            authz::Relation::Member,
            &ctx.ns().organization(ctx.org()),
            authz::Consistency::HigherConsistency,
        )
        .await?;
    if !member {
        return Ok(false);
    }
    let auth = &state.config.auth;
    let failed = |e| ApiError::ServiceUnavailable(format!("Keycloak の所属の確かめ: {e}"));
    let mut session = admin.session().await.map_err(failed)?;
    let Some(groups) = session.user_group_paths(user_id).await.map_err(failed)? else {
        return Ok(false);
    };
    let tenant = ctx.tenant().as_str();
    if org_of_groups(&groups, tenant, group_layout(auth)) != ctx.org() {
        return Ok(false);
    }
    if matches!(auth.tenancy, Tenancy::Single) {
        return Ok(true);
    }
    let attribute = session
        .user_attribute(user_id, "tenant")
        .await
        .map_err(failed)?;
    Ok(attribute.is_some_and(|t| t.first().is_some_and(|t| t == tenant)))
}

/// 利用者の、ブラウザも含めた全部のログインを切る。ほかの PC は、登録は残るが、もう一度ログインが要る。
///
/// Shiki のセッションだけを消しても、Keycloak のログインが残っていればパスワードなしで入り直せるので、先にそちらを
/// 終える。失敗したら何も消さずに失敗を返す（やり直せる）。
/// 成功も失敗も、やり直しも、毎回監査に残す。
async fn sign_out_everywhere(
    state: &AppState,
    runtime: &DeviceRuntime,
    ctx: &authz::AuthContext,
    device: &Device,
    own_token: Option<&str>,
    trace: &TraceIdExt,
) -> Result<(), ApiError> {
    let done = end_all_logins(state, runtime, device, own_token).await;
    let outcome = if done.is_ok() { "done" } else { "failed" };
    let detail = json!({ "owner": device.principal.id, "outcome": outcome });
    audit_sign_out(state, ctx, device, Decision::Allow, detail, trace).await;
    done
}

/// 全部のログインを切る操作を監査に残す。`ctx` は行った人で、端末を登録した組織に残す（失効と同じ）。
async fn audit_sign_out(
    state: &AppState,
    ctx: &authz::AuthContext,
    device: &Device,
    decision: Decision,
    detail: serde_json::Value,
    trace: &TraceIdExt,
) {
    let (who, org) = (ctx.principal().clone(), device.org.clone());
    let ctx = authz::AuthContext::new(who, org, device.tenant.clone());
    let (action, id) = (AuditAction::DeviceSignOutAll, device.id.to_string());
    audit(state, &ctx, action, &id, decision, trace.as_deref(), detail).await;
}

async fn end_all_logins(
    state: &AppState,
    runtime: &DeviceRuntime,
    device: &Device,
    own_token: Option<&str>,
) -> Result<(), ApiError> {
    let user_id = &device.principal.id;
    let failed = |e: String| ApiError::ServiceUnavailable(format!("Keycloak のログアウト: {e}"));
    match (
        KeycloakAdmin::from_config(&state.http, &state.config.auth),
        own_token,
    ) {
        (Ok(admin), _) => admin
            .logout_user(user_id)
            .await
            .map_err(|e| failed(e.to_string()))?,
        (Err(_), Some(token)) => KeycloakAccount::new(&state.http, &state.config.auth, token)
            .delete_all_sessions()
            .await
            .map_err(|e| failed(e.to_string()))?,
        (Err(e), None) => return Err(failed(e.to_string())),
    }
    // Keycloak の管理の API でのログアウトは、それより前に出した offline のトークンも無効にする。どの経路でも
    // 同じになるよう、台帳でもほかの PC を再ログイン待ちにする。
    runtime
        .ledger
        .require_login_for_user(&device.tenant, user_id)
        .await?;
    state.sessions.delete_by_subject(user_id).await?;
    Ok(())
}

/// PC の登録の組織の設定。
#[utoipa::path(
    get,
    path = "/org-admin/devices/policy",
    responses(
        (status = 200, description = "設定", body = DevicePolicy),
        (status = 403, description = "組織管理者でない"),
    ),
    security(("session" = [])),
)]
pub async fn get_device_policy(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
) -> Result<Json<DevicePolicy>, ApiError> {
    let Some(runtime) = state.devices.as_deref() else {
        return Ok(Json(DevicePolicy {
            available: false,
            registration_allowed: false,
        }));
    };
    let registration_allowed = runtime
        .ledger
        .registration_allowed(ctx.tenant(), ctx.org())
        .await?;
    Ok(Json(DevicePolicy {
        available: true,
        registration_allowed,
    }))
}

/// 組織のメンバーが PC を登録できるかを変える（登録済みの PC は止めない）。
#[utoipa::path(
    put,
    path = "/org-admin/devices/policy",
    request_body = UpdateDevicePolicyRequest,
    responses(
        (status = 200, description = "更新後の設定", body = DevicePolicy),
        (status = 403, description = "組織管理者でない"),
        (status = 404, description = "この環境では PC を登録できない"),
    ),
    security(("session" = [])),
)]
pub async fn update_device_policy(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Json(req): Json<UpdateDevicePolicyRequest>,
) -> Result<Json<DevicePolicy>, ApiError> {
    let runtime = state.devices.as_deref().ok_or(ApiError::NotFound)?;
    let allowed = req.registration_allowed;
    let changed = runtime
        .ledger
        .set_registration_allowed(ctx.tenant(), ctx.org(), allowed, &ctx.principal().id)
        .await?;
    if changed {
        let entry = AuditEntry {
            action: AuditAction::DevicePolicyUpdate,
            object_type: "organization",
            object_id: ctx.org(),
            decision: Decision::Allow,
            trace_id: trace.as_deref(),
            metadata: json!({ "registration_allowed": allowed }),
        };
        if let Err(e) = state.audit.record(&ctx, entry).await {
            tracing::error!(error = %e, "PC の登録の設定の監査を書けません");
        }
    }
    Ok(Json(DevicePolicy {
        available: true,
        registration_allowed: allowed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trips_and_rejects_garbage() {
        let (at, id) = (
            DateTime::from_timestamp_micros(1_800_000_000_123_456).unwrap(),
            Uuid::from_u128(7),
        );
        let cursor = format!("{}_{id}", at.timestamp_micros());
        assert_eq!(parse_cursor(&cursor), Some((at, id)));
        for bad in ["", "1", "x_y", "1_y", &format!("x_{id}")] {
            assert_eq!(parse_cursor(bad), None, "{bad}");
        }
    }
}
