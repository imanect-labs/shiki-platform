//! Shiki Desktop の端末（PC）と API の間をつなぐ層（契約: docs/auth/desktop-device-protocol.md）。
//!
//! - [`DeviceRuntime`] — 台帳とトークンの鍵。`device.enabled` が無ければ `AppState::devices` は `None` で、
//!   端末のルートは配線されない。
//! - [`renew`] — 利用者がまだ有効かを Keycloak で確かめる。
//! - [`stop`] — 利用者を止める。
//! - [`watch`] — 端末からの要求が無くても、利用者が無効になったことに気づくための見回り。
//! - [`session`] — 端末に結び付いた Web のセッションの確かめ。

pub mod error;
pub mod renew;
pub mod session;
pub(crate) mod stop;
pub mod watch;

use std::sync::Arc;

use authz::AuthContext;
use device::{Device, DeviceLedger, RevokedDevice, TokenKey};
use serde_json::{json, Value};
use storage::audit::{AuditAction, AuditEntry, Decision};

use crate::{
    config::{AppConfig, ConfigError},
    state::AppState,
};

pub use error::DeviceApiError;

pub struct DeviceRuntime {
    pub ledger: DeviceLedger,
    pub token_key: TokenKey,
    /// ブラウザとアプリから見た origin（末尾の `/` なし）。トークンの発行元でもある。
    pub origin: String,
}

impl DeviceRuntime {
    /// 設定と鍵から組む。`device.enabled` でなければ `None`。
    pub fn from_config(
        config: &AppConfig,
        db: sqlx::PgPool,
        keys: Option<&Arc<dyn secrets::KeyProvider>>,
    ) -> Result<Option<Arc<Self>>, ConfigError> {
        if !config.device.enabled {
            return Ok(None);
        }
        let invalid = |m: &str| ConfigError::Invalid(format!("device: {m}"));
        // 足りない構成は設定の検証が起動の前に止める（ここは念のため）。
        let origin = config.device.origin();
        let origin = origin.ok_or_else(|| invalid("public_origin が要ります"))?;
        let keys = keys.ok_or_else(|| invalid("マスターキーが要ります"))?;
        let path = config.secrets.master_key_file.as_deref();
        let master_key = path
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|raw| secrets::decode_key_material(&raw).ok())
            .ok_or_else(|| invalid("マスターキーを読めません"))?;
        let token_key = TokenKey::derive_from_master(&master_key)
            .map_err(|_| invalid("トークンの鍵を作れません"))?;
        Ok(Some(Arc::new(DeviceRuntime {
            ledger: DeviceLedger::new(
                db,
                Arc::clone(keys),
                config.device.max_per_user,
                config.device.idle_days,
            ),
            token_key,
            origin,
        })))
    }
}

/// 端末の持ち主の文脈。
pub(crate) fn owner_context(device: &Device) -> AuthContext {
    AuthContext::new(
        device.principal.clone(),
        device.org.clone(),
        device.tenant.clone(),
    )
}

/// 端末の操作を監査に残す（書けなくても操作の結果は変えず、error のログに残す）。
pub(crate) async fn audit(
    state: &AppState,
    ctx: &AuthContext,
    action: AuditAction,
    device_id: &str,
    decision: Decision,
    trace_id: Option<&str>,
    metadata: Value,
) {
    let entry = AuditEntry {
        action,
        object_type: "desktop_device",
        object_id: device_id,
        decision,
        trace_id,
        metadata,
    };
    if let Err(e) = state.audit.record(ctx, entry).await {
        tracing::error!(error = %e, action = action.as_str(), "端末の監査を書けません");
    }
}

/// 失効を監査に残す。`ctx` は失効させた人（自動の失効では端末の持ち主）。
pub(crate) async fn audit_revoked(
    state: &AppState,
    ctx: &AuthContext,
    revoked: &[RevokedDevice],
    reason: device::RevokeReason,
    trace_id: Option<&str>,
) {
    for d in revoked {
        // 監査は組織ごとに引くので、端末を登録した組織に残す。
        let Ok(tenant) = authz::TenantId::parse(d.tenant_id.as_str()) else {
            continue;
        };
        let ctx = AuthContext::new(ctx.principal().clone(), d.org.clone(), tenant);
        audit(
            state,
            &ctx,
            AuditAction::DeviceRevoke,
            &d.device_id.to_string(),
            Decision::Allow,
            trace_id,
            json!({ "owner": d.user_id, "reason": reason.as_str() }),
        )
        .await;
    }
}

/// 利用者を止めたことによる失効を監査に残す。主体は端末の持ち主（自動の失効で、止めた人はいない）。
pub(crate) async fn audit_owner_revoked(
    state: &AppState,
    revoked: &[RevokedDevice],
    reason: device::RevokeReason,
    trace_id: Option<&str>,
) {
    for d in revoked {
        let Ok(tenant) = authz::TenantId::parse(d.tenant_id.as_str()) else {
            continue;
        };
        // Keycloak の答えは利用者の id しか持たないので、id だけで組む。
        let owner = authz::Principal {
            kind: authz::PrincipalKind::User,
            id: d.user_id.clone(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(d.tenant_id.clone()),
        };
        let ctx = AuthContext::new(owner, d.org.clone(), tenant);
        audit_revoked(state, &ctx, std::slice::from_ref(d), reason, trace_id).await;
    }
}
