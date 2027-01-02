//! 端末専用の入口（契約 §2・§4）。入口の表の `DeviceKey`・`Device` に一律に掛ける。
//!
//! - `DeviceKey` — 端末の鍵の証明だけ（登録・トークンの更新・引き換え。まだトークンを持たない要求）。
//! - `Device` — トークンと、それに結び付いた鍵の証明。台帳で端末を確かめ、Web のセッションと同じ形で本人を
//!   載せる（この先の認可の道は分けない）。
//!
//! ブラウザの入口とは交わらせない。Cookie か `Origin` の付いた要求は、どちらの入口でも断る。

use std::time::Duration;

use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, Method},
    middleware::Next,
    response::Response,
};
use chrono::Utc;
use device::{proof::REPLAY_WINDOW_SECS, Device, DeviceState, ProofExpectation, VerifiedProof};

use crate::{
    device::{DeviceApiError, DeviceRuntime},
    extract::{OrgId, TenantId},
    state::AppState,
};

const PROOF_HEADER: &str = "dpop";
const TOKEN_SCHEME: &str = "DPoP ";

/// 鍵の証明だけを求める。通れば [`VerifiedProof`] を載せる。
///
/// 誰でも作れる鍵で通るので、ここでは何も書かない。使い回しは、ハンドラがコード・更新用の情報・引換券を確かめた後に
/// [`accept_once`] で断る。
pub async fn require_device_key(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, DeviceApiError> {
    let runtime = state.devices.as_deref().ok_or(DeviceApiError::Forbidden)?;
    refuse_browser(req.headers())?;
    if req.headers().contains_key(header::AUTHORIZATION) {
        return Err(DeviceApiError::InvalidRequest);
    }
    let proof = verify(runtime, req.method(), req.uri().path(), req.headers(), None)?;
    req.extensions_mut().insert(proof);
    Ok(next.run(req).await)
}

/// トークンと鍵の証明を求める。通れば端末（[`Device`]）と本人を載せる。
pub async fn require_device(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, DeviceApiError> {
    let runtime = state.devices.as_deref().ok_or(DeviceApiError::Forbidden)?;
    refuse_browser(req.headers())?;
    let token = single(req.headers(), header::AUTHORIZATION.as_str())
        .and_then(|v| v.strip_prefix(TOKEN_SCHEME))
        .ok_or(DeviceApiError::InvalidToken)?
        .to_string();
    let claims = runtime
        .token_key
        .verify(&runtime.origin, &token, Utc::now().timestamp())?;
    let proof = verify(
        runtime,
        req.method(),
        req.uri().path(),
        req.headers(),
        Some(&token),
    )?;
    if proof.thumbprint != claims.thumbprint {
        return Err(DeviceApiError::InvalidToken);
    }
    accept_once(&state, &proof).await?;
    let tenant = authz::TenantId::parse(claims.tenant_id.as_str())
        .map_err(|_| DeviceApiError::InvalidToken)?;
    let device = runtime
        .ledger
        .device(&tenant, claims.device_id)
        .await?
        .ok_or(DeviceApiError::InvalidToken)?;
    if device.principal.id != claims.user_id || device.thumbprint != proof.thumbprint {
        return Err(DeviceApiError::InvalidToken);
    }
    usable(runtime, &device)?;
    if device.generation != claims.generation {
        return Err(DeviceApiError::InvalidToken);
    }

    crate::telemetry::record_auth_on_span(tenant.as_str(), &device.principal.id);
    let extensions = req.extensions_mut();
    extensions.insert(device.principal.clone());
    extensions.insert(TenantId(tenant));
    extensions.insert(OrgId(device.org.clone()));
    extensions.insert(device);
    Ok(next.run(req).await)
}

/// 失効と再ログイン待ちを断る。鍵の証明で本人の端末と分かった後にだけ呼ぶ（端末があるかを教えない）。
pub(crate) fn usable(runtime: &DeviceRuntime, device: &Device) -> Result<(), DeviceApiError> {
    match runtime.ledger.state_of(device) {
        DeviceState::Active => Ok(()),
        DeviceState::Revoked => Err(DeviceApiError::DeviceRevoked),
        DeviceState::LoginRequired => Err(DeviceApiError::LoginRequired),
    }
}

fn refuse_browser(headers: &HeaderMap) -> Result<(), DeviceApiError> {
    if headers.contains_key(header::COOKIE) || headers.contains_key(header::ORIGIN) {
        return Err(DeviceApiError::Forbidden);
    }
    Ok(())
}

/// ヘッダがちょうど 1 つなら、その値。
fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

/// 証明を検証する（どこにも書かない）。
fn verify(
    runtime: &DeviceRuntime,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    access_token: Option<&str>,
) -> Result<VerifiedProof, DeviceApiError> {
    let proof = single(headers, PROOF_HEADER).ok_or(DeviceApiError::InvalidProof)?;
    // 公開の URL は設定から組む（Host ヘッダや、中継が書き換えたパスを信じない）。
    let url = format!("{}/api{}", runtime.origin, path)
        .parse()
        .map_err(|_| DeviceApiError::InvalidRequest)?;
    Ok(device::verify_proof(
        proof,
        &ProofExpectation {
            method: method.as_str(),
            url: &url,
            access_token,
            now: Utc::now().timestamp(),
        },
    )?)
}

/// 証明の使い回しを断る。Redis に書くので、正しい資格情報を持つ相手だと分かってから呼ぶ。
pub(crate) async fn accept_once(
    state: &AppState,
    proof: &VerifiedProof,
) -> Result<(), DeviceApiError> {
    let key = format!("device-proof:{}:{}", proof.thumbprint.as_str(), proof.jti);
    let first = state
        .sessions
        .register_jti(&key, Duration::from_secs(REPLAY_WINDOW_SECS))
        .await?;
    first.then_some(()).ok_or(DeviceApiError::InvalidProof)
}
