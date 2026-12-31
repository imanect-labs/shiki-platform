//! 端末の持ち主がまだ有効かを Keycloak で確かめる。
//!
//! Keycloak は、利用者を無効にしたり消したりしても backchannel logout を送らない（26.2.5 で確かめた）。通知を
//! 待たず、台帳に封をして持つ offline のトークンで refresh して確かめる。
//!
//! - 無効（`User disabled`）→ その人の全テナントの端末と Web のセッションを止める。Keycloak で有効に戻しても戻らない。
//! - それ以外の `invalid_grant`（消えた・ログインが切れた）→ この端末を再ログイン待ちにする。
//! - Keycloak に届かない・サーバーの設定の誤り → 端末の状態は変えず、一時的な失敗にする。

use std::time::Duration;

use authz::{Principal, TenantId};
use chrono::{DateTime, Utc};
use device::{Device, DeviceState, Renewal, RevokeReason};
use serde_json::json;
use storage::audit::{AuditAction, Decision};
use tracing::Instrument as _;

use super::{audit, audit_owner_revoked, owner_context, DeviceApiError, DeviceRuntime};
use crate::{
    extract::{resolve_org, resolve_tenant_id},
    middleware::claims,
    oidc::{self, OidcError, TokenResponse},
    state::AppState,
};

/// Keycloak を待つ長さ（台帳の札の 30 秒より短くする）。
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(15);
/// 無効になった利用者を台帳に書けなかったときの、間隔と回数（10 分）。
const STOP_EVERY: Duration = Duration::from_secs(5);
const STOP_TRIES: usize = 120;
/// 別の要求が確かめている間に見直す間隔と回数（合わせて約 5 秒）。
const BUSY_POLL: Duration = Duration::from_millis(200);
const BUSY_TRIES: u32 = 25;

pub(crate) struct Renewed {
    pub device: Device,
    /// 自分で確かめたときの、本人の新しいトークン。別の要求の結果に乗ったときは `None`。
    pub tokens: Option<TokenResponse>,
}

/// 確かめ方。
#[derive(Clone, Copy)]
pub(crate) struct Ask<'a> {
    /// これより後に確かめ済みの端末は、Keycloak へ聞かずに返す。
    pub fresh_after: Option<DateTime<Utc>>,
    /// アプリが知らせた OS とアプリの版。
    pub versions: Option<(&'a str, &'a str)>,
    /// 端末が使われたための確かめか（定期の見回りでは `false`）。
    pub used: bool,
}

impl Ask<'_> {
    /// 必ず聞く。
    pub(crate) const NOW: Ask<'static> = Ask {
        fresh_after: None,
        versions: None,
        used: true,
    };
}

/// 利用者を確かめ、台帳の本人の情報を新しくする。
pub(crate) async fn renew(
    state: &AppState,
    runtime: &DeviceRuntime,
    device: Device,
    ask: Ask<'_>,
    trace_id: Option<&str>,
) -> Result<Renewed, DeviceApiError> {
    let fresh_after = ask.fresh_after;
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
                let (state, versions, used) = (
                    state.clone(),
                    ask.versions
                        .map(|(os, app)| (os.to_owned(), app.to_owned())),
                    ask.used,
                );
                let trace_id = trace_id.map(str::to_owned);
                let work = async move {
                    let runtime = state
                        .devices
                        .as_deref()
                        .ok_or(DeviceApiError::TemporarilyUnavailable)?;
                    let ask = Ask {
                        fresh_after: None,
                        versions: versions.as_ref().map(|(o, a)| (o.as_str(), a.as_str())),
                        used,
                    };
                    let token = &lease.upstream_token;
                    let trace_id = trace_id.as_deref();
                    ask_keycloak(&state, runtime, device, token, ask, trace_id).await
                };
                return tokio::spawn(work.in_current_span())
                    .await
                    .unwrap_or(Err(DeviceApiError::TemporarilyUnavailable));
            }
            // 見回りは待たない（ほかの要求が、いま確かめている）。
            Renewal::Busy if !ask.used => {
                return Ok(Renewed {
                    device,
                    tokens: None,
                })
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

/// 利用者を確かめられなかった理由。
pub(crate) enum Unconfirmed {
    Disabled,
    /// 消えた・ログインが切れた・offline のトークンを使えなくなった。
    SignedOut,
    /// 組織かテナントを移った。
    Moved,
    TenantRetired,
    /// Keycloak に届かない・サーバーの設定の誤り。利用者については何も分からない。
    Unreachable,
}

/// offline のトークンで、利用者が今も有効で、同じテナントと組織にいるかを Keycloak に確かめる。
pub(crate) async fn confirm_user(
    state: &AppState,
    tenant: &TenantId,
    org: &str,
    user_id: &str,
    upstream_token: &str,
) -> Result<(Principal, TokenResponse), Unconfirmed> {
    let answer = tokio::time::timeout(
        UPSTREAM_TIMEOUT,
        oidc::refresh_tokens(&state.http, &state.config.auth, upstream_token),
    )
    .await
    .unwrap_or_else(|_| Err(OidcError::Transport("時間切れ".into())));
    let tokens = answer.map_err(|e| match refusal(&e) {
        Some(Refusal::UserDisabled) => Unconfirmed::Disabled,
        Some(Refusal::SignedOut) => Unconfirmed::SignedOut,
        None => {
            // 上流の文をそのまま残さず、種類だけを残す。
            let status = match &e {
                OidcError::Status { status, .. } => Some(*status),
                _ => None,
            };
            tracing::warn!(?status, "端末の持ち主を Keycloak で確かめられません");
            Unconfirmed::Unreachable
        }
    })?;
    // Keycloak から直接受け取ったトークンなので、署名は見ない（セッションの更新と同じ）。
    let auth = &state.config.auth;
    let principal = claims::decode_claims_insecure(&tokens.access_token)
        .ok()
        .and_then(|c| claims::principal_from_claims(c).ok())
        .filter(|p| {
            p.id == user_id
                && resolve_tenant_id(p, auth).is_ok_and(|t| t == *tenant)
                && resolve_org(p, tenant.as_str(), auth) == org
        })
        .ok_or(Unconfirmed::Moved)?;
    crate::routes::auth::refuse_retired_tenant(state, tenant)
        .await
        .map_err(|_| Unconfirmed::TenantRetired)?;
    Ok((principal, tokens))
}

async fn ask_keycloak(
    state: &AppState,
    runtime: &DeviceRuntime,
    device: Device,
    upstream_token: &str,
    ask: Ask<'_>,
    trace_id: Option<&str>,
) -> Result<Renewed, DeviceApiError> {
    let user_id = &device.principal.id;
    let confirmed = confirm_user(state, &device.tenant, &device.org, user_id, upstream_token).await;
    let reason = match confirmed {
        Ok((principal, tokens)) => {
            let rotated = tokens
                .refresh_token
                .as_deref()
                .filter(|t| *t != upstream_token);
            if !runtime
                .ledger
                .finish_renewal(&device, &principal, rotated, ask.versions, ask.used)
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
            return Ok(Renewed {
                device,
                tokens: Some(tokens),
            });
        }
        Err(Unconfirmed::Disabled) => {
            stop_disabled_user(state, runtime, &device.tenant, user_id, trace_id).await?;
            return Err(DeviceApiError::DeviceRevoked);
        }
        Err(Unconfirmed::Unreachable) => {
            runtime.ledger.abandon_renewal(&device).await?;
            return Err(DeviceApiError::TemporarilyUnavailable);
        }
        Err(Unconfirmed::SignedOut) => "keycloak_session_ended",
        // 登録したときの組織の決まりで使い続けさせず、登録し直してもらう。
        Err(Unconfirmed::Moved) => "membership_changed",
        Err(Unconfirmed::TenantRetired) => "tenant_retired",
    };
    sign_out(state, runtime, &device, reason, trace_id).await
}

/// 無効になった人の全端末と Web のセッションを、どのテナントのものも止める。
///
/// 台帳への記録は全テナントで 1 回に確定する。書けなければ、確かめたテナントの分だけでも止め、残りは裏で書けるまで
/// 試す（利用者が先に有効に戻されても、無効だったことを失わない）。
pub(crate) async fn stop_disabled_user(
    state: &AppState,
    runtime: &DeviceRuntime,
    tenant: &TenantId,
    user_id: &str,
    trace_id: Option<&str>,
) -> Result<(), DeviceApiError> {
    let reason = RevokeReason::UserDisabled;
    let everywhere = runtime.ledger.revoke_subject(user_id, reason).await;
    let sessions = state.sessions.delete_by_subject(user_id).await;
    match everywhere {
        Ok(revoked) => audit_owner_revoked(state, &revoked, reason, trace_id).await,
        Err(e) => {
            tracing::error!(error = %e, "無効になった利用者の端末を、全テナントでは止められません（裏で続ける）");
            tokio::spawn(keep_stopping(state.clone(), user_id.to_owned()));
            let here = runtime.ledger.revoke_user(tenant, user_id, reason).await?;
            audit_owner_revoked(state, &here, reason, trace_id).await;
        }
    }
    sessions?;
    Ok(())
}

/// [`stop_disabled_user`] の続き。全テナントで止められるまで試す。
async fn keep_stopping(state: AppState, user_id: String) {
    let Some(runtime) = state.devices.as_deref() else {
        return;
    };
    let reason = RevokeReason::UserDisabled;
    for _ in 0..STOP_TRIES {
        tokio::time::sleep(STOP_EVERY).await;
        if let Ok(revoked) = runtime.ledger.revoke_subject(&user_id, reason).await {
            audit_owner_revoked(&state, &revoked, reason, None).await;
            return;
        }
    }
    tracing::error!("無効になった利用者の端末を、全テナントでは止められませんでした");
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
