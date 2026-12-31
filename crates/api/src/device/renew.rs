//! 端末の持ち主がまだ有効かを Keycloak で確かめる。
//!
//! Keycloak は、利用者を無効にしたり消したりしても backchannel logout を送らない（26.2.5 で確かめた）。通知を
//! 待たず、台帳に封をして持つ offline のトークンで refresh して確かめる。
//!
//! - 無効（`User disabled`）→ その人の全端末と Web のセッションを止める。Keycloak で有効に戻しても戻らない。
//! - それ以外の `invalid_grant`（消えた・ログインが切れた）→ この端末を再ログイン待ちにする。
//! - Keycloak に届かない・サーバーの設定の誤り → 端末の状態は変えず、一時的な失敗にする。

use std::time::Duration;

use chrono::{DateTime, Utc};
use device::{Device, DeviceState, Renewal, RevokeReason};
use serde_json::json;
use storage::audit::{AuditAction, Decision};
use tracing::Instrument as _;

use super::{audit, audit_revoked, owner_context, DeviceApiError, DeviceRuntime};
use crate::{
    extract::{resolve_org, resolve_tenant_id},
    middleware::claims,
    oidc::{self, OidcError, TokenResponse},
    state::AppState,
};

/// Keycloak を待つ長さ（台帳の札の 30 秒より短くする）。
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(15);
/// 別の要求が確かめている間に見直す間隔と回数（合わせて約 5 秒）。
const BUSY_POLL: Duration = Duration::from_millis(200);
const BUSY_TRIES: u32 = 25;

pub(crate) struct Renewed {
    pub device: Device,
    /// 自分で確かめたときの、本人の新しいトークン。別の要求の結果に乗ったときは `None`。
    pub tokens: Option<TokenResponse>,
}

/// 利用者を確かめ、台帳の本人の情報を新しくする。
///
/// `fresh_after` があれば、それより後に確かめ済みの端末は Keycloak へ聞かずに返す。
/// `versions` はアプリが知らせた OS とアプリの版。
pub(crate) async fn renew(
    state: &AppState,
    runtime: &DeviceRuntime,
    device: Device,
    fresh_after: Option<DateTime<Utc>>,
    versions: Option<(&str, &str)>,
    trace_id: Option<&str>,
) -> Result<Renewed, DeviceApiError> {
    let mut device = device;
    for attempt in 0..BUSY_TRIES {
        if attempt > 0 {
            tokio::time::sleep(BUSY_POLL).await;
            device = reload(runtime, &device).await?;
        }
        if fresh_after.is_some_and(|t| device.verified_at > t) {
            return Ok(Renewed {
                device,
                tokens: None,
            });
        }
        match runtime.ledger.begin_renewal(&device, fresh_after).await? {
            Renewal::Leased(lease) => {
                // 要求が途中で切れても最後まで行う。止めると札が残り、1 回限りの refresh token では新しい値も失う。
                let (state, versions) = (
                    state.clone(),
                    versions.map(|(os, app)| (os.to_owned(), app.to_owned())),
                );
                let trace_id = trace_id.map(str::to_owned);
                let work = async move {
                    let runtime = state
                        .devices
                        .as_deref()
                        .ok_or(DeviceApiError::TemporarilyUnavailable)?;
                    let versions = versions.as_ref().map(|(o, a)| (o.as_str(), a.as_str()));
                    let token = &lease.upstream_token;
                    let trace_id = trace_id.as_deref();
                    ask_keycloak(&state, runtime, device, token, versions, trace_id).await
                };
                return tokio::spawn(work.in_current_span())
                    .await
                    .unwrap_or(Err(DeviceApiError::TemporarilyUnavailable));
            }
            Renewal::Busy => {}
            Renewal::Gone => {
                reload(runtime, &device).await?;
                return Err(DeviceApiError::InvalidToken);
            }
        }
    }
    Err(DeviceApiError::TemporarilyUnavailable)
}

/// 同じ世代の、使える端末として読み直す。
async fn reload(runtime: &DeviceRuntime, device: &Device) -> Result<Device, DeviceApiError> {
    let now = runtime
        .ledger
        .device(&device.tenant, device.id)
        .await?
        .ok_or(DeviceApiError::InvalidToken)?;
    match runtime.ledger.state_of(&now) {
        DeviceState::Revoked => Err(DeviceApiError::DeviceRevoked),
        DeviceState::LoginRequired => Err(DeviceApiError::LoginRequired),
        DeviceState::Active if now.generation != device.generation => {
            Err(DeviceApiError::InvalidToken)
        }
        DeviceState::Active => Ok(now),
    }
}

async fn ask_keycloak(
    state: &AppState,
    runtime: &DeviceRuntime,
    device: Device,
    upstream_token: &str,
    versions: Option<(&str, &str)>,
    trace_id: Option<&str>,
) -> Result<Renewed, DeviceApiError> {
    let answer = tokio::time::timeout(
        UPSTREAM_TIMEOUT,
        oidc::refresh_tokens(&state.http, &state.config.auth, upstream_token),
    )
    .await
    .unwrap_or_else(|_| Err(OidcError::Transport("時間切れ".into())));
    let tokens = match answer {
        Ok(tokens) => tokens,
        Err(e) => {
            return match refusal(&e) {
                Some(Refusal::UserDisabled) => {
                    stop_disabled_user(state, runtime, &device, trace_id).await?;
                    Err(DeviceApiError::DeviceRevoked)
                }
                Some(Refusal::SignedOut) => {
                    sign_out(state, runtime, &device, "keycloak_session_ended", trace_id).await
                }
                None => {
                    // 本文にはトークンが入らないが、上流の文をそのまま残さず、種類だけを残す。
                    let status = match &e {
                        OidcError::Status { status, .. } => Some(*status),
                        _ => None,
                    };
                    tracing::warn!(device_id = %device.id, ?status, "端末の持ち主を Keycloak で確かめられません");
                    runtime.ledger.abandon_renewal(&device).await?;
                    Err(DeviceApiError::TemporarilyUnavailable)
                }
            };
        }
    };

    // Keycloak から直接受け取ったトークンなので、署名は見ない（セッションの更新と同じ）。
    let principal = claims::decode_claims_insecure(&tokens.access_token)
        .ok()
        .and_then(|c| claims::principal_from_claims(c).ok());
    let auth = &state.config.auth;
    let unchanged = principal.filter(|p| {
        p.id == device.principal.id
            && resolve_tenant_id(p, auth).is_ok_and(|t| t == device.tenant)
            && resolve_org(p, device.tenant.as_str(), auth) == device.org
    });
    let Some(principal) = unchanged else {
        // 組織やテナントを移った。登録したときの組織の決まりで使い続けさせず、登録し直してもらう。
        return sign_out(state, runtime, &device, "membership_changed", trace_id).await;
    };
    if crate::routes::auth::refuse_retired_tenant(state, &device.tenant)
        .await
        .is_err()
    {
        return sign_out(state, runtime, &device, "tenant_retired", trace_id).await;
    }
    let rotated = tokens
        .refresh_token
        .as_deref()
        .filter(|t| *t != upstream_token);
    if !runtime
        .ledger
        .finish_renewal(&device, &principal, rotated, versions)
        .await?
    {
        // 確かめている間に失効した。
        reload(runtime, &device).await?;
        return Err(DeviceApiError::InvalidToken);
    }
    // 所属の変化を OpenFGA にそろえる（セッションの更新と同じく、裏で行う）。
    tokio::spawn(crate::routes::auth::sync_memberships(
        state.clone(),
        principal,
        device.tenant.clone(),
    ));
    let device = reload(runtime, &device).await?;
    Ok(Renewed {
        device,
        tokens: Some(tokens),
    })
}

/// 無効になった人の全端末と Web のセッションを止める。
async fn stop_disabled_user(
    state: &AppState,
    runtime: &DeviceRuntime,
    device: &Device,
    trace_id: Option<&str>,
) -> Result<(), DeviceApiError> {
    let reason = RevokeReason::UserDisabled;
    let user_id = &device.principal.id;
    let revoked = runtime
        .ledger
        .revoke_user(&device.tenant, user_id, reason)
        .await?;
    audit_revoked(state, &owner_context(device), &revoked, reason, trace_id).await;
    state.sessions.delete_by_subject(user_id).await?;
    Ok(())
}

/// 端末を再ログイン待ちにする。
async fn sign_out(
    state: &AppState,
    runtime: &DeviceRuntime,
    device: &Device,
    reason: &str,
    trace_id: Option<&str>,
) -> Result<Renewed, DeviceApiError> {
    runtime.ledger.require_login(device).await?;
    audit(
        state,
        &owner_context(device),
        AuditAction::DeviceToken,
        &device.id.to_string(),
        Decision::Deny,
        trace_id,
        json!({ "reason": reason }),
    )
    .await;
    Err(DeviceApiError::LoginRequired)
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    UserDisabled,
    SignedOut,
}

/// Keycloak の答えが、利用者かログインについての拒否か。それ以外（通信・サーバーの設定）は `None`。
fn refusal(e: &OidcError) -> Option<Refusal> {
    let OidcError::Status { status: 400, body } = e else {
        return None;
    };
    let body: serde_json::Value = serde_json::from_str(body).ok()?;
    match body["error"].as_str()? {
        "invalid_grant" if body["error_description"] == "User disabled" => {
            Some(Refusal::UserDisabled)
        }
        // `not_allowed` は、offline のトークンを使うロールを外された。
        "invalid_grant" | "not_allowed" => Some(Refusal::SignedOut),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_answers_about_the_user_change_the_device() {
        let status = |status, body: &str| OidcError::Status {
            status,
            body: body.into(),
        };
        let grant = |d: &str| format!(r#"{{"error":"invalid_grant","error_description":"{d}"}}"#);
        assert_eq!(
            refusal(&status(400, &grant("User disabled"))),
            Some(Refusal::UserDisabled)
        );
        for d in ["Session not active", "Offline user session not found"] {
            assert_eq!(refusal(&status(400, &grant(d))), Some(Refusal::SignedOut));
        }
        for e in [
            OidcError::Transport("refused".into()),
            status(500, &grant("User disabled")),
            status(401, r#"{"error":"invalid_client"}"#),
            status(400, r#"{"error":"unauthorized_client"}"#),
            status(400, "<html>proxy error</html>"),
        ] {
            assert_eq!(refusal(&e), None, "{e}");
        }
    }
}
