//! 端末に結び付いた Web のセッションの確かめ。
//!
//! 台帳を要求のたびに読むので、端末の失効は、ストアのセッションを探して消さなくても次の要求から効く。

use std::time::Duration;

use authz::TenantId;
use chrono::{TimeDelta, Utc};
use device::{Device, DeviceState};

use super::{
    renew::{renew, Ask},
    DeviceApiError, DeviceRuntime,
};
use crate::{
    error::ApiError,
    session::{DeviceBinding, SessionRecord},
    state::AppState,
};

/// 利用者の確かめ直しの間隔（端末のトークンの長さと同じ）。
const VERIFY_EVERY: TimeDelta = TimeDelta::seconds(device::token::ACCESS_TOKEN_TTL_SECS);

/// 手元の access token が使えるときに、確かめの答えを待つ長さ。
const PATIENCE: Duration = Duration::from_secs(2);

/// セッションが指す端末が今も使えるなら返す。
pub(crate) async fn live_device(
    runtime: &DeviceRuntime,
    tenant: &TenantId,
    binding: &DeviceBinding,
) -> Result<Option<Device>, ApiError> {
    let device = runtime.ledger.device(tenant, binding.id).await?;
    Ok(device.filter(|d| {
        d.generation == binding.generation && runtime.ledger.state_of(d) == DeviceState::Active
    }))
}

/// 端末のセッションを確かめ、必要なら新しくして返す。端末が使えなければセッションを消して 401。
pub(crate) async fn check(
    state: &AppState,
    tenant: &TenantId,
    session_id: &str,
    record: SessionRecord,
    binding: DeviceBinding,
) -> Result<SessionRecord, ApiError> {
    // 端末の機能を閉じた環境に残ったセッションは通さない。
    let Some(runtime) = state.devices.as_deref() else {
        return end(state, tenant, session_id).await;
    };
    let Some(device) = live_device(runtime, tenant, &binding).await? else {
        return end(state, tenant, session_id).await;
    };
    if device.principal.id != record.principal.id {
        tracing::warn!(device_id = %device.id, "セッションの利用者と端末の持ち主が違います");
        return end(state, tenant, session_id).await;
    }

    let now = Utc::now();
    // 端末のセッションは自分の refresh token を持たず、端末の側で新しくする。
    let expiring = |r: &SessionRecord| {
        r.access_expires_at - now.timestamp() <= state.config.session.refresh_leeway_secs
    };
    let fresh_after = now - VERIFY_EVERY;
    if device.verified_at > fresh_after && !expiring(&record) {
        return Ok(record);
    }
    let mut record = record;
    // 並んだ要求は、先に聞いた 1 本の結果に乗る。
    let fresh_after = if expiring(&record) { now } else { fresh_after };
    let ask = renew(
        state,
        runtime,
        device.clone(),
        Ask {
            fresh_after: Some(fresh_after),
            ..Ask::NOW
        },
        None,
    );
    // 手元の access token が使える間は、Keycloak が遅くても画面を長く待たせない（確かめは裏で続く）。
    let mut answer = if expiring(&record) {
        ask.await
    } else {
        tokio::time::timeout(PATIENCE, ask)
            .await
            .unwrap_or(Err(DeviceApiError::TemporarilyUnavailable))
    };
    if matches!(&answer, Ok(r) if r.tokens.is_none()) && expiring(&record) {
        record = state
            .sessions
            .get(tenant, session_id)
            .await?
            .ok_or(ApiError::Unauthorized)?;
        if !expiring(&record) {
            return Ok(record);
        }
        // 先に聞いたのは端末の側（トークンの更新）で、このセッションは新しくなっていない。
        answer = renew(state, runtime, device, Ask::NOW, None).await;
    }
    match answer {
        Ok(renewed) => {
            if let Some(tokens) = renewed.tokens {
                record.access_token = tokens.access_token;
                record.access_expires_at = Utc::now().timestamp() + tokens.expires_in;
                record.principal = renewed.device.principal;
                return save(state, tenant, session_id, record).await;
            }
            Ok(record)
        }
        // Keycloak に届かない間は、手元の access token の期限まで続ける（ふつうのセッションと同じ）。
        Err(DeviceApiError::TemporarilyUnavailable)
            if record.access_expires_at > now.timestamp() =>
        {
            Ok(record)
        }
        Err(DeviceApiError::TemporarilyUnavailable) => {
            Err(ApiError::ServiceUnavailable("端末の確かめ".into()))
        }
        Err(_) => end(state, tenant, session_id).await,
    }
}

/// 消えたセッションを復活させずに書き戻す。
async fn save(
    state: &AppState,
    tenant: &TenantId,
    session_id: &str,
    record: SessionRecord,
) -> Result<SessionRecord, ApiError> {
    let ttl = Duration::from_secs(state.config.session.ttl_secs);
    let kept = state
        .sessions
        .update_if_present(tenant, session_id, &record, ttl)
        .await?;
    if kept {
        Ok(record)
    } else {
        Err(ApiError::Unauthorized)
    }
}

/// セッションを消して 401 を返す。
async fn end(
    state: &AppState,
    tenant: &TenantId,
    session_id: &str,
) -> Result<SessionRecord, ApiError> {
    state.sessions.delete(tenant, session_id).await?;
    Err(ApiError::Unauthorized)
}
