//! 端末の台帳（`desktop_device`・`desktop_device_grant`・`desktop_device_policy`）。
//!
//! どの処理もテナント文脈付きのトランザクション（RLS）で行い、SQL にもテナントの条件を書く。

mod admin;
mod grant;
mod renewal;
mod sealed;

use std::sync::Arc;

use authz::{Principal, TenantId};
use chrono::{DateTime, TimeDelta, Utc};
use secrets::{CryptoError, KeyProvider};
use sqlx::PgPool;
use storage::db_tenant::begin_tenant_tx;
use uuid::Uuid;

pub use admin::{DevicePage, ListState, RevokeReason, RevokedDevice};
pub use grant::{Approved, Login, NewLogin, PendingLogin};
pub use renewal::{Lease, Renewal};

use crate::{handle::Handle, proof::KeyThumbprint};

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    /// コード・引換券・更新用の情報が違う、切れた、使用済み（どれかは相手に教えない）。
    #[error("コードか引換券が使えません")]
    InvalidGrant,
    #[error("組織が PC の登録を止めています")]
    RegistrationDisabled,
    #[error("登録できる台数を超えます")]
    TooManyDevices,
    #[error("この鍵は登録に使えません")]
    KeyInUse,
    #[error("端末の台帳の読み書きに失敗: {0}")]
    Db(#[from] sqlx::Error),
    #[error("端末の台帳の暗号に失敗: {0}")]
    Crypto(#[from] CryptoError),
    #[error("端末の台帳の行を読めません")]
    Corrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Macos,
}

impl Platform {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "windows" => Some(Platform::Windows),
            "macos" => Some(Platform::Macos),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Platform::Windows => "windows",
            Platform::Macos => "macos",
        }
    }
}

/// 登録した PC（秘密を含まない）。
#[derive(Debug, Clone)]
pub struct Device {
    pub tenant: TenantId,
    pub org: String,
    pub id: Uuid,
    pub name: String,
    pub platform: Platform,
    pub os_version: String,
    pub app_version: String,
    pub thumbprint: KeyThumbprint,
    pub generation: i64,
    /// 最後に Keycloak で確かめた本人の情報。
    pub principal: Principal,
    pub registered_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
    pub verified_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    /// 再ログインが要る（Keycloak のログインが切れた）。
    pub signed_out: bool,
}

/// 端末が今使えるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    Active,
    Revoked,
    LoginRequired,
}

#[derive(sqlx::FromRow)]
struct DeviceRow {
    org: String,
    device_id: Uuid,
    user_id: String,
    name: String,
    platform: String,
    os_version: String,
    app_version: String,
    thumbprint: String,
    generation: i64,
    principal: serde_json::Value,
    registered_at: DateTime<Utc>,
    last_used_at: DateTime<Utc>,
    verified_at: DateTime<Utc>,
    revoked_at: Option<DateTime<Utc>>,
    signed_out: bool,
}

impl DeviceRow {
    fn into_device(self, tenant: &TenantId) -> Result<Device, DeviceError> {
        let principal: Principal =
            serde_json::from_value(self.principal).map_err(|_| DeviceError::Corrupt)?;
        // 本人の列と、本人の情報の食い違いは、壊れた行として断る。
        if principal.id != self.user_id {
            return Err(DeviceError::Corrupt);
        }
        Ok(Device {
            tenant: tenant.clone(),
            org: self.org,
            id: self.device_id,
            name: self.name,
            platform: Platform::parse(&self.platform).ok_or(DeviceError::Corrupt)?,
            os_version: self.os_version,
            app_version: self.app_version,
            thumbprint: KeyThumbprint::parse(&self.thumbprint).ok_or(DeviceError::Corrupt)?,
            generation: self.generation,
            principal,
            registered_at: self.registered_at,
            last_used_at: self.last_used_at,
            verified_at: self.verified_at,
            revoked_at: self.revoked_at,
            signed_out: self.signed_out,
        })
    }
}

/// 台帳の読み書き。
#[derive(Clone)]
pub struct DeviceLedger {
    db: PgPool,
    keys: Arc<dyn KeyProvider>,
    max_per_user: i64,
    idle: TimeDelta,
}

impl DeviceLedger {
    /// `max_per_user` は 1 人が登録できる台数、`idle_days` は使わないと再ログインが要る日数。
    pub fn new(db: PgPool, keys: Arc<dyn KeyProvider>, max_per_user: u32, idle_days: u32) -> Self {
        DeviceLedger {
            db,
            keys,
            max_per_user: i64::from(max_per_user),
            idle: TimeDelta::days(i64::from(idle_days)),
        }
    }

    /// 端末を今使えるか。
    pub fn state_of(&self, device: &Device) -> DeviceState {
        if device.revoked_at.is_some() {
            DeviceState::Revoked
        } else if device.signed_out || Utc::now() - device.last_used_at > self.idle {
            DeviceState::LoginRequired
        } else {
            DeviceState::Active
        }
    }

    /// 端末を id で読む（失効した行も返す。使えるかは [`Self::state_of`] で見る）。
    pub async fn device(&self, tenant: &TenantId, id: Uuid) -> Result<Option<Device>, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        // org-sql: allow(端末の id はテナントの中で一意で、組織は行から決まる)
        let row: Option<DeviceRow> = sqlx::query_as(
            "SELECT org, device_id, user_id, name, platform, os_version, app_version, thumbprint, \
                    generation, principal, registered_at, last_used_at, verified_at, revoked_at, \
                    (refresh_hash IS NULL) AS signed_out \
             FROM desktop_device WHERE tenant_id = $1 AND device_id = $2",
        )
        .bind(tenant.as_str())
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.map(|r| r.into_device(tenant)).transpose()
    }

    /// 更新用の情報が、この端末の今のものか。
    pub async fn refresh_token_matches(
        &self,
        device: &Device,
        token: &Handle,
    ) -> Result<bool, DeviceError> {
        self.secret_matches(device, token, SecretKind::Refresh)
            .await
    }

    /// WebView に入れた Cookie が、この端末の今のものか。
    pub async fn webview_token_matches(
        &self,
        device: &Device,
        token: &Handle,
    ) -> Result<bool, DeviceError> {
        self.secret_matches(device, token, SecretKind::Webview)
            .await
    }

    async fn secret_matches(
        &self,
        device: &Device,
        token: &Handle,
        kind: SecretKind,
    ) -> Result<bool, DeviceError> {
        if token.tenant != device.tenant {
            return Ok(false);
        }
        let mut tx = begin_tenant_tx(&self.db, &device.tenant).await?;
        // org-sql: allow(読み終えた端末の行を id で引き直す)
        let matches: Option<bool> = sqlx::query_scalar(
            "SELECT coalesce(CASE WHEN $4 THEN webview_hash ELSE refresh_hash END = $3, false) \
             FROM desktop_device WHERE tenant_id = $1 AND device_id = $2 AND generation = $5",
        )
        .bind(device.tenant.as_str())
        .bind(device.id)
        .bind(token.hash())
        .bind(matches!(kind, SecretKind::Webview))
        .bind(device.generation)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(matches == Some(true))
    }

    /// WebView が端末を示すための Cookie の値を作り直す（前の値は使えなくなる）。
    pub async fn issue_webview_token(&self, device: &Device) -> Result<Handle, DeviceError> {
        let token = Handle::generate(&device.tenant);
        let mut tx = begin_tenant_tx(&self.db, &device.tenant).await?;
        // org-sql: allow(読み終えた端末の行を id で更新する)
        let updated = sqlx::query(
            "UPDATE desktop_device SET webview_hash = $4, last_used_at = now() \
             WHERE tenant_id = $1 AND device_id = $2 AND generation = $3 AND revoked_at IS NULL",
        )
        .bind(device.tenant.as_str())
        .bind(device.id)
        .bind(device.generation)
        .bind(token.hash())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        if updated == 0 {
            return Err(DeviceError::InvalidGrant);
        }
        Ok(token)
    }
}

#[derive(Clone, Copy)]
enum SecretKind {
    Refresh,
    Webview,
}

/// 台帳に書く自由な文字列を、長さで切り、制御文字を除く（表示とログのため）。
fn clean_text(value: &str, max_chars: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}
