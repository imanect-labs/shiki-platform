//! 利用者がまだ有効かを Keycloak で確かめるときの、台帳の側の手順。
//!
//! Keycloak の設定によっては refresh token が 1 回限りなので、同じ端末の確かめを 1 本に並べる。通信の間に行の
//! ロックや DB の接続を持ち続けないよう、時刻つきの札（`renewing_until`）を使う。失効は札に関係なく書ける。

use authz::{Principal, TenantId};
use chrono::{DateTime, Utc};
use secrets::CryptoError;
use storage::db_tenant::{begin_cross_tenant_tx, begin_tenant_tx};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    clean_text,
    sealed::{self, Place, Sealed},
    Device, DeviceError, DeviceLedger,
};

/// 札の長さ（秒）。Keycloak への通信の時間切れより長くする。
const LEASE_SECS: i32 = 30;
/// Keycloak に届かなかった後、次に聞くまで空ける長さ（秒）。
const RETRY_AFTER_SECS: i32 = 2;

/// 札を取れたか。
pub enum Renewal {
    Leased(Lease),
    /// 別の要求が確かめている（か、確かめ終えた）。
    Busy,
    /// 失効・再ログイン待ち・世代の変化で、もう確かめる相手ではない。
    Gone,
}

pub struct Lease {
    pub upstream_token: Zeroizing<String>,
}

impl DeviceLedger {
    /// 確かめを始める。`fresh_after` より後に確かめ済みなら、札を渡さず [`Renewal::Busy`]（読み直せば足りる）。
    pub async fn begin_renewal(
        &self,
        device: &Device,
        fresh_after: Option<DateTime<Utc>>,
    ) -> Result<Renewal, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, &device.tenant).await?;
        let row: Option<Sealed> = sqlx::query_as(
            "UPDATE desktop_device SET renewing_until = now() + make_interval(secs => $5) \
             WHERE tenant_id = $1 AND org = $2 AND device_id = $3 AND generation = $4 \
               AND upstream_sealed IS NOT NULL \
               AND (renewing_until IS NULL OR renewing_until <= now()) \
               AND ($6::timestamptz IS NULL OR verified_at <= $6) \
             RETURNING upstream_sealed, upstream_nonce, encrypted_dek, dek_nonce, key_provider, \
                 enc_version",
        )
        .bind(device.tenant.as_str())
        .bind(&device.org)
        .bind(device.id)
        .bind(device.generation)
        .bind(f64::from(LEASE_SECS))
        .bind(fresh_after)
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
        match sealed::open(&*self.keys, place(device), sealed).await {
            Ok(upstream_token) => Ok(Renewal::Leased(Lease { upstream_token })),
            // マスターキーが替わった。待っても開けるようにはならないので、登録し直してもらう。
            Err(CryptoError::Decrypt) => {
                tracing::warn!(device_id = %device.id, "端末の封を開けられません（再ログインを求める）");
                self.require_login(device).await?;
                Ok(Renewal::Gone)
            }
            Err(e) => {
                self.abandon_renewal(device).await?;
                Err(e.into())
            }
        }
    }

    /// 有効だった。新しい本人の情報（と、変わっていれば新しいトークン）を書いて札を返す。
    ///
    /// 確かめている間に失効・登録し直しがあれば何も書かず `false`。`used` は端末が使われたための確かめか（サーバーが
    /// 自分で行う確かめでは `false`。使っていない端末の 90 日の数えを延ばさない）。
    pub async fn finish_renewal(
        &self,
        device: &Device,
        principal: &Principal,
        new_token: Option<&str>,
        versions: Option<(&str, &str)>,
        used: bool,
    ) -> Result<bool, DeviceError> {
        let sealed = match new_token {
            Some(token) => Some(sealed::seal(&*self.keys, place(device), token).await?),
            None => None,
        };
        let mut tx = begin_tenant_tx(&self.db, &device.tenant).await?;
        let updated = sqlx::query(
            "UPDATE desktop_device SET principal = $5, verified_at = now(), \
                 last_used_at = CASE WHEN $8 THEN now() ELSE last_used_at END, \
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
        .bind(used)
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

    /// しばらく確かめていない利用者を `limit` 人まで選び、1 人につき端末を 1 台返す（全テナント）。
    ///
    /// 順は毎回変える。古い順にすると、確かめに失敗し続ける人が前に残り、後ろの人まで回らない。
    ///
    /// 端末からの要求が無い間に利用者が無効になっても気づくための、サーバーの定期の確かめに使う。
    pub async fn unverified_owners(
        &self,
        older_than: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<(TenantId, Uuid)>, DeviceError> {
        let mut tx = begin_cross_tenant_tx(&self.db, "desktop_device_watch").await?;
        // querylint: allow(scope) 全テナントを見回る保守処理。読むのは端末の id だけで、確かめはテナントごとに行う
        let rows: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT tenant_id, (array_agg(device_id ORDER BY verified_at DESC))[1] \
             FROM desktop_device \
             WHERE revoked_at IS NULL AND upstream_sealed IS NOT NULL AND last_used_at > $2 \
             GROUP BY tenant_id, user_id HAVING max(verified_at) < $1 \
             ORDER BY random() LIMIT $3",
        )
        .bind(older_than)
        .bind(Utc::now() - self.idle)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.into_iter()
            .map(|(tenant, id)| {
                let tenant = TenantId::parse(tenant).map_err(|_| DeviceError::Corrupt)?;
                Ok((tenant, id))
            })
            .collect()
    }

    /// 期限の切れた確認待ち・コード・引換券を、封をしたトークンごと消す（全テナント）。
    pub async fn purge_expired(&self) -> Result<(), DeviceError> {
        let mut tx = begin_cross_tenant_tx(&self.db, "desktop_device_purge").await?;
        // tenant-sql: allow(期限切れの片付けは全テナントでまとめて行う)
        // querylint: allow(scope) 期限切れの片付けは全テナントでまとめて行う
        sqlx::query("DELETE FROM desktop_device_grant WHERE expires_at <= now()")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Keycloak に届かなかった。少しの間だけ次の確かめを待たせる（並んだ要求が続けて聞きに行かない）。
    pub async fn abandon_renewal(&self, device: &Device) -> Result<(), DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, &device.tenant).await?;
        sqlx::query(
            "UPDATE desktop_device SET renewing_until = now() + make_interval(secs => $5) \
             WHERE tenant_id = $1 AND org = $2 AND device_id = $3 AND generation = $4",
        )
        .bind(device.tenant.as_str())
        .bind(&device.org)
        .bind(device.id)
        .bind(device.generation)
        .bind(f64::from(RETRY_AFTER_SECS))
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
                 refresh_hash = NULL, upstream_sealed = NULL, \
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

    /// 利用者の、使えるままの全端末を再ログイン待ちにする（登録は残る）。
    pub async fn require_login_for_user(
        &self,
        tenant: &TenantId,
        user_id: &str,
    ) -> Result<(), DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        // org-sql: allow(利用者の全部のログインを切るので、どの組織で登録した端末も対象にする)
        sqlx::query(
            "UPDATE desktop_device SET generation = generation + 1, renewing_until = NULL, \
                 refresh_hash = NULL, upstream_sealed = NULL, \
                 upstream_nonce = NULL, encrypted_dek = NULL, dek_nonce = NULL, \
                 key_provider = NULL, enc_version = NULL \
             WHERE tenant_id = $1 AND user_id = $2 AND revoked_at IS NULL",
        )
        .bind(tenant.as_str())
        .bind(user_id)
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
