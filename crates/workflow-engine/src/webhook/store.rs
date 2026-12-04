//! 受け口の行の読み書き（発行・鍵と URL の作り直し・消去・URL の表示・最近の受信・テナントの停止スイッチ・
//! engine.md §5.7.1・§5.7.2）。
//!
//! 鍵と URL のトークンは `secrets::row_seal` で、行（`tenant_id`・`org`・`webhook_id`）と列の用途に束縛して封じる。
//! 行ごとに DEK を 1 つ持ち、作り直しでは DEK を替えない（前の鍵と URL を開けなくしないため）。鍵の平文を返すのは
//! 発行と鍵の作り直しの戻り値だけ。
//!
//! 操作する人の権限（ワークフローの editor 以上）と監査は API 層が持つ。ここはテナントの文脈（RLS）の中で、
//! 指したワークフローの受け口だけを書き換える（ほかのワークフローの受け口の id を渡しても `NotFound`）。

use std::collections::BTreeSet;
use std::sync::Arc;

use authz::TenantId;
use chrono::{DateTime, Utc};
use secrets::row_seal::{self, RowSeal, ROW_SEAL_ENC_VERSION};
use secrets::{CryptoError, KeyGuard, KeyProvider, WrappedKey};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{new_secret, new_token, token_hash, RECENT_DELIVERIES_LIMIT};

/// 鍵を作り直したとき、前の鍵を受け付ける時間（engine.md §5.7.2）。
pub const PREV_SECRET_GRACE: chrono::TimeDelta = chrono::TimeDelta::hours(24);

/// 封の表の印（AAD の domain）。
pub(super) const SEAL_DOMAIN: &str = "workflow_webhook";
/// 列の用途（AAD の purpose）。
pub(super) const PURPOSE_TOKEN: &str = "token";
pub(super) const PURPOSE_SECRET: &str = "secret";
pub(super) const PURPOSE_PREV_SECRET: &str = "prev_secret";

/// 受け口の操作のエラー。
#[derive(Debug, thiserror::Error)]
pub enum WebhookError {
    /// テナントの管理者が Webhook を許可していない（409 `webhook_disabled`）。
    #[error("このテナントでは Webhook が許可されていません")]
    Disabled,
    /// ワークフロー・受け口が無い（削除済み・ほかのワークフローの受け口を含む）。
    #[error("対象が見つかりません")]
    NotFound,
    #[error("暗号処理に失敗しました: {0}")]
    Crypto(#[from] CryptoError),
    #[error("内部エラー: {0}")]
    Internal(String),
}

#[allow(clippy::needless_pass_by_value)]
fn map_db(e: sqlx::Error) -> WebhookError {
    WebhookError::Internal(format!("db: {e}"))
}

/// 発行の結果（鍵の平文を見せるのはこの 1 回だけ）。
pub struct IssuedWebhook {
    pub webhook_id: Uuid,
    /// URL のトークン（`<hooks_base_url>/w/<token>`）。
    pub token: String,
    /// 署名の鍵（`whsec_…`）。
    pub secret: String,
}

impl std::fmt::Debug for IssuedWebhook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedWebhook")
            .field("webhook_id", &self.webhook_id)
            .finish_non_exhaustive()
    }
}

/// 受け口の表示（ワークフローの editor 以上がいつでも見られる。鍵は含めない）。
pub struct WebhookView {
    pub webhook_id: Uuid,
    pub workflow_id: Uuid,
    /// URL のトークン（URL だけでは起動できない）。
    pub token: String,
    pub created_at: DateTime<Utc>,
    pub rotated_at: Option<DateTime<Utc>>,
    /// 前の鍵を受け付ける期限（猶予中だけ）。
    pub prev_secret_expires_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for WebhookView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhookView")
            .field("webhook_id", &self.webhook_id)
            .field("workflow_id", &self.workflow_id)
            .finish_non_exhaustive()
    }
}

/// 最近の受信 1 件（本文は出さない）。
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DeliveryView {
    pub delivery_id: Uuid,
    pub received_at: DateTime<Utc>,
    pub body_bytes: i32,
    /// `filtered`（filter に合わず起動しない）か、発火の行の結果（`pending`・`fired`・`skipped` など）。
    pub outcome: String,
}

/// 封の材料を持つ行（鍵を開くため）。
#[derive(sqlx::FromRow)]
pub(super) struct SealedRow {
    pub org: String,
    pub token_sealed: Vec<u8>,
    pub token_nonce: Vec<u8>,
    pub secret_sealed: Vec<u8>,
    pub secret_nonce: Vec<u8>,
    pub prev_secret_sealed: Option<Vec<u8>>,
    pub prev_secret_nonce: Option<Vec<u8>>,
    pub prev_secret_expires_at: Option<DateTime<Utc>>,
    pub encrypted_dek: Vec<u8>,
    pub dek_nonce: Vec<u8>,
    pub key_provider: String,
    pub enc_version: i16,
}

/// 行の DEK を解く。
pub(super) async fn unwrap_dek(
    keys: &dyn KeyProvider,
    row: &SealedRow,
) -> Result<KeyGuard, CryptoError> {
    if row.key_provider != keys.id() {
        return Err(CryptoError::Decrypt);
    }
    keys.unwrap(&WrappedKey {
        encrypted_dek: row.encrypted_dek.clone(),
        nonce: row.dek_nonce.clone(),
        provider_id: row.key_provider.clone(),
    })
    .await
}

/// 行の封を開いて文字にする。
pub(super) fn open_text(
    seal: &RowSeal<'_>,
    dek: &KeyGuard,
    enc_version: i16,
    purpose: &str,
    nonce: &[u8],
    ciphertext: &[u8],
) -> Result<String, CryptoError> {
    let plain = seal.open(dek, enc_version, purpose, nonce, ciphertext)?;
    String::from_utf8(plain).map_err(|_| CryptoError::Decrypt)
}

pub(super) fn row_seal<'a>(tenant_id: &'a str, org: &'a str, webhook_id: Uuid) -> RowSeal<'a> {
    RowSeal {
        domain: SEAL_DOMAIN,
        tenant_id,
        org,
        id: webhook_id,
    }
}

const SEALED_COLUMNS: &str = "org, token_sealed, token_nonce, secret_sealed, secret_nonce, \
     prev_secret_sealed, prev_secret_nonce, prev_secret_expires_at, encrypted_dek, dek_nonce, \
     key_provider, enc_version";

/// 受け口の行の読み書き。
#[derive(Clone)]
pub struct WebhookStore {
    db: PgPool,
    keys: Arc<dyn KeyProvider>,
}

impl WebhookStore {
    #[must_use]
    pub fn new(db: PgPool, keys: Arc<dyn KeyProvider>) -> Self {
        WebhookStore { db, keys }
    }

    async fn tenant_tx(
        &self,
        tenant: &TenantId,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, WebhookError> {
        let mut tx = self.db.begin().await.map_err(map_db)?;
        storage::db_tenant::set_tenant(&mut tx, tenant)
            .await
            .map_err(map_db)?;
        Ok(tx)
    }

    /// テナントが Webhook を許可しているか（停止スイッチ・行が無ければ既定の false）。
    pub async fn tenant_enabled(&self, tenant: &TenantId) -> Result<bool, WebhookError> {
        let on: Option<bool> =
            sqlx::query_scalar("SELECT enabled FROM tenant_workflow_webhook WHERE tenant_id = $1")
                .bind(tenant.as_str())
                .fetch_optional(&self.db)
                .await
                .map_err(map_db)?;
        Ok(on.unwrap_or(false))
    }

    /// テナントの停止スイッチを切り替える。変わったら true（監査は呼び出し側が変わったときだけ残す）。
    ///
    /// 行が無いテナント（single テナンシー・tenant の行を作っていないテナント）でも書ける（upsert・migration 0174）。
    pub async fn set_tenant_enabled(
        &self,
        tenant: &TenantId,
        enabled: bool,
        actor: &str,
    ) -> Result<bool, WebhookError> {
        let mut tx = self.tenant_tx(tenant).await?;
        // 行が無いと FOR UPDATE が何も鎖さず、同時の 2 回の切り替えが両方「変わった」と答えて監査が 2 行残る。
        // 先にオフの行を置いて（既定の値なので意味は変わらない）、行の鎖で切り替えを 1 本ずつにする。
        sqlx::query(
            "INSERT INTO tenant_workflow_webhook (tenant_id) VALUES ($1) ON CONFLICT (tenant_id) DO NOTHING",
        )
        .bind(tenant.as_str())
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        let before: bool = sqlx::query_scalar(
            "SELECT enabled FROM tenant_workflow_webhook WHERE tenant_id = $1 FOR UPDATE",
        )
        .bind(tenant.as_str())
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db)?;
        if before == enabled {
            tx.commit().await.map_err(map_db)?;
            return Ok(false);
        }
        sqlx::query(
            "UPDATE tenant_workflow_webhook SET enabled = $2, updated_by = $3, updated_at = now() \
             WHERE tenant_id = $1",
        )
        .bind(tenant.as_str())
        .bind(enabled)
        .bind(actor)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        tx.commit().await.map_err(map_db)?;
        Ok(true)
    }

    /// ワークフローに受け口を 1 つ発行する。テナントが許可していなければ [`WebhookError::Disabled`]、ワークフローが
    /// 無い（削除済みを含む）なら [`WebhookError::NotFound`]。
    pub async fn issue(
        &self,
        tenant: &TenantId,
        org: &str,
        workflow_id: Uuid,
        created_by: &str,
    ) -> Result<IssuedWebhook, WebhookError> {
        if !self.tenant_enabled(tenant).await? {
            return Err(WebhookError::Disabled);
        }
        let mut tx = self.tenant_tx(tenant).await?;
        if !live_workflow_in_org(&mut tx, tenant.as_str(), org, workflow_id).await? {
            return Err(WebhookError::NotFound);
        }
        let org = org.to_string();
        let webhook_id = Uuid::new_v4();
        let token = new_token();
        let secret = new_secret();
        let dek = row_seal::new_dek();
        let wrapped = self.keys.wrap(&dek.0).await?;
        let seal = row_seal(tenant.as_str(), &org, webhook_id);
        let token_s = seal.seal(&dek, PURPOSE_TOKEN, token.as_bytes())?;
        let secret_s = seal.seal(&dek, PURPOSE_SECRET, secret.as_bytes())?;
        let hash = token_hash(&token);
        sqlx::query(
            "INSERT INTO workflow_webhook (tenant_id, org, webhook_id, workflow_id, token_hash, \
                 token_sealed, token_nonce, secret_sealed, secret_nonce, encrypted_dek, dek_nonce, \
                 key_provider, enc_version, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(tenant.as_str())
        .bind(&org)
        .bind(webhook_id)
        .bind(workflow_id)
        .bind(&hash[..])
        .bind(&token_s.ciphertext)
        .bind(&token_s.nonce)
        .bind(&secret_s.ciphertext)
        .bind(&secret_s.nonce)
        .bind(&wrapped.encrypted_dek)
        .bind(&wrapped.nonce)
        .bind(&wrapped.provider_id)
        .bind(ROW_SEAL_ENC_VERSION)
        .bind(created_by)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        insert_route(&mut tx, &hash, tenant.as_str(), webhook_id).await?;
        tx.commit().await.map_err(map_db)?;
        Ok(IssuedWebhook {
            webhook_id,
            token,
            secret,
        })
    }

    /// 受け口の行をロックして読む（指したワークフローの受け口だけ）。
    async fn lock_row(
        tx: &mut PgConnection,
        tenant_id: &str,
        org: &str,
        workflow_id: Uuid,
        webhook_id: Uuid,
    ) -> Result<SealedRow, WebhookError> {
        sqlx::query_as::<_, SealedRow>(&format!(
            "SELECT {SEALED_COLUMNS} FROM workflow_webhook \
             WHERE tenant_id = $1 AND org = $4 AND webhook_id = $2 AND workflow_id = $3 FOR UPDATE"
        ))
        .bind(tenant_id)
        .bind(webhook_id)
        .bind(workflow_id)
        .bind(org)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?
        .ok_or(WebhookError::NotFound)
    }

    /// 署名の鍵を作り直して新しい鍵を返す。`revoke_previous` が false なら、今の鍵を前の鍵として
    /// [`PREV_SECRET_GRACE`] の間受け付ける（前の鍵の枠は 1 つなので、それより前の鍵はすぐに無効になる）。
    pub async fn rotate_secret(
        &self,
        tenant: &TenantId,
        org: &str,
        workflow_id: Uuid,
        webhook_id: Uuid,
        revoke_previous: bool,
    ) -> Result<String, WebhookError> {
        if !self.tenant_enabled(tenant).await? {
            return Err(WebhookError::Disabled);
        }
        let mut tx = self.tenant_tx(tenant).await?;
        let row = Self::lock_row(&mut tx, tenant.as_str(), org, workflow_id, webhook_id).await?;
        let dek = unwrap_dek(self.keys.as_ref(), &row).await?;
        let seal = row_seal(tenant.as_str(), &row.org, webhook_id);
        let secret = new_secret();
        let secret_s = seal.seal(&dek, PURPOSE_SECRET, secret.as_bytes())?;
        let prev = if revoke_previous {
            None
        } else {
            let current = open_text(
                &seal,
                &dek,
                row.enc_version,
                PURPOSE_SECRET,
                &row.secret_nonce,
                &row.secret_sealed,
            )?;
            Some(seal.seal(&dek, PURPOSE_PREV_SECRET, current.as_bytes())?)
        };
        sqlx::query(
            "UPDATE workflow_webhook SET secret_sealed = $3, secret_nonce = $4, \
                 prev_secret_sealed = $5, prev_secret_nonce = $6, \
                 prev_secret_expires_at = CASE WHEN $5::bytea IS NULL THEN NULL ELSE now() + $7 END, \
                 enc_version = $8, rotated_at = now() \
             WHERE tenant_id = $1 AND org = $9 AND webhook_id = $2",
        )
        .bind(tenant.as_str())
        .bind(webhook_id)
        .bind(&secret_s.ciphertext)
        .bind(&secret_s.nonce)
        .bind(prev.as_ref().map(|p| p.ciphertext.clone()))
        .bind(prev.as_ref().map(|p| p.nonce.clone()))
        .bind(PREV_SECRET_GRACE)
        .bind(ROW_SEAL_ENC_VERSION)
        .bind(org)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        tx.commit().await.map_err(map_db)?;
        Ok(secret)
    }

    /// URL を作り直して新しいトークンを返す（前の URL はすぐに引けなくなる。鍵はそのまま）。
    pub async fn rotate_url(
        &self,
        tenant: &TenantId,
        org: &str,
        workflow_id: Uuid,
        webhook_id: Uuid,
    ) -> Result<String, WebhookError> {
        if !self.tenant_enabled(tenant).await? {
            return Err(WebhookError::Disabled);
        }
        let mut tx = self.tenant_tx(tenant).await?;
        let row = Self::lock_row(&mut tx, tenant.as_str(), org, workflow_id, webhook_id).await?;
        let dek = unwrap_dek(self.keys.as_ref(), &row).await?;
        let seal = row_seal(tenant.as_str(), &row.org, webhook_id);
        let token = new_token();
        let token_s = seal.seal(&dek, PURPOSE_TOKEN, token.as_bytes())?;
        let hash = token_hash(&token);
        sqlx::query(
            "UPDATE workflow_webhook SET token_hash = $3, token_sealed = $4, token_nonce = $5, \
                 rotated_at = now() \
             WHERE tenant_id = $1 AND org = $6 AND webhook_id = $2",
        )
        .bind(tenant.as_str())
        .bind(webhook_id)
        .bind(&hash[..])
        .bind(&token_s.ciphertext)
        .bind(&token_s.nonce)
        .bind(org)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        sqlx::query("DELETE FROM workflow_webhook_route WHERE tenant_id = $1 AND webhook_id = $2")
            .bind(tenant.as_str())
            .bind(webhook_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db)?;
        insert_route(&mut tx, &hash, tenant.as_str(), webhook_id).await?;
        tx.commit().await.map_err(map_db)?;
        Ok(token)
    }

    /// 受け口を消す（経路と受信の記録も外部キーで消える）。
    pub async fn delete(
        &self,
        tenant: &TenantId,
        org: &str,
        workflow_id: Uuid,
        webhook_id: Uuid,
    ) -> Result<(), WebhookError> {
        let mut tx = self.tenant_tx(tenant).await?;
        let n = sqlx::query(
            "DELETE FROM workflow_webhook \
             WHERE tenant_id = $1 AND org = $4 AND webhook_id = $2 AND workflow_id = $3",
        )
        .bind(tenant.as_str())
        .bind(webhook_id)
        .bind(workflow_id)
        .bind(org)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?
        .rows_affected();
        if n == 0 {
            return Err(WebhookError::NotFound);
        }
        tx.commit().await.map_err(map_db)?;
        Ok(())
    }

    /// ワークフローの受け口（URL のトークンを開いて返す・鍵は返さない）。
    pub async fn list(
        &self,
        tenant: &TenantId,
        org: &str,
        workflow_id: Uuid,
    ) -> Result<Vec<WebhookView>, WebhookError> {
        #[derive(sqlx::FromRow)]
        struct Row {
            webhook_id: Uuid,
            created_at: DateTime<Utc>,
            rotated_at: Option<DateTime<Utc>>,
            #[sqlx(flatten)]
            sealed: SealedRow,
        }
        let mut tx = self.tenant_tx(tenant).await?;
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT webhook_id, created_at, rotated_at, {SEALED_COLUMNS} FROM workflow_webhook \
             WHERE tenant_id = $1 AND org = $3 AND workflow_id = $2 ORDER BY created_at, webhook_id"
        ))
        .bind(tenant.as_str())
        .bind(workflow_id)
        .bind(org)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db)?;
        tx.commit().await.map_err(map_db)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let dek = unwrap_dek(self.keys.as_ref(), &r.sealed).await?;
            let seal = row_seal(tenant.as_str(), &r.sealed.org, r.webhook_id);
            let token = open_text(
                &seal,
                &dek,
                r.sealed.enc_version,
                PURPOSE_TOKEN,
                &r.sealed.token_nonce,
                &r.sealed.token_sealed,
            )?;
            let now = Utc::now();
            out.push(WebhookView {
                webhook_id: r.webhook_id,
                workflow_id,
                token,
                created_at: r.created_at,
                rotated_at: r.rotated_at,
                prev_secret_expires_at: r.sealed.prev_secret_expires_at.filter(|t| *t > now),
            });
        }
        Ok(out)
    }

    /// ワークフローの受け口の id（小文字のハイフンつき・保存の V4 の材料 [`crate::Catalog::webhook_ids`]）。
    pub async fn ids_of_workflow(
        &self,
        tenant: &TenantId,
        org: &str,
        workflow_id: Uuid,
    ) -> Result<BTreeSet<String>, WebhookError> {
        let mut tx = self.tenant_tx(tenant).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT webhook_id FROM workflow_webhook \
             WHERE tenant_id = $1 AND org = $3 AND workflow_id = $2",
        )
        .bind(tenant.as_str())
        .bind(workflow_id)
        .bind(org)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db)?;
        tx.commit().await.map_err(map_db)?;
        Ok(ids
            .into_iter()
            .map(|u| u.hyphenated().to_string())
            .collect())
    }

    /// 最近の受信（新しい順・最大 [`RECENT_DELIVERIES_LIMIT`] 件・本文は出さない）。
    pub async fn recent_deliveries(
        &self,
        tenant: &TenantId,
        org: &str,
        workflow_id: Uuid,
        webhook_id: Uuid,
    ) -> Result<Vec<DeliveryView>, WebhookError> {
        let mut tx = self.tenant_tx(tenant).await?;
        let owned: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM workflow_webhook \
             WHERE tenant_id = $1 AND org = $4 AND webhook_id = $2 AND workflow_id = $3",
        )
        .bind(tenant.as_str())
        .bind(webhook_id)
        .bind(workflow_id)
        .bind(org)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;
        if owned.is_none() {
            return Err(WebhookError::NotFound);
        }
        let rows: Vec<DeliveryView> = sqlx::query_as(
            "SELECT d.delivery_id, d.received_at, d.body_bytes, \
                    CASE WHEN d.filtered THEN 'filtered' ELSE coalesce(f.outcome, 'pending') END AS outcome \
               FROM webhook_delivery d \
               LEFT JOIN trigger_firing f \
                 ON f.tenant_id = d.tenant_id AND f.trigger_id = d.trigger_id AND f.event_id = -d.id \
              WHERE d.tenant_id = $1 AND d.webhook_id = $2 \
              ORDER BY d.id DESC LIMIT $3",
        )
        .bind(tenant.as_str())
        .bind(webhook_id)
        .bind(RECENT_DELIVERIES_LIMIT)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db)?;
        tx.commit().await.map_err(map_db)?;
        Ok(rows)
    }
}

/// 削除されていないワークフローがこの org にあるか。
async fn live_workflow_in_org(
    conn: &mut PgConnection,
    tenant_id: &str,
    org: &str,
    workflow_id: Uuid,
) -> Result<bool, WebhookError> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM artifact \
         WHERE tenant_id = $1 AND org = $3 AND id = $2 AND kind = 'workflow' AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .bind(org)
    .fetch_optional(&mut *conn)
    .await
    .map_err(map_db)?;
    Ok(found.is_some())
}

async fn insert_route(
    conn: &mut PgConnection,
    hash: &[u8; 32],
    tenant_id: &str,
    webhook_id: Uuid,
) -> Result<(), WebhookError> {
    sqlx::query(
        "INSERT INTO workflow_webhook_route (token_hash, tenant_id, webhook_id) VALUES ($1, $2, $3)",
    )
    .bind(&hash[..])
    .bind(tenant_id)
    .bind(webhook_id)
    .execute(&mut *conn)
    .await
    .map_err(map_db)?;
    Ok(())
}
