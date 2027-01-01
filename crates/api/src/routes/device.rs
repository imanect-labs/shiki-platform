//! 端末専用の入口の API（契約 §3.3・§4・§5）。ここに載せたものだけが、端末から呼べる。

use std::time::Duration;

use axum::{
    extract::{rejection::JsonRejection, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json,
};
use axum_extra::extract::cookie::CookieJar;
use chrono::{DateTime, Utc};
use device::{token::ACCESS_TOKEN_TTL_SECS, AccessClaims, Consumed, Device, Handle, VerifiedProof};
use serde::{Deserialize, Serialize};
use serde_json::json;
use storage::audit::{AuditAction, Decision};
use tracing::Instrument as _;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    device::{
        audit, owner_context,
        renew::{confirm_user, renew, Ask, Unconfirmed},
        stop::stop_disabled_user,
        DeviceApiError, DeviceRuntime,
    },
    extract::TraceIdExt,
    middleware::device::{accept_once, usable},
    routes::auth::{session_cookies, webview_cookie},
    server::{AccessPolicy, RouteDecl},
    session::{new_opaque_token, DeviceBinding, SessionRecord},
    state::AppState,
};

pub(crate) fn device_route_decls() -> Vec<RouteDecl> {
    use AccessPolicy::{Device as DeviceToken, DeviceKey};
    let r = RouteDecl::new;
    vec![
        r("/device/register", &["POST"], DeviceKey, || post(register)),
        r("/device/token", &["POST"], DeviceKey, || {
            post(refresh_token)
        }),
        r("/device/web-session", &["POST"], DeviceKey, || {
            post(redeem_web_ticket)
        }),
        r("/device/me", &["GET"], DeviceToken, || get(get_device_me)),
        r("/device/web-ticket", &["POST"], DeviceToken, || {
            post(issue_web_ticket)
        }),
    ]
}

/// トークンの更新で、確かめ直さずに済ませる長さ。
const REFRESH_FRESH: chrono::TimeDelta = chrono::TimeDelta::seconds(30);

type Body<T> = Result<Json<T>, JsonRejection>;

fn body<T>(body: Body<T>) -> Result<T, DeviceApiError> {
    body.map(|Json(v)| v)
        .map_err(|_| DeviceApiError::InvalidRequest)
}

/// 有効なときだけ配線されるので、ふつうは必ずある。
fn runtime(state: &AppState) -> Result<&DeviceRuntime, DeviceApiError> {
    state.devices.as_deref().ok_or(DeviceApiError::Forbidden)
}

/// PC の登録。
#[derive(Deserialize, ToSchema)]
pub struct RegisterDeviceRequest {
    /// ログインの戻りで受け取ったコード（60 秒・1 回限り）。
    pub code: String,
    /// PKCE の元の値。
    pub code_verifier: String,
    #[serde(default)]
    pub os_version: String,
    #[serde(default)]
    pub app_version: String,
}

/// 登録した PC と、最初のトークン。
#[derive(Serialize, ToSchema)]
pub struct RegisterDeviceResponse {
    pub device_id: Uuid,
    /// 更新用の情報。あとから取り出せない。
    pub refresh_token: String,
    pub access_token: String,
    pub token_type: String,
    pub expires_in: i64,
}

/// アクセストークンの更新。
#[derive(Deserialize, ToSchema)]
pub struct RefreshDeviceTokenRequest {
    pub device_id: Uuid,
    pub refresh_token: String,
    #[serde(default)]
    pub os_version: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
}

/// 新しいアクセストークン。
#[derive(Serialize, ToSchema)]
pub struct DeviceTokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: i64,
}

/// 自分と、この PC の状態。
#[derive(Serialize, ToSchema)]
pub struct DeviceMeResponse {
    pub device: DeviceSelf,
    pub user: DeviceUser,
}

#[derive(Serialize, ToSchema)]
pub struct DeviceSelf {
    pub id: Uuid,
    pub name: String,
    pub registered_at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct DeviceUser {
    pub id: String,
}

/// Web のセッションの引換券。
#[derive(Serialize, ToSchema)]
pub struct WebTicketResponse {
    pub ticket: String,
    pub expires_in: i64,
}

/// 引換券の引き換え。
#[derive(Deserialize, ToSchema)]
pub struct RedeemWebTicketRequest {
    pub ticket: String,
}

/// 秘密を載せた応答を、途中のどこにも残させない。
fn no_store(response: impl IntoResponse) -> Response {
    let mut response = response.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn access_token(
    runtime: &DeviceRuntime,
    device: &Device,
    issued_at: i64,
) -> Result<String, DeviceApiError> {
    let claims = AccessClaims {
        device_id: device.id,
        user_id: device.principal.id.clone(),
        tenant_id: device.tenant.to_string(),
        generation: device.generation,
        thumbprint: device.thumbprint.clone(),
    };
    Ok(runtime
        .token_key
        .issue(&runtime.origin, &claims, issued_at)?)
}

/// ログインを終えた本人の PC を登録する。
#[utoipa::path(
    post,
    path = "/device/register",
    request_body = RegisterDeviceRequest,
    responses(
        (status = 201, description = "登録した", body = RegisterDeviceResponse),
        (status = 400, description = "コードが使えない（invalid_grant）・形が違う", body = crate::device::error::DeviceErrorBody),
        (status = 401, description = "鍵の証明が正しくない", body = crate::device::error::DeviceErrorBody),
        (status = 403, description = "組織が登録を止めている", body = crate::device::error::DeviceErrorBody),
        (status = 409, description = "台数の上限・使えない鍵", body = crate::device::error::DeviceErrorBody),
        (status = 503, description = "Keycloak に届かない（コードは使い切る）", body = crate::device::error::DeviceErrorBody),
    ),
    security(("device_proof" = [])),
)]
pub async fn register(
    State(state): State<AppState>,
    Extension(proof): Extension<VerifiedProof>,
    trace: TraceIdExt,
    req: Body<RegisterDeviceRequest>,
) -> Result<Response, DeviceApiError> {
    let runtime = runtime(&state)?;
    let req = body(req)?;
    let code = Handle::parse(&req.code).ok_or(DeviceApiError::InvalidGrant)?;
    // 断ったときに誰のコードかを監査へ残すため、使う前に読む。
    let owner = runtime.ledger.code_owner(&code).await?;
    let tenant = code.tenant.clone();
    accept_once(&state, &proof).await?;
    let registered = register_confirmed(&state, code, proof.clone(), req, &trace).await;
    let (device, refresh) = match registered {
        Ok(v) => v,
        Err(e) => {
            let ctx = authz::AuthContext::new(owner.principal, owner.org, tenant);
            audit(
                &state,
                &ctx,
                AuditAction::DeviceRegister,
                proof.thumbprint.as_str(),
                Decision::Deny,
                trace.as_deref(),
                json!({ "reason": e.code(), "name": owner.login.device_name }),
            )
            .await;
            return Err(e);
        }
    };
    audit(
        &state,
        &owner_context(&device),
        AuditAction::DeviceRegister,
        &device.id.to_string(),
        Decision::Allow,
        trace.as_deref(),
        json!({
            "name": device.name,
            "platform": device.platform.as_str(),
            "generation": device.generation,
        }),
    )
    .await;
    let response = RegisterDeviceResponse {
        device_id: device.id,
        refresh_token: refresh.expose(),
        access_token: access_token(runtime, &device, Utc::now().timestamp())?,
        token_type: "DPoP".into(),
        expires_in: ACCESS_TOKEN_TTL_SECS,
    };
    Ok(no_store((StatusCode::CREATED, Json(response))))
}

/// コードを使い切り、利用者が今も有効かを Keycloak で確かめてから登録する。
///
/// ログインから登録までは、確認の画面とコードで最長 11 分あく。その間に無効になった人・組織を移った人に、
/// 端末と最初のトークンを渡さない。
///
/// 要求が途中で切れても最後まで行う。無効だと分かった後に止まると、そのことを失う。
async fn register_confirmed(
    state: &AppState,
    code: Handle,
    proof: VerifiedProof,
    req: RegisterDeviceRequest,
    trace: &TraceIdExt,
) -> Result<(Device, Handle), DeviceApiError> {
    let (state, trace_id) = (state.clone(), trace.as_deref().map(str::to_owned));
    let work = async move {
        let runtime = runtime(&state)?;
        let ledger = &runtime.ledger;
        let consumed = ledger
            .consume_code(&code, &req.code_verifier, &proof.thumbprint)
            .await?;
        let registered =
            register_consumed(&state, runtime, &consumed, &req, trace_id.as_deref()).await;
        if registered.is_err() {
            // 断る理由は変えない。消せなくても、期限が来れば通らない。
            if let Err(e) = ledger.discard(&consumed).await {
                tracing::warn!(error = %e, "使い切った登録のコードを消せません");
            }
        }
        registered
    };
    tokio::spawn(work.in_current_span())
        .await
        .unwrap_or(Err(DeviceApiError::TemporarilyUnavailable))
}

async fn register_consumed(
    state: &AppState,
    runtime: &DeviceRuntime,
    consumed: &Consumed,
    req: &RegisterDeviceRequest,
    trace_id: Option<&str>,
) -> Result<(Device, Handle), DeviceApiError> {
    let user_id = &consumed.principal.id;
    let old_token = consumed.upstream_token.as_str();
    let confirmed = confirm_user(state, &consumed.tenant, &consumed.org, user_id, old_token).await;
    let (principal, tokens) = match confirmed {
        Ok(v) => v,
        Err(Unconfirmed::Unreachable) => return Err(DeviceApiError::TemporarilyUnavailable),
        Err(Unconfirmed::Disabled) => {
            stop_disabled_user(state, &consumed.tenant, user_id, trace_id).await?;
            return Err(DeviceApiError::InvalidGrant);
        }
        Err(_) => return Err(DeviceApiError::InvalidGrant),
    };
    let token = tokens.refresh_token.as_deref().unwrap_or(old_token);
    let registered = runtime
        .ledger
        .register(
            consumed,
            &principal,
            token,
            &req.os_version,
            &req.app_version,
        )
        .await?;
    Ok(registered)
}

/// 端末と利用者がまだ有効かを確かめ、新しいアクセストークンを出す。
#[utoipa::path(
    post,
    path = "/device/token",
    request_body = RefreshDeviceTokenRequest,
    responses(
        (status = 200, description = "新しいトークン", body = DeviceTokenResponse),
        (status = 400, description = "更新用の情報が使えない（invalid_grant）・形が違う", body = crate::device::error::DeviceErrorBody),
        (status = 401, description = "鍵の証明・失効・再ログイン待ち", body = crate::device::error::DeviceErrorBody),
        (status = 503, description = "Keycloak に届かない", body = crate::device::error::DeviceErrorBody),
    ),
    security(("device_proof" = [])),
)]
pub async fn refresh_token(
    State(state): State<AppState>,
    Extension(proof): Extension<VerifiedProof>,
    trace: TraceIdExt,
    req: Body<RefreshDeviceTokenRequest>,
) -> Result<Response, DeviceApiError> {
    let runtime = runtime(&state)?;
    let req = body(req)?;
    let token = Handle::parse(&req.refresh_token).ok_or(DeviceApiError::InvalidGrant)?;
    let device = runtime
        .ledger
        .device(&token.tenant, req.device_id)
        .await?
        .ok_or(DeviceApiError::InvalidGrant)?;
    let trace_id = trace.as_deref();
    let refuse = |device: Device, e: DeviceApiError| {
        let state = &state;
        async move {
            audit(
                state,
                &owner_context(&device),
                AuditAction::DeviceToken,
                &device.id.to_string(),
                Decision::Deny,
                trace_id,
                json!({ "reason": e.code() }),
            )
            .await;
            e
        }
    };
    if device.thumbprint != proof.thumbprint {
        return Err(refuse(device, DeviceApiError::InvalidGrant).await);
    }
    accept_once(&state, &proof).await?;
    if let Err(e) = usable(runtime, &device) {
        return Err(refuse(device, e).await);
    }
    if !runtime
        .ledger
        .refresh_token_matches(&device, &token)
        .await?
    {
        return Err(refuse(device, DeviceApiError::InvalidGrant).await);
    }
    let versions = (req.os_version.as_deref(), req.app_version.as_deref());
    let versions = match versions {
        (Some(os), Some(app)) => Some((os, app)),
        _ => None,
    };
    // 使えなくなった理由（無効・ログイン切れ）の監査は、確かめる側が残す。
    let renewed = renew(
        &state,
        runtime,
        device,
        Ask {
            // アプリが短い間隔で繰り返しても、そのたびに Keycloak へは聞かない。
            fresh_after: Some(Utc::now() - REFRESH_FRESH),
            versions,
            ..Ask::NOW
        },
        trace_id,
    )
    .await?;
    // 確かめを省いたときは、前の確かめから数える。利用者が無効になってからトークンが使える長さを延ばさない。
    let now = Utc::now();
    let age = match renewed.tokens {
        Some(_) => 0,
        None => (now - renewed.device.verified_at).num_seconds(),
    };
    let age = age.clamp(0, REFRESH_FRESH.num_seconds());
    let response = DeviceTokenResponse {
        access_token: access_token(runtime, &renewed.device, now.timestamp() - age)?,
        token_type: "DPoP".into(),
        expires_in: ACCESS_TOKEN_TTL_SECS - age,
    };
    Ok(no_store(Json(response)))
}

/// 自分と、この PC の状態。
#[utoipa::path(
    get,
    path = "/device/me",
    responses(
        (status = 200, description = "この PC と持ち主", body = DeviceMeResponse),
        (status = 401, description = "トークン・鍵の証明・失効", body = crate::device::error::DeviceErrorBody),
    ),
    security(("device_token" = [], "device_proof" = [])),
)]
pub async fn get_device_me(Extension(device): Extension<Device>) -> Json<DeviceMeResponse> {
    Json(DeviceMeResponse {
        device: DeviceSelf {
            id: device.id,
            name: device.name,
            registered_at: device.registered_at,
        },
        user: DeviceUser {
            id: device.principal.id,
        },
    })
}

/// 本体画面にログインするための引換券を出す。
#[utoipa::path(
    post,
    path = "/device/web-ticket",
    responses(
        (status = 200, description = "引換券（60 秒・1 回限り）", body = WebTicketResponse),
        (status = 401, description = "トークン・鍵の証明・失効", body = crate::device::error::DeviceErrorBody),
    ),
    security(("device_token" = [], "device_proof" = [])),
)]
pub async fn issue_web_ticket(
    State(state): State<AppState>,
    Extension(device): Extension<Device>,
) -> Result<Response, DeviceApiError> {
    let ticket = runtime(&state)?.ledger.issue_web_ticket(&device).await?;
    Ok(no_store(Json(WebTicketResponse {
        ticket: ticket.expose(),
        expires_in: i64::from(device::ledger::GRANT_TTL_SECS),
    })))
}

/// 引換券を Web のセッションの Cookie に換える。アプリ本体の HTTP から呼ぶ。
#[utoipa::path(
    post,
    path = "/device/web-session",
    request_body = RedeemWebTicketRequest,
    responses(
        (status = 204, description = "セッションの Cookie を返した"),
        (status = 400, description = "引換券が使えない（invalid_grant）", body = crate::device::error::DeviceErrorBody),
        (status = 401, description = "鍵の証明・失効", body = crate::device::error::DeviceErrorBody),
        (status = 403, description = "ブラウザからの要求", body = crate::device::error::DeviceErrorBody),
        (status = 503, description = "Keycloak に届かない", body = crate::device::error::DeviceErrorBody),
    ),
    security(("device_proof" = [])),
)]
pub async fn redeem_web_ticket(
    State(state): State<AppState>,
    Extension(proof): Extension<VerifiedProof>,
    trace: TraceIdExt,
    req: Body<RedeemWebTicketRequest>,
) -> Result<Response, DeviceApiError> {
    let runtime = runtime(&state)?;
    let ticket = Handle::parse(&body(req)?.ticket).ok_or(DeviceApiError::InvalidGrant)?;
    let device = runtime
        .ledger
        .redeem_web_ticket(&ticket, &proof.thumbprint)
        .await?;
    accept_once(&state, &proof).await?;
    // セッションに持たせる本人のトークンを、ここで新しく受け取る。
    let renewed = renew(&state, runtime, device, Ask::NOW, trace.as_deref()).await?;
    let (device, tokens) = (
        renewed.device,
        renewed
            .tokens
            .ok_or(DeviceApiError::TemporarilyUnavailable)?,
    );

    let session_id = new_opaque_token();
    let record = SessionRecord {
        principal: device.principal.clone(),
        tenant_id: device.tenant.to_string(),
        access_token: tokens.access_token,
        // 更新は台帳の側で行う。ブラウザのログアウト（sid）でも消えないよう、SSO のセッションにも結び付けない。
        refresh_token: None,
        id_token: None,
        access_expires_at: Utc::now().timestamp() + tokens.expires_in,
        csrf_token: new_opaque_token(),
        keycloak_sid: None,
        device: Some(DeviceBinding {
            id: device.id,
            generation: device.generation,
        }),
    };
    let ttl = Duration::from_secs(state.config.session.ttl_secs);
    state
        .sessions
        .put(&device.tenant, &session_id, &record, ttl)
        .await?;
    audit(
        &state,
        &owner_context(&device),
        AuditAction::DeviceWebSession,
        &device.id.to_string(),
        Decision::Allow,
        trace.as_deref(),
        json!({}),
    )
    .await;
    let jar = session_cookies(
        CookieJar::new(),
        &state.config.session,
        &session_id,
        &device.tenant,
        record.csrf_token,
    )
    .add(webview_cookie(
        state.config.session.secure,
        state.config.device.idle_days,
    ));
    Ok(no_store((StatusCode::NO_CONTENT, jar)))
}
