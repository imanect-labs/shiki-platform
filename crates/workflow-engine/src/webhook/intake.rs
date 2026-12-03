//! 受信の単一チョークポイント（`WebhookIntake`・engine.md §5.7.4〜§5.7.5）。
//!
//! 手順（リスナが HTTP の作法を確かめた後）:
//!
//! 2. IP の失敗のバケットの残りを見る（減らすのは 404・401 のときだけ）。
//! 3. URL のトークンの sha256 で経路を引き、テナントの文脈で受け口・有効化中のトリガ・停止スイッチを引く（どれが
//!    欠けても同じ 404）。
//! 4. 署名を確かめる（合わなければ 401）。
//! 5. 受け口とテナントのバケット（超えたら 429）。
//! 6. 1 つの Tx で、重複の判定 → queued の上限 → filter の評価 → 受信の記録 → 発火の行（pending）→ 受信の監査。
//! 7. commit の後、その発火の行を再試行と同じ経路でその場で起こす（落ちても scheduler の再試行が拾う）。
//!
//! Redis・DB に届かないときは何も記録せずに 503（fail-closed）。

use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, Utc};
use secrets::KeyProvider;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use storage::audit::{record_on, AuditAction, AuditEntry, Chain, Decision};
use uuid::Uuid;

use super::reject::{RejectAudit, RejectReason};
use super::signature::{self, IDEMPOTENCY_HEADER, SIGNATURE_HEADER};
use super::store::{
    open_text, row_seal, unwrap_dek, SealedRow, PURPOSE_PREV_SECRET, PURPOSE_SECRET,
};
use super::{token_hash, valid_token, WebhookContext, MAX_BODY_BYTES};
use crate::ratelimit::{BucketConfig, TokenBucket};
use crate::scheduler::firing::MAX_QUEUED_RUNS;
use crate::scheduler::{RunLauncher, SchedulerStore};
use crate::vocab::{EventSource, WebhookPayload};

/// Webhook のレート制限の Redis の名前空間（能力の呼び出しの `wf:ratelimit:` と分ける）。
pub const HOOK_NAMESPACE: &str = "wf:hook:";

/// レート制限の Redis を待つ上限。届かない Redis を待ち続けず、503 にする（fail-closed）。
const REDIS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// queued の上限で断ったときの `Retry-After`（秒）。
const QUEUE_FULL_RETRY_SECS: u64 = 60;

/// ペイロードの `headers` に載せないヘッダー（認証・cookie・署名・転送経路・ir.md §6.5）。
const HIDDEN_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    SIGNATURE_HEADER,
    "forwarded",
    "x-real-ip",
];

/// 3 段のレート制限（engine.md §5.7.5・デプロイ設定 `workflow.webhook.rate_limits` で変えられる）。
#[derive(Debug, Clone, Copy)]
pub struct WebhookLimits {
    /// IP の失敗（404・401）: 既定 30 回／分。
    pub ip_fail: BucketConfig,
    /// 受け口ごと: 既定 60 回／分・バースト 120。
    pub webhook: BucketConfig,
    /// テナントごと: 既定 600 回／分。
    pub tenant: BucketConfig,
}

impl Default for WebhookLimits {
    fn default() -> Self {
        WebhookLimits {
            ip_fail: BucketConfig {
                capacity: 30,
                refill_per_sec: 30.0 / 60.0,
            },
            webhook: BucketConfig {
                capacity: 120,
                refill_per_sec: 1.0,
            },
            tenant: BucketConfig {
                capacity: 600,
                refill_per_sec: 600.0 / 60.0,
            },
        }
    }
}

/// リスナが渡す受信（HTTP の作法は確かめ済み・`body` は JSON として読めた 256 KiB 以下）。
pub struct IncomingWebhook<'a> {
    /// URL の `/w/<token>` のトークン。
    pub token: &'a str,
    /// 信頼境界の契約で決めたクライアントの IP（分からなければ空）。
    pub client_ip: &'a str,
    /// 本文のバイト列そのまま（署名の材料）。
    pub body: &'a [u8],
    /// 本文を JSON として読んだ値。
    pub json: Value,
    /// URL のクエリ（並び順のまま）。
    pub query: Vec<(String, String)>,
    /// 要求のヘッダー（名前は小文字・並び順のまま）。
    pub headers: Vec<(String, String)>,
}

/// 受信の結果（リスナが HTTP の応答にする。本文は `{ "error": "<code>" }` か 202 の本文だけ）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntakeOutcome {
    /// 202（受け付けた・同じ受信の送り直し）。
    Accepted { delivery_id: Uuid, duplicate: bool },
    /// 404（URL が無い・失効・トリガが有効でない・削除済み・停止中を区別しない）。
    NotFound,
    /// 401（署名が無い・合わない・時刻が外れた・冪等キーの形が違うを区別しない）。
    Unauthorized,
    /// 413（本文が大きすぎる。リスナが先に断るので、ここに来るのは契約違反だけ）。
    TooLarge,
    /// 429 ＋ `Retry-After`。
    RateLimited { retry_after_secs: u64 },
    /// 503（Redis・DB に届かない・fail-closed）。
    Unavailable,
}

impl IntakeOutcome {
    /// HTTP の状態コード。
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            IntakeOutcome::Accepted { .. } => 202,
            IntakeOutcome::NotFound => 404,
            IntakeOutcome::Unauthorized => 401,
            IntakeOutcome::TooLarge => 413,
            IntakeOutcome::RateLimited { .. } => 429,
            IntakeOutcome::Unavailable => 503,
        }
    }

    /// 応答の本文（理由の文は返さない）。
    #[must_use]
    pub fn body(&self) -> Value {
        match self {
            IntakeOutcome::Accepted {
                delivery_id,
                duplicate,
            } => json!({ "delivery_id": delivery_id, "duplicate": duplicate }),
            IntakeOutcome::NotFound => json!({ "error": "not_found" }),
            IntakeOutcome::Unauthorized => json!({ "error": "unauthorized" }),
            IntakeOutcome::TooLarge => json!({ "error": "payload_too_large" }),
            IntakeOutcome::RateLimited { .. } => json!({ "error": "rate_limited" }),
            IntakeOutcome::Unavailable => json!({ "error": "unavailable" }),
        }
    }

    /// `Retry-After`（秒・429 のときだけ）。
    #[must_use]
    pub fn retry_after_secs(&self) -> Option<u64> {
        match self {
            IntakeOutcome::RateLimited { retry_after_secs } => Some(*retry_after_secs),
            _ => None,
        }
    }
}

/// 引き当てた受け口（3. の結果）。
struct Found {
    ctx: WebhookContext,
    trigger_id: String,
    filter: Option<Value>,
    sealed: SealedRow,
}

/// 6. の結果。
enum Recorded {
    Accepted {
        delivery_id: Uuid,
        /// 発火の行（filter に合わなければ無い）。
        firing: Option<i64>,
    },
    Duplicate(Uuid),
    QueueFull,
}

/// 内部の失敗（どれも 503 にする）。
#[derive(Debug, thiserror::Error)]
enum IntakeError {
    #[error("db: {0}")]
    Db(#[from] sqlx::Error),
    #[error("redis: {0}")]
    Redis(String),
    #[error("暗号: {0}")]
    Crypto(#[from] secrets::CryptoError),
    #[error("監査: {0}")]
    Audit(String),
}

/// 監査の合成の主体（`webhook:<tenant>|<webhook_id>`）の文脈。tenant_id が不正なら `None`。
pub(super) fn synthetic_ctx(ctx: &WebhookContext) -> Option<authz::AuthContext> {
    let tenant = authz::TenantId::parse(ctx.tenant_id.clone()).ok()?;
    Some(authz::AuthContext::new(
        authz::Principal {
            kind: authz::PrincipalKind::User,
            id: ctx.actor_id(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(ctx.tenant_id.clone()),
        },
        ctx.org.clone(),
        tenant,
    ))
}

/// ヘッダーの値（同じ名前が並べば最後）。
fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// ペイロードの `headers`（小文字の名前 → 値・同じ名前は `, ` でつなぐ・隠すヘッダーは載せない）。
fn visible_headers(headers: &[(String, String)]) -> Map<String, Value> {
    let mut out: Map<String, Value> = Map::new();
    for (k, v) in headers {
        let name = k.to_ascii_lowercase();
        if HIDDEN_HEADERS.contains(&name.as_str()) || name.starts_with("x-forwarded-") {
            continue;
        }
        let joined = match out.get(&name).and_then(Value::as_str) {
            Some(prev) => format!("{prev}, {v}"),
            None => v.clone(),
        };
        out.insert(name, Value::String(joined));
    }
    out
}

/// ペイロードの `query`（名前 → 値・同じ名前は最後の値）。
fn query_map(query: &[(String, String)]) -> Map<String, Value> {
    query
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect()
}

/// IP の失敗のバケットの鍵（IP は sha256 にして Redis にも残さない）。
fn ip_key(ip: &str) -> String {
    format!("ipfail:{}", hex::encode(Sha256::digest(ip.as_bytes())))
}

/// 受信の単一チョークポイント。
pub struct WebhookIntake {
    db: PgPool,
    keys: Arc<dyn KeyProvider>,
    /// `None` は Redis が無い構成（受け付けない・503）。
    bucket: Option<TokenBucket>,
    limits: WebhookLimits,
    scheduler: SchedulerStore,
    launcher: Arc<dyn RunLauncher>,
    rejects: Arc<RejectAudit>,
}

impl WebhookIntake {
    #[must_use]
    pub fn new(
        db: PgPool,
        keys: Arc<dyn KeyProvider>,
        bucket: Option<TokenBucket>,
        limits: WebhookLimits,
        launcher: Arc<dyn RunLauncher>,
        rejects: Arc<RejectAudit>,
    ) -> Self {
        WebhookIntake {
            scheduler: SchedulerStore::new(db.clone()),
            db,
            keys,
            bucket,
            limits,
            launcher,
            rejects,
        }
    }

    /// 断った受信のまとめ（1 分に 1 回 [`RejectAudit::flush`] を呼ぶ）。
    #[must_use]
    pub fn rejects(&self) -> &Arc<RejectAudit> {
        &self.rejects
    }

    /// 受信 1 件を処理する。
    pub async fn receive(&self, req: IncomingWebhook<'_>) -> IntakeOutcome {
        match self.receive_inner(req).await {
            Ok(out) => out,
            Err(e) => {
                tracing::warn!(error = %e, "Webhook の受信を処理できない（503）");
                IntakeOutcome::Unavailable
            }
        }
    }

    async fn take(
        &self,
        key: &str,
        cfg: BucketConfig,
        need: u32,
        cost: u32,
    ) -> Result<crate::ratelimit::Take, IntakeError> {
        let Some(bucket) = &self.bucket else {
            return Err(IntakeError::Redis("レート制限の Redis が無い".into()));
        };
        tokio::time::timeout(
            REDIS_TIMEOUT,
            bucket.take(HOOK_NAMESPACE, key, cfg, need, cost),
        )
        .await
        .map_err(|_| IntakeError::Redis("レート制限の Redis が応答しない".into()))?
        .map_err(|e| IntakeError::Redis(e.to_string()))
    }

    async fn receive_inner(&self, req: IncomingWebhook<'_>) -> Result<IntakeOutcome, IntakeError> {
        if req.body.len() > MAX_BODY_BYTES {
            return Ok(IntakeOutcome::TooLarge);
        }
        // 2. IP の失敗のバケット（残りを見るだけ）。
        let ip_key = ip_key(req.client_ip);
        let ip = self.take(&ip_key, self.limits.ip_fail, 1, 0).await?;
        if !ip.allowed {
            return Ok(IntakeOutcome::RateLimited {
                retry_after_secs: ip.retry_after_secs,
            });
        }
        // 3. 引き当て。
        let found = if valid_token(req.token) {
            self.lookup(req.token).await?
        } else {
            None
        };
        let Some(found) = found else {
            self.take(&ip_key, self.limits.ip_fail, 0, 1).await?;
            return Ok(IntakeOutcome::NotFound);
        };
        // 4. 署名。
        let now = Utc::now();
        let verified = self.verify(&found, &req, now.timestamp()).await?;
        let Some((t, idempotency_key)) = verified else {
            self.take(&ip_key, self.limits.ip_fail, 0, 1).await?;
            self.rejects.note(&found.ctx, RejectReason::Signature);
            return Ok(IntakeOutcome::Unauthorized);
        };
        // 5. 受け口とテナントのバケット。
        let ctx = &found.ctx;
        let wh = self
            .take(
                &format!("wh:{}:{}", ctx.tenant_id, ctx.webhook_id),
                self.limits.webhook,
                1,
                1,
            )
            .await?;
        if !wh.allowed {
            self.rejects.note(ctx, RejectReason::WebhookRate);
            return Ok(IntakeOutcome::RateLimited {
                retry_after_secs: wh.retry_after_secs,
            });
        }
        let tn = self
            .take(
                &format!("tenant:{}", ctx.tenant_id),
                self.limits.tenant,
                1,
                1,
            )
            .await?;
        if !tn.allowed {
            self.rejects.note(ctx, RejectReason::TenantRate);
            return Ok(IntakeOutcome::RateLimited {
                retry_after_secs: tn.retry_after_secs,
            });
        }
        // 6. 記録と発火の行。
        let dedupe = signature::dedupe_key(t, idempotency_key.as_deref(), req.body);
        let recorded = self.record(&found, &req, &dedupe, now, &ip_key).await?;
        match recorded {
            Recorded::Duplicate(delivery_id) => Ok(IntakeOutcome::Accepted {
                delivery_id,
                duplicate: true,
            }),
            Recorded::QueueFull => {
                self.rejects.note(ctx, RejectReason::QueueFull);
                Ok(IntakeOutcome::RateLimited {
                    retry_after_secs: QUEUE_FULL_RETRY_SECS,
                })
            }
            Recorded::Accepted {
                delivery_id,
                firing,
            } => {
                // 7. その場で起こす（失敗しても受け付けは済んでいる。pending の行を scheduler の再試行が拾う）。
                if let Some(event_id) = firing {
                    if let Err(e) = self
                        .scheduler
                        .fire_pending_now(
                            &ctx.tenant_id,
                            &found.trigger_id,
                            event_id,
                            self.launcher.as_ref(),
                        )
                        .await
                    {
                        tracing::warn!(tenant = %ctx.tenant_id, webhook = %ctx.webhook_id, error = %e, "Webhook の発火をその場で起こせない（再試行に任せる）");
                    }
                }
                Ok(IntakeOutcome::Accepted {
                    delivery_id,
                    duplicate: false,
                })
            }
        }
    }

    /// 3. 引き当て（経路 → テナントの文脈で受け口・有効化中のトリガ・停止スイッチ）。
    async fn lookup(&self, token: &str) -> Result<Option<Found>, IntakeError> {
        let hash = token_hash(token);
        // 経路の表は RLS の対象外（テナントの分からない要求から引く）。
        let route: Option<(String, Uuid)> = sqlx::query_as(
            "SELECT tenant_id, webhook_id FROM workflow_webhook_route WHERE token_hash = $1",
        )
        .bind(&hash[..])
        .fetch_optional(&self.db)
        .await?;
        let Some((tenant_id, webhook_id)) = route else {
            return Ok(None);
        };
        let Ok(tenant) = authz::TenantId::parse(tenant_id.clone()) else {
            return Ok(None);
        };
        #[derive(sqlx::FromRow)]
        struct Row {
            workflow_id: Uuid,
            trigger_id: String,
            filter: Option<sqlx::types::Json<Value>>,
            #[sqlx(flatten)]
            sealed: SealedRow,
        }
        let mut tx = self.db.begin().await?;
        storage::db_tenant::set_tenant(&mut tx, &tenant).await?;
        let row: Option<Row> = sqlx::query_as(
            "SELECT w.workflow_id, t.trigger_id, t.spec->'filter' AS filter, \
                    w.org, w.token_sealed, w.token_nonce, w.secret_sealed, w.secret_nonce, \
                    w.prev_secret_sealed, w.prev_secret_nonce, w.prev_secret_expires_at, \
                    w.encrypted_dek, w.dek_nonce, w.key_provider, w.enc_version \
               FROM workflow_webhook w \
               JOIN tenant tn \
                 ON tn.tenant_id = w.tenant_id AND tn.status = 'active' \
                AND tn.workflow_webhook_enabled \
               JOIN artifact a \
                 ON a.tenant_id = w.tenant_id AND a.id = w.workflow_id AND a.kind = 'workflow' \
                AND a.deleted_at IS NULL \
               JOIN workflow_registration r \
                 ON r.tenant_id = w.tenant_id AND r.workflow_id = w.workflow_id \
                AND r.status = 'enabled' \
               JOIN workflow_trigger t \
                 ON t.tenant_id = w.tenant_id AND t.workflow_id = w.workflow_id \
                AND t.enabled AND t.kind = 'event' AND t.source = $3 \
                AND t.scope_webhook = w.webhook_id::text AND t.version = r.enabled_version \
              WHERE w.tenant_id = $1 AND w.webhook_id = $2 \
              ORDER BY t.trigger_id LIMIT 1",
        )
        .bind(&tenant_id)
        .bind(webhook_id)
        .bind(EventSource::WebhookReceived.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row.map(|r| Found {
            ctx: WebhookContext {
                tenant_id,
                org: r.sealed.org.clone(),
                workflow_id: r.workflow_id,
                webhook_id,
            },
            trigger_id: r.trigger_id,
            filter: r.filter.map(|j| j.0),
            sealed: r.sealed,
        }))
    }

    /// 4. 署名を確かめる。通れば (署名の時刻, 冪等キー)。
    async fn verify(
        &self,
        found: &Found,
        req: &IncomingWebhook<'_>,
        now_unix: i64,
    ) -> Result<Option<(i64, Option<String>)>, IntakeError> {
        let Some(sig) = header(&req.headers, SIGNATURE_HEADER).and_then(signature::parse_signature)
        else {
            return Ok(None);
        };
        let idempotency_key = header(&req.headers, IDEMPOTENCY_HEADER);
        if idempotency_key.is_some_and(|k| !signature::valid_idempotency_key(k)) {
            return Ok(None);
        }
        let s = &found.sealed;
        let dek = unwrap_dek(self.keys.as_ref(), s).await?;
        let seal = row_seal(&found.ctx.tenant_id, &s.org, found.ctx.webhook_id);
        let current = zeroize::Zeroizing::new(open_text(
            &seal,
            &dek,
            s.enc_version,
            PURPOSE_SECRET,
            &s.secret_nonce,
            &s.secret_sealed,
        )?);
        let mut secrets = vec![current];
        if let (Some(ct), Some(nonce), Some(expires)) = (
            &s.prev_secret_sealed,
            &s.prev_secret_nonce,
            s.prev_secret_expires_at,
        ) {
            if expires > Utc::now() {
                secrets.push(zeroize::Zeroizing::new(open_text(
                    &seal,
                    &dek,
                    s.enc_version,
                    PURPOSE_PREV_SECRET,
                    nonce,
                    ct,
                )?));
            }
        }
        let keys: Vec<&str> = secrets.iter().map(|s| s.as_str()).collect();
        if signature::verify(&sig, &keys, idempotency_key, req.body, now_unix) {
            Ok(Some((sig.t, idempotency_key.map(str::to_string))))
        } else {
            Ok(None)
        }
    }

    /// 6. 受信の記録と発火の行を 1 つの Tx で入れる。
    async fn record(
        &self,
        found: &Found,
        req: &IncomingWebhook<'_>,
        dedupe: &str,
        now: DateTime<Utc>,
        ip_key: &str,
    ) -> Result<Recorded, IntakeError> {
        let ctx = &found.ctx;
        let tenant = authz::TenantId::parse(ctx.tenant_id.clone())
            .map_err(|e| IntakeError::Audit(e.to_string()))?;
        let mut tx = self.db.begin().await?;
        storage::db_tenant::set_tenant(&mut tx, &tenant).await?;
        // 同じ受信の送り直し（署名で守った値だけから作った鍵）。
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT delivery_id FROM webhook_delivery \
             WHERE tenant_id = $1 AND webhook_id = $2 AND dedupe_key = $3",
        )
        .bind(&ctx.tenant_id)
        .bind(ctx.webhook_id)
        .bind(dedupe)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(id) = existing {
            tx.commit().await?;
            return Ok(Recorded::Duplicate(id));
        }
        // queued の上限なら何も書かない（送り手は後で同じ要求を送り直せる）。
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM workflow_run \
             WHERE tenant_id = $1 AND workflow_id = $2 AND status = 'queued'",
        )
        .bind(&ctx.tenant_id)
        .bind(ctx.workflow_id)
        .fetch_one(&mut *tx)
        .await?;
        if queued >= MAX_QUEUED_RUNS {
            tx.rollback().await?;
            return Ok(Recorded::QueueFull);
        }
        let delivery_id = Uuid::new_v4();
        let payload = serde_json::to_value(WebhookPayload {
            delivery_id: delivery_id.to_string(),
            received_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
            body: req.json.clone(),
            query: query_map(&req.query),
            headers: visible_headers(&req.headers),
        })
        .unwrap_or(Value::Null);
        let admits = crate::scheduler::store::trigger_filter_admits(
            found.filter.as_ref(),
            &payload,
            &ctx.tenant_id,
            &found.trigger_id,
        );
        let body_bytes = i32::try_from(req.body.len()).unwrap_or(i32::MAX);
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO webhook_delivery \
                 (tenant_id, delivery_id, webhook_id, trigger_id, dedupe_key, body_bytes, filtered, \
                  received_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (tenant_id, webhook_id, dedupe_key) DO NOTHING RETURNING id",
        )
        .bind(&ctx.tenant_id)
        .bind(delivery_id)
        .bind(ctx.webhook_id)
        .bind(&found.trigger_id)
        .bind(dedupe)
        .bind(body_bytes)
        .bind(!admits)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(id) = id else {
            // 並行した同じ受信が先に入れた。
            let first: Uuid = sqlx::query_scalar(
                "SELECT delivery_id FROM webhook_delivery \
                 WHERE tenant_id = $1 AND webhook_id = $2 AND dedupe_key = $3",
            )
            .bind(&ctx.tenant_id)
            .bind(ctx.webhook_id)
            .bind(dedupe)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(Recorded::Duplicate(first));
        };
        let firing = if admits {
            sqlx::query(
                "INSERT INTO trigger_firing \
                     (tenant_id, trigger_id, event_id, outcome, next_attempt_at, payload) \
                 VALUES ($1, $2, $3, 'pending', $4, $5)",
            )
            .bind(&ctx.tenant_id)
            .bind(&found.trigger_id)
            .bind(-id)
            .bind(now)
            .bind(sqlx::types::Json(&payload))
            .execute(&mut *tx)
            .await?;
            Some(-id)
        } else {
            None
        };
        let auth = synthetic_ctx(ctx).ok_or_else(|| IntakeError::Audit("tenant_id".into()))?;
        let object_id = ctx.webhook_id.to_string();
        record_on(
            &mut tx,
            &auth,
            AuditEntry {
                action: AuditAction::WorkflowWebhookReceive,
                object_type: "workflow_webhook",
                object_id: &object_id,
                decision: Decision::Allow,
                trace_id: None,
                metadata: json!({
                    "delivery_id": delivery_id,
                    "workflow_id": ctx.workflow_id,
                    "ip_sha256": ip_key.trim_start_matches("ipfail:"),
                    "body_bytes": body_bytes,
                    "filtered": !admits,
                }),
            },
            Chain::No,
        )
        .await
        .map_err(|e| IntakeError::Audit(e.to_string()))?;
        tx.commit().await?;
        Ok(Recorded::Accepted {
            delivery_id,
            firing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn hidden_headers_are_dropped_and_repeats_joined() {
        let h = visible_headers(&pairs(&[
            ("Authorization", "Bearer x"),
            ("proxy-authorization", "x"),
            ("cookie", "a=b"),
            ("shiki-signature", "t=1,v1=00"),
            ("forwarded", "for=1.2.3.4"),
            ("x-forwarded-for", "1.2.3.4"),
            ("X-Forwarded-Proto", "https"),
            ("x-real-ip", "1.2.3.4"),
            ("Content-Type", "application/json"),
            ("x-github-event", "push"),
            ("accept", "a"),
            ("accept", "b"),
            ("shiki-idempotency-key", "k"),
        ]));
        assert_eq!(
            Value::Object(h),
            json!({
                "content-type": "application/json",
                "x-github-event": "push",
                "accept": "a, b",
                "shiki-idempotency-key": "k"
            })
        );
    }

    #[test]
    fn query_keeps_the_last_value() {
        let q = query_map(&pairs(&[("a", "1"), ("b", "2"), ("a", "3")]));
        assert_eq!(Value::Object(q), json!({ "a": "3", "b": "2" }));
    }

    #[test]
    fn headers_are_found_case_insensitively_last_wins() {
        let h = pairs(&[("Shiki-Signature", "a"), ("shiki-signature", "b")]);
        assert_eq!(header(&h, SIGNATURE_HEADER), Some("b"));
        assert_eq!(header(&h, IDEMPOTENCY_HEADER), None);
    }

    #[test]
    fn ip_keys_hide_the_address() {
        let k = ip_key("203.0.113.9");
        assert!(k.starts_with("ipfail:") && !k.contains("203"));
        assert_eq!(k, ip_key("203.0.113.9"));
        assert_ne!(k, ip_key("203.0.113.10"));
    }

    #[test]
    fn outcomes_map_to_http() {
        let id = Uuid::nil();
        let cases = [
            (
                IntakeOutcome::Accepted {
                    delivery_id: id,
                    duplicate: true,
                },
                202,
            ),
            (IntakeOutcome::NotFound, 404),
            (IntakeOutcome::Unauthorized, 401),
            (IntakeOutcome::TooLarge, 413),
            (
                IntakeOutcome::RateLimited {
                    retry_after_secs: 7,
                },
                429,
            ),
            (IntakeOutcome::Unavailable, 503),
        ];
        for (o, status) in cases {
            assert_eq!(o.status(), status);
            let body = o.body();
            if status == 202 {
                assert_eq!(body, json!({ "delivery_id": id, "duplicate": true }));
            } else {
                assert!(body["error"].is_string() && body.as_object().unwrap().len() == 1);
            }
            assert_eq!(o.retry_after_secs(), (status == 429).then_some(7));
        }
    }

    #[test]
    fn default_limits_match_the_design() {
        let l = WebhookLimits::default();
        assert_eq!(l.ip_fail.capacity, 30);
        assert_eq!(l.webhook.capacity, 120);
        assert!((l.webhook.refill_per_sec - 1.0).abs() < f64::EPSILON);
        assert_eq!(l.tenant.capacity, 600);
        assert!((l.tenant.refill_per_sec - 10.0).abs() < f64::EPSILON);
    }
}
