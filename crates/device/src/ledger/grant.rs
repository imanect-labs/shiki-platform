//! 1 回限りのもの: 登録の確認待ち → 登録のコード → 端末の行、と、Web のセッションの引換券。

use authz::{Principal, TenantId};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use storage::db_tenant::begin_tenant_tx;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    admin::policy,
    clean_text,
    sealed::{self, Place, Sealed},
    Device, DeviceError, DeviceLedger, DeviceState, Platform,
};
use crate::{handle::Handle, proof::KeyThumbprint};

/// 本人の確認を待つ長さ（秒）。
const PENDING_TTL_SECS: i32 = 600;
/// コードを使い切ってから、台帳に書くまでの長さ（秒）。Keycloak への通信の時間切れより長くする。
const CLAIM_TTL_SECS: i32 = 120;
/// 登録のコードと引換券の有効な長さ（秒）。
pub const GRANT_TTL_SECS: i32 = 60;

/// アプリがログインの始めに渡したもの。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub redirect_uri: String,
    pub state: String,
    pub code_challenge: String,
    pub thumbprint: String,
    pub device_name: String,
    pub platform: Platform,
}

/// Keycloak のログインを終えた、登録の前の状態。
pub struct NewLogin<'a> {
    pub tenant: &'a TenantId,
    pub org: &'a str,
    pub principal: &'a Principal,
    /// Keycloak の offline の refresh token。
    pub upstream_token: &'a str,
    pub login: &'a Login,
}

/// 確認の画面に出すもの。
#[derive(Debug, Clone)]
pub struct PendingLogin {
    pub org: String,
    pub principal: Principal,
    pub login: Login,
}

/// 本人が登録を認めた。コードをアプリの待ち受けへ返す。
pub struct Approved {
    pub login: Login,
    pub code: Handle,
}

/// 使い切った登録のコードの中身。
pub struct Consumed {
    grant_id: Uuid,
    pub tenant: TenantId,
    pub org: String,
    pub principal: Principal,
    pub login: Login,
    pub upstream_token: Zeroizing<String>,
}

#[derive(Serialize, Deserialize)]
struct Registration {
    principal: Principal,
    login: Login,
}

#[derive(sqlx::FromRow)]
struct CodeRow {
    org: String,
    grant_id: Uuid,
    registration: serde_json::Value,
    #[sqlx(flatten)]
    sealed: Sealed,
}

#[derive(sqlx::FromRow)]
struct ExistingRow {
    device_id: Uuid,
    user_id: String,
    revoked: bool,
}

impl DeviceLedger {
    /// 組織が登録を許し、台数に空きがあるか（登録のときにもう一度、ロックの中で確かめる）。
    pub async fn check_can_register(
        &self,
        tenant: &TenantId,
        org: &str,
        user_id: &str,
        thumbprint: &str,
    ) -> Result<(), DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        let got = self
            .registrable(&mut tx, tenant, org, user_id, thumbprint)
            .await;
        tx.commit().await?;
        got.map(|_| ())
    }

    /// 同じ人が同じ鍵で登録した端末があれば、その id を返す（登録し直し）。
    async fn registrable(
        &self,
        tx: &mut PgConnection,
        tenant: &TenantId,
        org: &str,
        user_id: &str,
        thumbprint: &str,
    ) -> Result<Option<Uuid>, DeviceError> {
        if !policy(tx, tenant, org).await? {
            return Err(DeviceError::RegistrationDisabled);
        }
        // org-sql: allow(鍵はテナントの中で 1 台だけに使える)
        let existing: Option<ExistingRow> = sqlx::query_as(
            "SELECT device_id, user_id, (revoked_at IS NOT NULL) AS revoked \
             FROM desktop_device WHERE tenant_id = $1 AND thumbprint = $2",
        )
        .bind(tenant.as_str())
        .bind(thumbprint)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(row) = existing {
            return if row.user_id == user_id && !row.revoked {
                Ok(Some(row.device_id))
            } else {
                Err(DeviceError::KeyInUse)
            };
        }
        // org-sql: allow(台数の上限は、組織を移っても 1 人で数える)
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM desktop_device \
             WHERE tenant_id = $1 AND user_id = $2 AND revoked_at IS NULL",
        )
        .bind(tenant.as_str())
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        if count >= self.max_per_user {
            return Err(DeviceError::TooManyDevices);
        }
        Ok(None)
    }

    /// ログインを終えた人を、確認待ちにする。返した値はブラウザの Cookie にだけ置く。
    pub async fn begin_registration(&self, new: NewLogin<'_>) -> Result<Handle, DeviceError> {
        let handle = Handle::generate(new.tenant);
        let grant_id = Uuid::new_v4();
        let sealed = sealed::seal(
            &*self.keys,
            Place {
                table: sealed::GRANT,
                tenant_id: new.tenant.as_str(),
                org: new.org,
                id: grant_id,
            },
            new.upstream_token,
        )
        .await?;
        let registration = serde_json::to_value(Registration {
            principal: new.principal.clone(),
            login: Login {
                device_name: clean_text(&new.login.device_name, 80),
                ..new.login.clone()
            },
        })
        .map_err(|_| DeviceError::Corrupt)?;
        let mut tx = begin_tenant_tx(&self.db, new.tenant).await?;
        delete_expired(&mut tx, new.tenant).await?;
        sqlx::query(
            "INSERT INTO desktop_device_grant (tenant_id, org, grant_id, kind, user_id, secret_hash, \
                 thumbprint, expires_at, registration, upstream_sealed, upstream_nonce, \
                 encrypted_dek, dek_nonce, key_provider, enc_version) \
             VALUES ($1, $2, $3, 'pending', $4, $5, $6, now() + make_interval(secs => $7), \
                 $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(new.tenant.as_str())
        .bind(new.org)
        .bind(grant_id)
        .bind(&new.principal.id)
        .bind(handle.hash())
        .bind(&new.login.thumbprint)
        .bind(f64::from(PENDING_TTL_SECS))
        .bind(registration)
        .bind(sealed.upstream_sealed)
        .bind(sealed.upstream_nonce)
        .bind(sealed.encrypted_dek)
        .bind(sealed.dek_nonce)
        .bind(sealed.key_provider)
        .bind(sealed.enc_version)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(handle)
    }

    /// 確認待ちの内容を読む。
    pub async fn pending(&self, handle: &Handle) -> Result<PendingLogin, DeviceError> {
        self.registration(handle, "pending").await
    }

    /// 登録のコードの内容を、使わずに読む（登録を断ったときの監査に、誰のコードかを残すため）。
    pub async fn code_owner(&self, code: &Handle) -> Result<PendingLogin, DeviceError> {
        self.registration(code, "code").await
    }

    async fn registration(
        &self,
        handle: &Handle,
        kind: &'static str,
    ) -> Result<PendingLogin, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, &handle.tenant).await?;
        // org-sql: allow(秘密のハッシュで 1 行に決まり、組織は行から決まる)
        let row: Option<(String, serde_json::Value)> = sqlx::query_as(
            "SELECT org, registration FROM desktop_device_grant \
             WHERE tenant_id = $1 AND secret_hash = $2 AND kind = $3 AND expires_at > now()",
        )
        .bind(handle.tenant.as_str())
        .bind(handle.hash())
        .bind(kind)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let (org, registration) = row.ok_or(DeviceError::InvalidGrant)?;
        let r = parse_registration(registration)?;
        Ok(PendingLogin {
            org,
            principal: r.principal,
            login: r.login,
        })
    }

    /// 本人が認めた。確認待ちを、60 秒・1 回限りのコードに替える。
    pub async fn approve(&self, handle: &Handle) -> Result<Approved, DeviceError> {
        let code = Handle::generate(&handle.tenant);
        let mut tx = begin_tenant_tx(&self.db, &handle.tenant).await?;
        // org-sql: allow(秘密のハッシュで 1 行に決まり、組織は行から決まる)
        let registration: Option<serde_json::Value> = sqlx::query_scalar(
            "UPDATE desktop_device_grant \
             SET kind = 'code', secret_hash = $3, expires_at = now() + make_interval(secs => $4) \
             WHERE tenant_id = $1 AND secret_hash = $2 AND kind = 'pending' AND expires_at > now() \
             RETURNING registration",
        )
        .bind(handle.tenant.as_str())
        .bind(handle.hash())
        .bind(code.hash())
        .bind(f64::from(GRANT_TTL_SECS))
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let r = parse_registration(registration.ok_or(DeviceError::InvalidGrant)?)?;
        Ok(Approved {
            login: r.login,
            code,
        })
    }

    /// 本人がやめた。確認待ちを、封をしたトークンごと消す。
    pub async fn deny(&self, handle: &Handle) -> Result<Login, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, &handle.tenant).await?;
        // org-sql: allow(秘密のハッシュで 1 行に決まり、組織は行から決まる)
        let registration: Option<serde_json::Value> = sqlx::query_scalar(
            "DELETE FROM desktop_device_grant \
             WHERE tenant_id = $1 AND secret_hash = $2 AND kind = 'pending' AND expires_at > now() \
             RETURNING registration",
        )
        .bind(handle.tenant.as_str())
        .bind(handle.hash())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(parse_registration(registration.ok_or(DeviceError::InvalidGrant)?)?.login)
    }

    /// コードを使い切り、登録しようとしている人と PC を返す。鍵か PKCE が違えば断る（そのときも使い切る）。
    ///
    /// この後、利用者が今も有効かを Keycloak で確かめてから [`Self::register`] を呼ぶ。行は「登録の途中」として
    /// 残し、その間に利用者が止められたら（[`Self::revoke_subject`] が消す）、登録を断る。
    pub async fn consume_code(
        &self,
        code: &Handle,
        code_verifier: &str,
        thumbprint: &KeyThumbprint,
    ) -> Result<Consumed, DeviceError> {
        let tenant = &code.tenant;
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        // org-sql: allow(秘密のハッシュで 1 行に決まり、組織は行から決まる)
        let row: Option<CodeRow> = sqlx::query_as(
            "UPDATE desktop_device_grant \
             SET kind = 'claimed', expires_at = now() + make_interval(secs => $3) \
             WHERE tenant_id = $1 AND secret_hash = $2 AND kind = 'code' AND expires_at > now() \
             RETURNING org, grant_id, registration, upstream_sealed, upstream_nonce, encrypted_dek, \
                 dek_nonce, key_provider, enc_version",
        )
        .bind(tenant.as_str())
        .bind(code.hash())
        .bind(f64::from(CLAIM_TTL_SECS))
        .fetch_optional(&mut *tx)
        .await?;
        // ここで確定する。この後で断っても、同じコードは二度と通らない。
        tx.commit().await?;
        let row = row.ok_or(DeviceError::InvalidGrant)?;
        let Registration { principal, login } = parse_registration(row.registration)?;
        let mut consumed = Consumed {
            grant_id: row.grant_id,
            tenant: tenant.clone(),
            org: row.org,
            principal,
            login,
            upstream_token: Zeroizing::default(),
        };
        let login = &consumed.login;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier.as_bytes()));
        if challenge != login.code_challenge || thumbprint.as_str() != login.thumbprint {
            self.discard(&consumed).await?;
            return Err(DeviceError::InvalidGrant);
        }
        let place = Place {
            table: sealed::GRANT,
            tenant_id: tenant.as_str(),
            org: &consumed.org,
            id: row.grant_id,
        };
        consumed.upstream_token = sealed::open(&*self.keys, place, row.sealed).await?;
        Ok(consumed)
    }

    /// 登録をやめた。使い切ったコードの行を、封をしたトークンごと消す（消せなくても、期限が来れば通らない）。
    pub async fn discard(&self, consumed: &Consumed) -> Result<(), DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, &consumed.tenant).await?;
        take_claim(&mut tx, consumed).await?;
        tx.commit().await?;
        Ok(())
    }

    /// 端末を登録し、端末と更新用の情報を返す。`principal` と `upstream_token` は、登録の直前に確かめたもの。
    pub async fn register(
        &self,
        consumed: &Consumed,
        principal: &Principal,
        upstream_token: &str,
        os_version: &str,
        app_version: &str,
    ) -> Result<(Device, Handle), DeviceError> {
        let Consumed {
            tenant, org, login, ..
        } = consumed;
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        // 本人を確かめた後に利用者が止められていれば、行は無い。止める処理とは、この行のロックで順番が決まる:
        // 止める方が先なら行が消えていて断り、登録が先なら、止める処理はここの確定を待ってから端末も止める。
        if !take_claim(&mut tx, consumed).await? {
            return Err(DeviceError::InvalidGrant);
        }
        // 同じ人の登録を 1 本に並べる（同時に来ても台数の上限を超えない）。
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!(
                "desktop_device:{}|{}",
                tenant.as_str(),
                principal.id
            ))
            .execute(&mut *tx)
            .await?;
        let existing = self
            .registrable(&mut tx, tenant, org, &principal.id, &login.thumbprint)
            .await?;
        let device_id = existing.unwrap_or_else(Uuid::new_v4);
        let place = Place {
            table: sealed::DEVICE,
            tenant_id: tenant.as_str(),
            org,
            id: device_id,
        };
        let sealed = sealed::seal(&*self.keys, place, upstream_token).await?;
        let refresh = Handle::generate(tenant);
        // querylint: allow(scope) 組織を移った人が同じ鍵で登録し直したら、本人の行の組織も移す（id は本人の行か新しい乱数）
        let inserted = sqlx::query(
            "INSERT INTO desktop_device AS d (tenant_id, org, device_id, user_id, name, platform, \
                 os_version, app_version, thumbprint, principal, refresh_hash, upstream_sealed, \
                 upstream_nonce, encrypted_dek, dek_nonce, key_provider, enc_version) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17) \
             ON CONFLICT (tenant_id, device_id) DO UPDATE SET \
                 org = excluded.org, name = excluded.name, platform = excluded.platform, \
                 os_version = excluded.os_version, app_version = excluded.app_version, \
                 principal = excluded.principal, refresh_hash = excluded.refresh_hash, \
                 upstream_sealed = excluded.upstream_sealed, \
                 upstream_nonce = excluded.upstream_nonce, encrypted_dek = excluded.encrypted_dek, \
                 dek_nonce = excluded.dek_nonce, key_provider = excluded.key_provider, \
                 enc_version = excluded.enc_version, generation = d.generation + 1, \
                 last_used_at = now(), verified_at = now(), renewing_until = NULL \
             WHERE d.revoked_at IS NULL",
        )
        .bind(tenant.as_str())
        .bind(org)
        .bind(device_id)
        .bind(&principal.id)
        .bind(&login.device_name)
        .bind(login.platform.as_str())
        .bind(clean_text(os_version, 80))
        .bind(clean_text(app_version, 40))
        .bind(&login.thumbprint)
        .bind(serde_json::to_value(principal).map_err(|_| DeviceError::Corrupt)?)
        .bind(refresh.hash())
        .bind(sealed.upstream_sealed)
        .bind(sealed.upstream_nonce)
        .bind(sealed.encrypted_dek)
        .bind(sealed.dek_nonce)
        .bind(sealed.key_provider)
        .bind(sealed.enc_version)
        .execute(&mut *tx)
        .await
        .map_err(|e| match e.as_database_error() {
            // 別の人が同じ鍵で同時に登録した。
            Some(db) if db.is_unique_violation() => DeviceError::KeyInUse,
            _ => DeviceError::Db(e),
        })?
        .rows_affected();
        tx.commit().await?;
        if inserted == 0 {
            return Err(DeviceError::KeyInUse);
        }
        let device = self
            .device(tenant, device_id)
            .await?
            .ok_or(DeviceError::Corrupt)?;
        Ok((device, refresh))
    }

    /// Web のセッションの引換券を作る（60 秒・1 回限り）。
    pub async fn issue_web_ticket(&self, device: &Device) -> Result<Handle, DeviceError> {
        let ticket = Handle::generate(&device.tenant);
        let mut tx = begin_tenant_tx(&self.db, &device.tenant).await?;
        delete_expired(&mut tx, &device.tenant).await?;
        sqlx::query(
            "INSERT INTO desktop_device_grant (tenant_id, org, grant_id, kind, user_id, secret_hash, \
                 thumbprint, expires_at, device_id, generation) \
             VALUES ($1, $2, $3, 'web', $4, $5, $6, now() + make_interval(secs => $7), $8, $9)",
        )
        .bind(device.tenant.as_str())
        .bind(&device.org)
        .bind(Uuid::new_v4())
        .bind(&device.principal.id)
        .bind(ticket.hash())
        .bind(device.thumbprint.as_str())
        .bind(f64::from(GRANT_TTL_SECS))
        .bind(device.id)
        .bind(device.generation)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ticket)
    }

    /// 引換券を使い、もらった端末を返す。券は、断るときも使い切る。
    pub async fn redeem_web_ticket(
        &self,
        ticket: &Handle,
        thumbprint: &KeyThumbprint,
    ) -> Result<Device, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, &ticket.tenant).await?;
        // org-sql: allow(秘密のハッシュで 1 行に決まり、組織は行から決まる)
        let row: Option<(Uuid, i64, String)> = sqlx::query_as(
            "DELETE FROM desktop_device_grant \
             WHERE tenant_id = $1 AND secret_hash = $2 AND kind = 'web' AND expires_at > now() \
             RETURNING device_id, generation, user_id",
        )
        .bind(ticket.tenant.as_str())
        .bind(ticket.hash())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let (device_id, generation, user_id) = row.ok_or(DeviceError::InvalidGrant)?;
        let device = self
            .device(&ticket.tenant, device_id)
            .await?
            .ok_or(DeviceError::InvalidGrant)?;
        if device.thumbprint != *thumbprint
            || device.generation != generation
            || device.principal.id != user_id
            || self.state_of(&device) != DeviceState::Active
        {
            return Err(DeviceError::InvalidGrant);
        }
        Ok(device)
    }
}

fn parse_registration(value: serde_json::Value) -> Result<Registration, DeviceError> {
    serde_json::from_value(value).map_err(|_| DeviceError::Corrupt)
}

/// 登録の途中の行を消す。無ければ（期限切れか、利用者が止められた）`false`。
async fn take_claim(tx: &mut PgConnection, consumed: &Consumed) -> Result<bool, sqlx::Error> {
    let deleted = sqlx::query(
        "DELETE FROM desktop_device_grant \
         WHERE tenant_id = $1 AND org = $2 AND grant_id = $3 AND kind = 'claimed' \
           AND expires_at > now()",
    )
    .bind(consumed.tenant.as_str())
    .bind(&consumed.org)
    .bind(consumed.grant_id)
    .execute(tx)
    .await?;
    Ok(deleted.rows_affected() == 1)
}

/// 期限の切れたものを、封をしたトークンごと消す（新しく作るときのついで）。
async fn delete_expired(tx: &mut PgConnection, tenant: &TenantId) -> Result<(), sqlx::Error> {
    // org-sql: allow(期限切れの片付けはテナントの中でまとめて行う)
    sqlx::query("DELETE FROM desktop_device_grant WHERE tenant_id = $1 AND expires_at <= now()")
        .bind(tenant.as_str())
        .execute(&mut *tx)
        .await?;
    Ok(())
}
