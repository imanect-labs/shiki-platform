//! 利用者がまだ有効かを Keycloak で確かめるときの、台帳の側の手順。
//!
//! Keycloak の設定によっては refresh token が 1 回限りなので、同じ端末の確かめを 1 本に並べる。通信の間に行の
//! ロックや DB の接続を持ち続けないよう、時刻つきの札（`renewing_until`）を使う。失効は札に関係なく書ける。

use authz::Principal;
use storage::db_tenant::begin_tenant_tx;
use zeroize::Zeroizing;

use super::{
    clean_text,
    sealed::{self, Place, Sealed},
    Device, DeviceError, DeviceLedger,
};

/// 札の長さ（秒）。Keycloak への通信の時間切れより長くする。
const LEASE_SECS: i32 = 30;

/// 札を取れたか。
pub enum Renewal {
    Leased(Lease),
    /// 別の要求が確かめている。
    Busy,
    /// 失効・再ログイン待ち・世代の変化で、もう確かめる相手ではない。
    Gone,
}

pub struct Lease {
    pub upstream_token: Zeroizing<String>,
}

impl DeviceLedger {
    /// 確かめを始める。
    pub async fn begin_renewal(&self, device: &Device) -> Result<Renewal, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, &device.tenant).await?;
        let row: Option<Sealed> = sqlx::query_as(
            "UPDATE desktop_device SET renewing_until = now() + make_interval(secs => $5) \
             WHERE tenant_id = $1 AND org = $2 AND device_id = $3 AND generation = $4 \
               AND upstream_sealed IS NOT NULL \
               AND (renewing_until IS NULL OR renewing_until <= now()) \
             RETURNING upstream_sealed, upstream_nonce, encrypted_dek, dek_nonce, key_provider, \
                 enc_version",
        )
        .bind(device.tenant.as_str())
        .bind(&device.org)
        .bind(device.id)
        .bind(device.generation)
        .bind(f64::from(LEASE_SECS))
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(sealed) = row else {
            let now = self.device(&device.tenant, device.id).await?;
            let same = now.is_some_and(|d| {
                d.generation == device.generation && d.revoked_at.is_none() && !d.signed_out
            });
            return Ok(if same { Renewal::Busy } else { Renewal::Gone });
        };
        let upstream_token = sealed::open(&*self.keys, place(device), sealed).await?;
        Ok(Renewal::Leased(Lease { upstream_token }))
    }

    /// 有効だった。新しい本人の情報（と、変わっていれば新しいトークン）を書いて札を返す。
    ///
    /// 確かめている間に失効・登録し直しがあれば何も書かず `false`。
    pub async fn finish_renewal(
        &self,
        device: &Device,
        principal: &Principal,
        new_token: Option<&str>,
        versions: Option<(&str, &str)>,
    ) -> Result<bool, DeviceError> {
        let sealed = match new_token {
            Some(token) => Some(sealed::seal(&*self.keys, place(device), token).await?),
            None => None,
        };
        let mut tx = begin_tenant_tx(&self.db, &device.tenant).await?;
        let updated = sqlx::query(
            "UPDATE desktop_device SET principal = $5, verified_at = now(), last_used_at = now(), \
                 renewing_until = NULL, os_version = coalesce($6, os_version), \
                 app_version = coalesce($7, app_version) \
             WHERE tenant_id = $1 AND org = $2 AND device_id = $3 AND generation = $4 \
               AND upstream_sealed IS NOT NULL",
        )
        .bind(device.tenant.as_str())
        .bind(&device.org)
        .bind(device.id)
        .bind(device.generation)
        .bind(serde_json::to_value(principal).map_err(|_| DeviceError::Corrupt)?)
        .bind(versions.map(|(os, _)| clean_text(os, 80)))
        .bind(versions.map(|(_, app)| clean_text(app, 40)))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if let (1, Some(s)) = (updated, sealed) {
            sqlx::query(
                "UPDATE desktop_device SET upstream_sealed = $5, upstream_nonce = $6, \
                     encrypted_dek = $7, dek_nonce = $8, key_provider = $9, enc_version = $10 \
                 WHERE tenant_id = $1 AND org = $2 AND device_id = $3 AND generation = $4",
            )
            .bind(device.tenant.as_str())
            .bind(&device.org)
            .bind(device.id)
            .bind(device.generation)
            .bind(s.upstream_sealed)
            .bind(s.upstream_nonce)
            .bind(s.encrypted_dek)
            .bind(s.dek_nonce)
            .bind(s.key_provider)
            .bind(s.enc_version)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(updated == 1)
    }

    /// Keycloak に届かなかった。札だけを返す。
    pub async fn abandon_renewal(&self, device: &Device) -> Result<(), DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, &device.tenant).await?;
        sqlx::query(
            "UPDATE desktop_device SET renewing_until = NULL \
             WHERE tenant_id = $1 AND org = $2 AND device_id = $3 AND generation = $4",
        )
        .bind(device.tenant.as_str())
        .bind(&device.org)
        .bind(device.id)
        .bind(device.generation)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Keycloak のログインが切れた。秘密を消して世代を上げ、再ログインを待つ（前のトークンと Web の
    /// セッションは、次の要求から通らない）。
    pub async fn require_login(&self, device: &Device) -> Result<(), DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, &device.tenant).await?;
        sqlx::query(
            "UPDATE desktop_device SET generation = generation + 1, renewing_until = NULL, \
                 refresh_hash = NULL, webview_hash = NULL, upstream_sealed = NULL, \
                 upstream_nonce = NULL, encrypted_dek = NULL, dek_nonce = NULL, \
                 key_provider = NULL, enc_version = NULL \
             WHERE tenant_id = $1 AND org = $2 AND device_id = $3 AND generation = $4 \
               AND revoked_at IS NULL",
        )
        .bind(device.tenant.as_str())
        .bind(&device.org)
        .bind(device.id)
        .bind(device.generation)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

fn place(device: &Device) -> Place<'_> {
    Place {
        table: sealed::DEVICE,
        tenant_id: device.tenant.as_str(),
        org: &device.org,
        id: device.id,
    }
}
