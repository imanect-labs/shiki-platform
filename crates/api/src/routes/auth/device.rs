//! Shiki Desktop のログイン（契約 §3.1・§3.2）。いつものブラウザで動く側。
//!
//! 1. `GET /auth/device/login` — アプリが開く。引数を相関 Cookie に控え、Keycloak へ送る（`offline_access` つき）。
//! 2. `/auth/callback` が、相関 Cookie を見て [`finish`] に渡す。Web のセッションは作らず、確認待ちにする。
//! 3. ブラウザの画面 `/login/device` が、[`pending`] で中身を見せ、[`confirm`] で本人の返事を送る。
//! 4. 認めたら、アプリの待ち受け（`127.0.0.1`）へ 1 回限りのコードを返す。
//!
//! 確認をはさむのは、ログイン済みのブラウザでリンクを踏んだだけで登録されないようにするため。

use authz::{AuthContext, Principal, TenantId};
use axum::{
    extract::{Query, State},
    http::{header, HeaderValue},
    response::{IntoResponse, Redirect, Response},
    Json,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use device::{Handle, KeyThumbprint, Login, NewLogin, Platform};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use storage::audit::{AuditAction, Decision};
use utoipa::ToSchema;

use super::{build_cookie, login::authorize_redirect};
use crate::{
    device::{audit, DeviceApiError, DeviceRuntime},
    error::ApiError,
    extract::{resolve_org, TraceIdExt},
    oidc::OidcError,
    state::AppState,
};

/// 確認待ちを指す Cookie（この画面の間だけ）。
const PENDING_COOKIE: &str = "shiki_device_pending";
const PENDING_TTL_SECS: i64 = 600;
/// アプリの本体画面の WebView の印の Cookie（契約 §5）。
pub(super) const WEBVIEW_COOKIE: &str = "shiki_device";
/// 確認の画面。
const CONFIRM_PAGE: &str = "/login/device";
/// WebView の中でのログインを断るときの戻り先。
pub(super) const DEVICE_REFUSED_URL: &str = "/login?error=device_unavailable";

/// ログインに足す範囲（利用者がまだ有効かを、後からサーバーが確かめるため）。
pub(super) const OFFLINE_SCOPE: &str = "offline_access";

#[derive(Deserialize)]
pub struct DeviceLoginQuery {
    redirect_uri: String,
    state: String,
    code_challenge: String,
    code_challenge_method: String,
    dpop_jkt: String,
    device_name: String,
    platform: String,
}

impl DeviceLoginQuery {
    /// 決まりどおりの引数だけを通す。
    fn into_login(self) -> Option<Login> {
        let login = Login {
            redirect_uri: self.redirect_uri,
            state: self.state,
            code_challenge: self.code_challenge,
            thumbprint: self.dpop_jkt,
            device_name: self.device_name,
            platform: Platform::parse(&self.platform)?,
        };
        (self.code_challenge_method == "S256" && is_valid(&login)).then_some(login)
    }
}

/// アプリからの引数が決まりどおりか。相関 Cookie は署名していないので、読み戻したものも必ず確かめる。
fn is_valid(login: &Login) -> bool {
    is_loopback_callback(&login.redirect_uri)
        && (8..=256).contains(&login.state.len())
        && login.state.bytes().all(|b| b.is_ascii_graphic())
        // S256 の値は、鍵の指紋と同じ 32 バイトの base64url。
        && KeyThumbprint::parse(&login.code_challenge).is_some()
        && KeyThumbprint::parse(&login.thumbprint).is_some()
        && (1..=80).contains(&login.device_name.chars().count())
        && !login.device_name.chars().any(char::is_control)
        && !login.device_name.trim().is_empty()
}

/// `http://127.0.0.1:<port>/callback` だけ（コードを PC の外へ送らせない）。
fn is_loopback_callback(uri: &str) -> bool {
    let Some(port) = uri
        .strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.strip_suffix("/callback"))
    else {
        return false;
    };
    port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|p| p > 0)
}

/// アプリの待ち受けへの戻り先。
fn back_to_app(login: &Login, key: &str, value: &str) -> String {
    // PC の外へは、何があっても送らない。
    if !is_loopback_callback(&login.redirect_uri) {
        return "/login".into();
    }
    reqwest::Url::parse_with_params(
        &login.redirect_uri,
        &[(key, value), ("state", login.state.as_str())],
    )
    .map_or_else(|_| "/login".into(), String::from)
}

pub(super) fn back_with_error(login: &Login, error: &str) -> String {
    back_to_app(login, "error", error)
}

/// PC を登録するためのログインを始める。
pub async fn device_login(
    State(state): State<AppState>,
    jar: CookieJar,
    Query(query): Query<DeviceLoginQuery>,
) -> Result<(CookieJar, Redirect), ApiError> {
    if state.devices.is_none() {
        return Err(ApiError::NotFound);
    }
    let login = query
        .into_login()
        .ok_or_else(|| ApiError::invalid_input("アプリからの引数が正しくありません"))?;
    authorize_redirect(&state, jar, None, Some(login))
}

/// 受け取った refresh token が offline のものか（realm が範囲を無視したら、ふつうのものが来る）。
fn is_offline(refresh_token: &str) -> bool {
    refresh_token
        .split('.')
        .nth(1)
        .and_then(|p| URL_SAFE_NO_PAD.decode(p).ok())
        .and_then(|p| serde_json::from_slice::<serde_json::Value>(&p).ok())
        .is_some_and(|p| p["typ"] == "Offline")
}

/// コードの交換の失敗が、offline のトークンを許されていないためか。
pub(super) fn is_offline_refused(e: &OidcError) -> bool {
    matches!(e, OidcError::Status { status: 400, body }
        if serde_json::from_str::<serde_json::Value>(body)
            .is_ok_and(|b| b["error"] == "not_allowed"))
}

/// Keycloak のログインを終えた人を確認待ちにし、確認の画面へ送る。登録できないなら理由をアプリに返す。
pub(super) async fn finish(
    state: &AppState,
    jar: CookieJar,
    login: Login,
    principal: &Principal,
    tenant: &TenantId,
    refresh_token: Option<&str>,
) -> Result<(CookieJar, Redirect), ApiError> {
    let runtime = state.devices.as_deref().ok_or(ApiError::NotFound)?;
    if !is_valid(&login) {
        tracing::warn!("PC の登録のログインの控えが、決まりどおりではありません");
        return Ok((jar, Redirect::to("/login")));
    }
    let org = resolve_org(principal, tenant, &state.config.auth);
    let checked = match refresh_token.filter(|t| is_offline(t)) {
        None => Err("offline_not_allowed"),
        Some(token) => runtime
            .ledger
            .check_can_register(tenant, &org, &principal.id, &login.thumbprint)
            .await
            .map(|()| token)
            .map_err(|e| DeviceApiError::from(e).code()),
    };
    let token = match checked {
        Ok(token) => token,
        Err(reason) => {
            let ctx = AuthContext::new(principal.clone(), org, tenant.clone());
            audit(
                state,
                &ctx,
                AuditAction::DeviceRegister,
                &login.thumbprint,
                Decision::Deny,
                None,
                json!({ "reason": reason, "name": login.device_name }),
            )
            .await;
            return Ok((jar, Redirect::to(&back_with_error(&login, reason))));
        }
    };
    let pending = runtime
        .ledger
        .begin_registration(NewLogin {
            tenant,
            org: &org,
            principal,
            upstream_token: token,
            login: &login,
        })
        .await?;
    let cookie = pending_cookie(
        pending.expose(),
        state.config.session.secure,
        PENDING_TTL_SECS,
    );
    Ok((jar.add(cookie), Redirect::to(CONFIRM_PAGE)))
}

/// 確認待ちの Cookie。確認の画面の要求にだけ付き、ほかのサイトからの要求には付かない。
fn pending_cookie(value: String, secure: bool, max_age_secs: i64) -> Cookie<'static> {
    let mut cookie = build_cookie(PENDING_COOKIE, value, true, secure, max_age_secs);
    cookie.set_same_site(SameSite::Strict);
    cookie.set_path("/auth/device");
    cookie
}

fn pending_handle(jar: &CookieJar) -> Option<Handle> {
    Handle::parse(jar.get(PENDING_COOKIE)?.value())
}

/// 画面が中身を読めたことの印。ほかのサイトの画面は読めないので、返事を偽れない。
fn confirm_token(pending: &Handle) -> String {
    let mut h = Sha256::new();
    h.update(b"shiki/device/confirm/v1");
    h.update(pending.expose().as_bytes());
    URL_SAFE_NO_PAD.encode(h.finalize())
}

/// 確認の画面に出すもの。ログイン前の `/auth/*` なので操作は OpenAPI に載せないが、型だけは載せて TS を生成する。
#[derive(Serialize, ToSchema)]
pub struct PendingDeviceLogin {
    pub device_name: String,
    pub platform: Platform,
    /// ログインした人（メールアドレスが無ければ利用者の id）。
    pub user: String,
    pub confirm_token: String,
}

/// 本人の返事。
#[derive(Deserialize, ToSchema)]
pub struct ConfirmDeviceLoginRequest {
    pub confirm_token: String,
    pub approve: bool,
}

/// 返事の後の行き先。
#[derive(Serialize, ToSchema)]
pub struct ConfirmDeviceLoginResponse {
    /// アプリの待ち受けの URL。画面がここへ移る。
    pub redirect_to: String,
}

fn no_store(response: impl IntoResponse) -> Response {
    let mut response = response.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// 確認待ちの中身を返す。無ければ 400 `invalid_grant`。
pub async fn pending(State(state): State<AppState>, jar: CookieJar) -> Result<Response, Response> {
    let runtime = runtime(&state)?;
    let handle = pending_handle(&jar).ok_or_else(expired)?;
    let p = runtime.ledger.pending(&handle).await.map_err(refuse)?;
    Ok(no_store(Json(PendingDeviceLogin {
        device_name: p.login.device_name,
        platform: p.login.platform,
        user: p.principal.email.unwrap_or(p.principal.id),
        confirm_token: confirm_token(&handle),
    })))
}

/// 本人の返事を受け、アプリの待ち受けへの戻り先を返す。
pub async fn confirm(
    State(state): State<AppState>,
    jar: CookieJar,
    trace: TraceIdExt,
    Json(req): Json<ConfirmDeviceLoginRequest>,
) -> Result<Response, Response> {
    let runtime = runtime(&state)?;
    let handle = pending_handle(&jar).ok_or_else(expired)?;
    if req.confirm_token != confirm_token(&handle) {
        return Err(DeviceApiError::Forbidden.into_response());
    }
    let redirect_to = if req.approve {
        let approved = runtime.ledger.approve(&handle).await.map_err(refuse)?;
        back_to_app(&approved.login, "code", &approved.code.expose())
    } else {
        let p = runtime.ledger.pending(&handle).await.map_err(refuse)?;
        let login = runtime.ledger.deny(&handle).await.map_err(refuse)?;
        let ctx = AuthContext::new(p.principal, p.org, handle.tenant.clone());
        audit(
            &state,
            &ctx,
            AuditAction::DeviceRegister,
            &login.thumbprint,
            Decision::Deny,
            trace.as_deref(),
            json!({ "reason": "access_denied", "name": login.device_name }),
        )
        .await;
        back_with_error(&login, "access_denied")
    };
    let jar = jar.add(pending_cookie(
        String::new(),
        state.config.session.secure,
        0,
    ));
    Ok(no_store((
        jar,
        Json(ConfirmDeviceLoginResponse { redirect_to }),
    )))
}

#[allow(clippy::result_large_err)] // 端末の API の本文（DeviceApiError）と 404 を同じ型で返す。
fn runtime(state: &AppState) -> Result<&DeviceRuntime, Response> {
    state
        .devices
        .as_deref()
        .ok_or_else(|| ApiError::NotFound.into_response())
}

fn expired() -> Response {
    DeviceApiError::InvalidGrant.into_response()
}

fn refuse(e: device::DeviceError) -> Response {
    DeviceApiError::from(e).into_response()
}

/// 本体画面の WebView の印の Cookie。秘密ではなく、値に意味は無い。
pub(crate) fn webview_cookie(secure: bool, idle_days: u32) -> Cookie<'static> {
    build_cookie(
        WEBVIEW_COOKIE,
        "1".into(),
        true,
        secure,
        i64::from(idle_days) * 24 * 60 * 60,
    )
}

/// 本体画面の WebView からの要求か。WebView の中ではログインさせない（セッションは引換券でだけ作る）。
pub(super) fn is_webview(jar: &CookieJar) -> bool {
    jar.get(WEBVIEW_COOKIE).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_loopback_callback_is_accepted() {
        assert!(is_loopback_callback("http://127.0.0.1:49152/callback"));
        for bad in [
            "https://127.0.0.1:49152/callback",
            "http://localhost:49152/callback",
            "http://127.0.0.1/callback",
            "http://127.0.0.1:0/callback",
            "http://127.0.0.1:99999/callback",
            "http://127.0.0.1:+80/callback",
            "http://127.0.0.1:80@evil.example/callback",
            "http://127.0.0.1:80/callback?x=1",
            "http://127.0.0.1:80/other",
            "http://127.0.0.1.evil.example:80/callback",
        ] {
            assert!(!is_loopback_callback(bad), "{bad}");
        }
    }

    #[test]
    fn offline_tokens_are_told_apart() {
        let jwt = |typ: &str| {
            let body = URL_SAFE_NO_PAD.encode(json!({ "typ": typ }).to_string());
            format!("h.{body}.s")
        };
        assert!(is_offline(&jwt("Offline")));
        assert!(!is_offline(&jwt("Refresh")));
        assert!(!is_offline("opaque"));
    }
}
