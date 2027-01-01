//! `SecretStore` — シークレットの単一チョークポイント（write-only / use-only）。
//!
//! **平文を読み返すメソッドは存在しない**。[`resolve`](SecretStore::resolve) だけが実行時に
//! 平文を返し（能力ゲートウェイ内から呼ぶ）、その解決イベントを毎回監査する。

use std::sync::Arc;
use storage::audit::AuditAction;

use authz::{AuthContext, AuthzClient, Consistency, Relation};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use sqlx::PgPool;
use storage::audit::{AuditEntry, AuditRecorder, Decision};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::binding::DestinationBinding;
use crate::key_provider::{KeyProvider, WrappedKey};
use crate::row_aad::{EncVersion, RowBinding};
use crate::store_helpers::{normalize_hosts, to_meta, validate_name};
use crate::{crypto, map_db, SecretError};

/// can_use 授権（子モジュール＝private フィールドへ到達するため store の子に置く）。
mod grant;
/// 旧版（AAD なし）暗号文の再暗号化（遅延・一括・#814）。
pub(crate) mod reencrypt;

/// 参照名の上限長。
pub(crate) const MAX_NAME_LEN: usize = 128;
/// 平文の上限（防御的・トークン/PEM 想定）。
const MAX_PLAINTEXT_BYTES: usize = 64 * 1024;

/// 新規シークレットの入力（平文はここでのみ受け、保存後は二度と読めない）。
#[derive(Debug, Clone)]
pub struct NewSecret {
    pub name: String,
    pub plaintext: Vec<u8>,
    /// 添付を許可する宛先ホスト（完全一致 or `*.suffix`）。
    pub allowed_hosts: Vec<String>,
}

/// シークレットのメタデータ（**平文を含まない**・一覧/表示用）。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SecretMeta {
    pub id: Uuid,
    pub name: String,
    pub owner: String,
    pub allowed_hosts: Vec<String>,
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// 実行時に解決した平文（能力ゲートウェイ内でのみ扱い、レダクタへ登録する）。
pub struct ResolvedSecret {
    pub id: Uuid,
    pub name: String,
    pub plaintext: Vec<u8>,
    pub binding: DestinationBinding,
}

/// シークレットのデータチョークポイント。
#[derive(Clone)]
pub struct SecretStore {
    db: PgPool,
    authz: Arc<dyn AuthzClient>,
    audit: AuditRecorder,
    key_provider: Arc<dyn KeyProvider>,
}

/// resolve 用の暗号素材行（平文は保持しない）。
#[derive(sqlx::FromRow)]
struct SecretCipherRow {
    id: Uuid,
    ciphertext: Vec<u8>,
    nonce: Vec<u8>,
    encrypted_dek: Vec<u8>,
    dek_nonce: Vec<u8>,
    key_provider: String,
    enc_version: i16,
    allowed_hosts: Vec<String>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct SecretRow {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) owner: String,
    pub(crate) allowed_hosts: Vec<String>,
    pub(crate) version: i64,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) updated_at: DateTime<Utc>,
}

impl SecretStore {
    pub fn new(
        db: PgPool,
        authz: Arc<dyn AuthzClient>,
        key_provider: Arc<dyn KeyProvider>,
    ) -> Self {
        let audit = AuditRecorder::new(db.clone());
        SecretStore {
            db,
            authz,
            audit,
            key_provider,
        }
    }

    /// シークレットを登録する（envelope 暗号化・作成者を owner タプルで付与）。
    pub async fn create(
        &self,
        ctx: &AuthContext,
        input: NewSecret,
        trace_id: Option<&str>,
    ) -> Result<SecretMeta, SecretError> {
        let name = validate_name(&input.name)?;
        if input.plaintext.len() > MAX_PLAINTEXT_BYTES {
            return Err(SecretError::Invalid("plaintext が大きすぎます".into()));
        }
        // 自動レダクト不能な短い値（< MIN_LEN）は書込時に拒否する。登録できても解決時に
        // レダクタが取りこぼし、HTTP エラー/run 出力/ログへ平文が漏れ得るため（fail-closed）。
        if input.plaintext.len() < crate::redact::MIN_LEN {
            return Err(SecretError::Invalid(
                "plaintext が短すぎます（自動レダクト不能）".into(),
            ));
        }
        let hosts = normalize_hosts(&input.allowed_hosts)?;

        // envelope: DEK を作り平文を暗号化 → DEK をマスターキーで包む。暗号文は行
        // （tenant_id・org・id）へ AAD で束縛するため、id は INSERT 前にここで採番する（#814）。
        let id = Uuid::new_v4();
        let binding = RowBinding {
            tenant_id: ctx.tenant_id(),
            org: ctx.org(),
            id,
        };
        let dek = crypto::KeyGuard(crypto::generate_key());
        let sealed = binding.seal(&dek.0, &input.plaintext)?;
        let wrapped = self.key_provider.wrap(&dek.0).await?;

        let row: SecretRow = sqlx::query_as(
            "INSERT INTO secret \
             (tenant_id, org, name, owner, allowed_hosts, ciphertext, nonce, \
              encrypted_dek, dek_nonce, key_provider, id, enc_version) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
             RETURNING id, name, owner, allowed_hosts, version, created_at, updated_at",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(name)
        .bind(&ctx.principal().id)
        .bind(&hosts)
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(&wrapped.encrypted_dek)
        .bind(&wrapped.nonce)
        .bind(wrapped.provider_id.as_str())
        .bind(id)
        .bind(EncVersion::CURRENT.as_db())
        .fetch_one(&self.db)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                SecretError::Conflict(format!("name '{name}' は既に存在します"))
            }
            _ => map_db(e),
        })?;

        let obj = ctx.ns().secret(&id.to_string());
        if let Err(e) = self
            .authz
            .write_tuple(&ctx.subject(), Relation::Owner, &obj)
            .await
        {
            if let Err(cleanup) = sqlx::query("DELETE FROM secret WHERE tenant_id = $1 AND id = $2")
                .bind(ctx.tenant_id())
                .bind(id)
                .execute(&self.db)
                .await
            {
                tracing::error!(error = %cleanup, secret_id = %id, "owner タプル書込失敗後の補償削除にも失敗（孤立行が残存）");
            }
            return Err(SecretError::Internal(format!("owner tuple: {e}")));
        }
        self.record_audit(
            ctx,
            AuditAction::SecretCreate,
            &id.to_string(),
            trace_id,
            json!({ "name": name }),
        )
        .await?;
        Ok(to_meta(row))
    }

    /// 平文をローテーションする（owner 権限・新しい DEK で再暗号化・version +1）。
    pub async fn rotate(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        new_plaintext: Vec<u8>,
        trace_id: Option<&str>,
    ) -> Result<SecretMeta, SecretError> {
        if new_plaintext.len() > MAX_PLAINTEXT_BYTES {
            return Err(SecretError::Invalid("plaintext が大きすぎます".into()));
        }
        if new_plaintext.len() < crate::redact::MIN_LEN {
            return Err(SecretError::Invalid(
                "plaintext が短すぎます（自動レダクト不能）".into(),
            ));
        }
        self.require(
            ctx,
            id,
            Relation::Owner,
            AuditAction::SecretRotate,
            trace_id,
        )
        .await?;
        // 行の org は `require` が `ctx.org()` と同じだと確かめている（下の UPDATE も同じ条件で絞る）。
        let binding = RowBinding {
            tenant_id: ctx.tenant_id(),
            org: ctx.org(),
            id,
        };
        let dek = crypto::KeyGuard(crypto::generate_key());
        let sealed = binding.seal(&dek.0, &new_plaintext)?;
        let wrapped = self.key_provider.wrap(&dek.0).await?;
        // ローテーションは常に現行版で書く（旧版行もここで移行される）。
        let row: Option<SecretRow> = sqlx::query_as(
            "UPDATE secret SET ciphertext = $3, nonce = $4, encrypted_dek = $5, \
             dek_nonce = $6, key_provider = $7, enc_version = $9, version = version + 1, \
             updated_at = now() \
             WHERE tenant_id = $1 AND id = $2 AND org = $8 \
             RETURNING id, name, owner, allowed_hosts, version, created_at, updated_at",
        )
        .bind(ctx.tenant_id())
        .bind(id)
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(&wrapped.encrypted_dek)
        .bind(&wrapped.nonce)
        .bind(wrapped.provider_id.as_str())
        .bind(ctx.org())
        .bind(EncVersion::CURRENT.as_db())
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        let row = row.ok_or(SecretError::NotFound)?;
        self.record_audit(
            ctx,
            AuditAction::SecretRotate,
            &id.to_string(),
            trace_id,
            json!({ "version": row.version }),
        )
        .await?;
        Ok(to_meta(row))
    }

    /// 宛先束縛を更新する（owner 権限）。
    pub async fn update_binding(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        allowed_hosts: Vec<String>,
        trace_id: Option<&str>,
    ) -> Result<SecretMeta, SecretError> {
        self.require(
            ctx,
            id,
            Relation::Owner,
            AuditAction::SecretBindingUpdate,
            trace_id,
        )
        .await?;
        let hosts = normalize_hosts(&allowed_hosts)?;
        let row: Option<SecretRow> = sqlx::query_as(
            "UPDATE secret SET allowed_hosts = $3, updated_at = now() \
             WHERE tenant_id = $1 AND org = $4 AND id = $2 \
             RETURNING id, name, owner, allowed_hosts, version, created_at, updated_at",
        )
        .bind(ctx.tenant_id())
        .bind(id)
        .bind(&hosts)
        .bind(ctx.org())
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        let row = row.ok_or(SecretError::NotFound)?;
        self.record_audit(
            ctx,
            AuditAction::SecretBindingUpdate,
            &id.to_string(),
            trace_id,
            json!({}),
        )
        .await?;
        Ok(to_meta(row))
    }

    /// 削除する（owner 権限・FGA タプルも撤去）。
    pub async fn delete(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), SecretError> {
        let obj = self
            .require(
                ctx,
                id,
                Relation::Owner,
                AuditAction::SecretDelete,
                trace_id,
            )
            .await?;
        let deleted =
            sqlx::query("DELETE FROM secret WHERE tenant_id = $1 AND org = $3 AND id = $2")
                .bind(ctx.tenant_id())
                .bind(id)
                .bind(ctx.org())
                .execute(&self.db)
                .await
                .map_err(map_db)?;
        if deleted.rows_affected() == 0 {
            return Err(SecretError::NotFound);
        }
        let _ = self.authz.delete_object_tuples(&obj).await;
        self.record_audit(
            ctx,
            AuditAction::SecretDelete,
            &id.to_string(),
            trace_id,
            json!({}),
        )
        .await
    }

    /// 自分が owner のシークレット一覧（**参照名のみ**・平文は返さない）。
    pub async fn list_mine(&self, ctx: &AuthContext) -> Result<Vec<SecretMeta>, SecretError> {
        let rows: Vec<SecretRow> = sqlx::query_as(
            "SELECT id, name, owner, allowed_hosts, version, created_at, updated_at \
             FROM secret WHERE tenant_id = $1 AND org = $2 AND owner = $3 ORDER BY name",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        Ok(rows.into_iter().map(to_meta).collect())
    }

    /// メタデータを取得する（can_use 権限・**平文は含まない**）。
    pub async fn get_meta(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<SecretMeta, SecretError> {
        self.require(
            ctx,
            id,
            Relation::CanUse,
            AuditAction::SecretGetMeta,
            trace_id,
        )
        .await?;
        let row: Option<SecretRow> = sqlx::query_as(
            "SELECT id, name, owner, allowed_hosts, version, created_at, updated_at \
             FROM secret WHERE tenant_id = $1 AND org = $3 AND id = $2",
        )
        .bind(ctx.tenant_id())
        .bind(id)
        .bind(ctx.org())
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        row.map(to_meta).ok_or(SecretError::NotFound)
    }

    /// **実行時解決**（can_use 権限・平文を返す唯一の経路・毎回監査）。
    ///
    /// 能力ゲートウェイ（http.request / script の http）内からのみ呼ぶ。`destination_host` を渡すと
    /// **平文を復号する前に宛先束縛（allowed_hosts）で検証**し、許可外ホストは平文を出さずに
    /// `DestinationDenied` で失敗させる（fail-closed をこのチョークポイントに寄せる・PIT-36）。
    /// 返した平文はレダクタへ登録して使う。
    pub async fn resolve(
        &self,
        ctx: &AuthContext,
        name: &str,
        destination_host: Option<&str>,
        trace_id: Option<&str>,
    ) -> Result<ResolvedSecret, SecretError> {
        // 参照名 → 暗号化された素材（tenant＋org スコープ）。同一 tenant 内でも別 org の
        // シークレットを注入させない（org 境界・ctx.org でスコープ）。
        let row: Option<SecretCipherRow> = sqlx::query_as(
            "SELECT id, ciphertext, nonce, encrypted_dek, dek_nonce, key_provider, enc_version, \
                    allowed_hosts \
                 FROM secret WHERE tenant_id = $1 AND org = $2 AND name = $3",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(name)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        let Some(row) = row else {
            return Err(SecretError::NotFound);
        };
        let id = row.id;

        // can_use 権限を確認（無ければ解決拒否＋監査 deny）。
        self.require(
            ctx,
            id,
            Relation::CanUse,
            AuditAction::SecretResolve,
            trace_id,
        )
        .await?;

        // 宛先束縛を**復号前に**検証する（許可外ホストへ平文を一切出さない・監査 deny）。
        if let Some(host) = destination_host {
            let binding = DestinationBinding::new(row.allowed_hosts.clone());
            if !binding.allows(host) {
                // 拒否イベントは Decision::Deny で記録する（record_audit は Allow 固定のため inline）。
                let _ = self
                    .audit
                    .record(
                        ctx,
                        AuditEntry {
                            action: AuditAction::SecretDestinationDenied,
                            object_type: "secret",
                            object_id: &id.to_string(),
                            decision: Decision::Deny,
                            trace_id,
                            metadata: json!({ "name": name, "host": host }),
                        },
                    )
                    .await;
                return Err(SecretError::DestinationDenied(host.to_string()));
            }
        }

        // DEK を解いて平文を復号。
        let wrapped = WrappedKey {
            encrypted_dek: row.encrypted_dek,
            nonce: row.dek_nonce,
            provider_id: row.key_provider,
        };
        let dek = self.key_provider.unwrap(&wrapped).await?;
        // 暗号文は行（tenant_id・org・id）へ束縛されている。別行から複製された暗号文は
        // ここで認証タグ不一致になり、平文を出さずに失敗する（#814）。行の org は WHERE で ctx.org。
        let binding = RowBinding {
            tenant_id: ctx.tenant_id(),
            org: ctx.org(),
            id,
        };
        let plaintext = binding.open(&dek.0, row.enc_version, &row.nonce, &row.ciphertext)?;
        // 旧版（AAD なし）は初回利用で現行版へ遅延再暗号化する。失敗しても旧版のまま復号可能なので
        // 解決自体は止めない（次回再試行・一括は shiki-admin secrets-reencrypt）。
        if row.enc_version == EncVersion::Legacy.as_db() {
            if let Err(e) =
                reencrypt::upgrade_row(&self.db, binding, &dek.0, &plaintext, &row.nonce).await
            {
                tracing::warn!(secret_id = %id, error = %e, "旧版シークレットの遅延再暗号化に失敗（旧版のまま）");
            }
        }

        // 解決イベントを毎回監査（run 相関は trace_id）。
        self.record_audit(
            ctx,
            AuditAction::SecretResolve,
            &id.to_string(),
            trace_id,
            json!({ "name": name }),
        )
        .await?;

        Ok(ResolvedSecret {
            id,
            name: name.to_string(),
            plaintext,
            binding: DestinationBinding::new(row.allowed_hosts),
        })
    }

    /// secret への relation を要求する（不足は監査 deny＋Forbidden・剥奪即時反映）。
    ///
    /// relation があっても、行の組織が `ctx.org()` と違えば NotFound（組織はテナントの中の隔離の境界・PIT-45）。
    async fn require(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        relation: Relation,
        action: AuditAction,
        trace_id: Option<&str>,
    ) -> Result<authz::FgaObject, SecretError> {
        let obj = ctx.ns().secret(&id.to_string());
        let check = async {
            self.authz
                .check(
                    &ctx.subject(),
                    relation,
                    &obj,
                    Consistency::HigherConsistency,
                )
                .await
                .map_err(|e| SecretError::Internal(e.to_string()))
        };
        let in_org = async {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM secret WHERE tenant_id = $1 AND org = $2 AND id = $3)",
            )
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(id)
            .fetch_one(&self.db)
            .await
            .map_err(map_db)
        };
        let (ok, in_org) = tokio::try_join!(check, in_org)?;
        if !ok {
            let _ = self
                .audit
                .record(
                    ctx,
                    AuditEntry {
                        action,
                        object_type: "secret",
                        object_id: &id.to_string(),
                        decision: Decision::Deny,
                        trace_id,
                        metadata: json!({ "relation": relation.as_str() }),
                    },
                )
                .await;
            return Err(SecretError::Forbidden);
        }
        if !in_org {
            return Err(SecretError::NotFound);
        }
        Ok(obj)
    }

    async fn record_audit(
        &self,
        ctx: &AuthContext,
        action: AuditAction,
        object_id: &str,
        trace_id: Option<&str>,
        metadata: serde_json::Value,
    ) -> Result<(), SecretError> {
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action,
                    object_type: "secret",
                    object_id,
                    decision: Decision::Allow,
                    trace_id,
                    metadata,
                },
            )
            .await
            .map_err(|e| SecretError::Internal(format!("audit: {e}")))
    }
}
