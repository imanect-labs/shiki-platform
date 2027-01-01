//! 端末の一覧・失効・組織の設定。

use authz::TenantId;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use storage::db_tenant::{begin_cross_tenant_tx, begin_tenant_tx};
use uuid::Uuid;

use super::{Device, DeviceError, DeviceLedger, DeviceRow};

/// 失効した理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevokeReason {
    /// 本人が外した。
    User,
    /// 組織の管理者が外した。
    Admin,
    /// Keycloak で利用者が無効になっていた。
    UserDisabled,
    /// Keycloak から、利用者の全セッションの終わりが届いた。
    Logout,
}

impl RevokeReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            RevokeReason::User => "user",
            RevokeReason::Admin => "admin",
            RevokeReason::UserDisabled => "user_disabled",
            RevokeReason::Logout => "logout",
        }
    }
}

/// 失効させた端末（監査に使う）。
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct RevokedDevice {
    pub tenant_id: String,
    pub org: String,
    pub device_id: Uuid,
    pub user_id: String,
}

/// 一覧で見る行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListState {
    Registered,
    Revoked,
}

/// 組織の一覧の 1 ページ。
pub struct DevicePage {
    pub devices: Vec<Device>,
    /// 続きがあれば、最後の行の位置。
    pub next: Option<(DateTime<Utc>, Uuid)>,
}

impl DeviceLedger {
    /// 本人の端末を新しい順に `limit` 件まで。
    pub async fn list_for_user(
        &self,
        tenant: &TenantId,
        user_id: &str,
        state: ListState,
        limit: i64,
    ) -> Result<Vec<Device>, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        // org-sql: allow(本人の端末は、組織を移る前のものも本人に見せる)
        let rows: Vec<DeviceRow> = sqlx::query_as(
            "SELECT org, device_id, user_id, name, platform, os_version, app_version, thumbprint, \
                    generation, principal, registered_at, last_used_at, verified_at, revoked_at, \
                    (refresh_hash IS NULL) AS signed_out \
             FROM desktop_device \
             WHERE tenant_id = $1 AND user_id = $2 AND (revoked_at IS NOT NULL) = $3 \
             ORDER BY registered_at DESC, device_id DESC LIMIT $4",
        )
        .bind(tenant.as_str())
        .bind(user_id)
        .bind(state == ListState::Revoked)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.into_iter().map(|r| r.into_device(tenant)).collect()
    }

    /// 組織の端末を新しい順に 1 ページ読む。
    pub async fn list_for_org(
        &self,
        tenant: &TenantId,
        org: &str,
        state: ListState,
        after: Option<(DateTime<Utc>, Uuid)>,
        limit: usize,
    ) -> Result<DevicePage, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        let rows: Vec<DeviceRow> = sqlx::query_as(
            "SELECT org, device_id, user_id, name, platform, os_version, app_version, thumbprint, \
                    generation, principal, registered_at, last_used_at, verified_at, revoked_at, \
                    (refresh_hash IS NULL) AS signed_out \
             FROM desktop_device \
             WHERE tenant_id = $1 AND org = $2 AND (revoked_at IS NOT NULL) = $3 \
               AND ($4::timestamptz IS NULL OR (registered_at, device_id) < ($4, $5)) \
             ORDER BY registered_at DESC, device_id DESC LIMIT $6",
        )
        .bind(tenant.as_str())
        .bind(org)
        .bind(state == ListState::Revoked)
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1))
        .bind(i64::try_from(limit + 1).unwrap_or(i64::MAX))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let more = rows.len() > limit;
        let devices = rows
            .into_iter()
            .take(limit)
            .map(|r| r.into_device(tenant))
            .collect::<Result<Vec<_>, _>>()?;
        let next = more
            .then(|| devices.last().map(|d| (d.registered_at, d.id)))
            .flatten();
        Ok(DevicePage { devices, next })
    }

    /// 本人の端末を失効させる。本人の、まだ使える端末でなければ `None`。
    pub async fn revoke_own(
        &self,
        tenant: &TenantId,
        user_id: &str,
        device_id: Uuid,
    ) -> Result<Option<RevokedDevice>, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        // org-sql: allow(本人の端末は、組織を移る前のものも本人が外せる)
        let row = sqlx::query_as(
            "UPDATE desktop_device SET revoked_at = now(), revoked_by = $2, revoked_reason = 'user', \
                 refresh_hash = NULL, upstream_sealed = NULL, \
                 upstream_nonce = NULL, encrypted_dek = NULL, dek_nonce = NULL, \
                 key_provider = NULL, enc_version = NULL \
             WHERE tenant_id = $1 AND user_id = $2 AND device_id = $3 AND revoked_at IS NULL \
             RETURNING tenant_id, org, device_id, user_id",
        )
        .bind(tenant.as_str())
        .bind(user_id)
        .bind(device_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// 組織の管理者が端末を失効させる。その組織の、まだ使える端末でなければ `None`。
    pub async fn revoke_in_org(
        &self,
        tenant: &TenantId,
        org: &str,
        device_id: Uuid,
        actor: &str,
    ) -> Result<Option<RevokedDevice>, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        let row = sqlx::query_as(
            "UPDATE desktop_device SET revoked_at = now(), revoked_by = $4, revoked_reason = 'admin', \
                 refresh_hash = NULL, upstream_sealed = NULL, \
                 upstream_nonce = NULL, encrypted_dek = NULL, dek_nonce = NULL, \
                 key_provider = NULL, enc_version = NULL \
             WHERE tenant_id = $1 AND org = $2 AND device_id = $3 AND revoked_at IS NULL \
             RETURNING tenant_id, org, device_id, user_id",
        )
        .bind(tenant.as_str())
        .bind(org)
        .bind(device_id)
        .bind(actor)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// 利用者（Keycloak の `sub`・realm の中で一意）を止める。全テナントの端末を失効させ、登録の途中のもの
    /// （確認待ち・コード）と引換券も消す。
    ///
    /// Keycloak の利用者はテナントをまたいで 1 人で、通知もテナントを持たない。全テナントを 1 つのトランザクションで
    /// 確定し、一部のテナントだけ止まって残りの記録が失われることが無いようにする。
    pub async fn revoke_subject(
        &self,
        sub: &str,
        reason: RevokeReason,
    ) -> Result<Vec<RevokedDevice>, DeviceError> {
        self.stop_subject(sub, reason, None).await
    }

    /// [`Self::revoke_subject`] を、`before` までに始まったものに限って行う。
    ///
    /// 同じ通知をもう一度受けたとき用。前に済んでいれば何もせず、その後に登録し直した端末も止めない。
    pub async fn revoke_subject_before(
        &self,
        sub: &str,
        reason: RevokeReason,
        before: DateTime<Utc>,
    ) -> Result<Vec<RevokedDevice>, DeviceError> {
        self.stop_subject(sub, reason, Some(before)).await
    }

    async fn stop_subject(
        &self,
        sub: &str,
        reason: RevokeReason,
        before: Option<DateTime<Utc>>,
    ) -> Result<Vec<RevokedDevice>, DeviceError> {
        let mut tx = begin_cross_tenant_tx(&self.db, "desktop_device_stop_user").await?;
        // 端末より先に消す。登録が書いている途中なら、ここで終わりを待ち、次の文がその端末も止める。
        // tenant-sql: allow(利用者は全テナントで 1 人。止めるときは、どのテナントの途中の登録も消す)
        // querylint: allow(scope) 利用者はテナントを持たない。検証済みの sub だけで引く
        sqlx::query(
            "DELETE FROM desktop_device_grant WHERE user_id = $1 \
               AND ($2::timestamptz IS NULL OR created_at <= $2)",
        )
        .bind(sub)
        .bind(before)
        .execute(&mut *tx)
        .await?;
        // querylint: allow(scope) 利用者はテナントを持たない。検証済みの sub だけで引く
        let rows = sqlx::query_as(
            "UPDATE desktop_device SET revoked_at = now(), revoked_reason = $2, \
                 refresh_hash = NULL, upstream_sealed = NULL, \
                 upstream_nonce = NULL, encrypted_dek = NULL, dek_nonce = NULL, \
                 key_provider = NULL, enc_version = NULL \
             WHERE user_id = $1 AND revoked_at IS NULL \
               AND ($3::timestamptz IS NULL OR registered_at <= $3) \
             RETURNING tenant_id, org, device_id, user_id",
        )
        .bind(sub)
        .bind(reason.as_str())
        .bind(before)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// 利用者の、1 つのテナントの分だけを止める。
    ///
    /// ふつうは [`Self::revoke_subject`] を使う。テナントの横断ができないとき（保守のロールが無い DB など）に、
    /// 確かめたテナントだけでも止めるためのもの。
    pub async fn revoke_user(
        &self,
        tenant: &TenantId,
        user_id: &str,
        reason: RevokeReason,
    ) -> Result<Vec<RevokedDevice>, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        // org-sql: allow(利用者を止めるときは、どの組織での登録の途中のものも消す)
        sqlx::query("DELETE FROM desktop_device_grant WHERE tenant_id = $1 AND user_id = $2")
            .bind(tenant.as_str())
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        // org-sql: allow(利用者が無効なら、どの組織で登録した端末も止める)
        let rows = sqlx::query_as(
            "UPDATE desktop_device SET revoked_at = now(), revoked_reason = $3, \
                 refresh_hash = NULL, upstream_sealed = NULL, \
                 upstream_nonce = NULL, encrypted_dek = NULL, dek_nonce = NULL, \
                 key_provider = NULL, enc_version = NULL \
             WHERE tenant_id = $1 AND user_id = $2 AND revoked_at IS NULL \
             RETURNING tenant_id, org, device_id, user_id",
        )
        .bind(tenant.as_str())
        .bind(user_id)
        .bind(reason.as_str())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// 組織が登録を許しているか（既定は許す）。
    pub async fn registration_allowed(
        &self,
        tenant: &TenantId,
        org: &str,
    ) -> Result<bool, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        let allowed = policy(&mut tx, tenant, org).await?;
        tx.commit().await?;
        Ok(allowed)
    }

    /// 登録を許すかを変える。変わったら `true`。登録済みの端末は止めない。
    pub async fn set_registration_allowed(
        &self,
        tenant: &TenantId,
        org: &str,
        allowed: bool,
        actor: &str,
    ) -> Result<bool, DeviceError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        let before = policy(&mut tx, tenant, org).await?;
        sqlx::query(
            "INSERT INTO desktop_device_policy (tenant_id, org, registration_allowed, updated_by) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (tenant_id, org) DO UPDATE SET \
                 registration_allowed = excluded.registration_allowed, \
                 updated_by = excluded.updated_by, updated_at = now()",
        )
        .bind(tenant.as_str())
        .bind(org)
        .bind(allowed)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(before != allowed)
    }
}

pub(super) async fn policy(
    tx: &mut PgConnection,
    tenant: &TenantId,
    org: &str,
) -> Result<bool, sqlx::Error> {
    let allowed: Option<bool> = sqlx::query_scalar(
        "SELECT registration_allowed FROM desktop_device_policy WHERE tenant_id = $1 AND org = $2",
    )
    .bind(tenant.as_str())
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?;
    Ok(allowed.unwrap_or(true))
}
