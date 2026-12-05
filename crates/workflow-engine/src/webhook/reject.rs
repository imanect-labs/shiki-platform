//! 断った受信の監査のまとめ（`workflow.webhook.reject`・engine.md §5.7.8）。
//!
//! 引き当てた後に断った受信（401・webhook とテナントの段の 429・queued の上限の 429）は、受け口ごと・理由ごとに
//! 回数を数え、[`RejectAudit::flush`] が 1 分に 1 回、まとめて 1 行ずつ監査に残す（総当たりで監査の表を膨らませ
//! ない）。数はこのプロセスの分だけで、レプリカごとに 1 行になる。引き当ての前に断ったもの（IP の段の 429・404）は
//! テナントが分からないので数えない。
//!
//! 数える受け口の数には上限（[`MAX_KEYS`]）を置き、超えた分は数えずに警告だけ出す（メモリを使い切らない）。

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::json;
use sqlx::PgPool;
use storage::audit::{AuditAction, AuditEntry, AuditRecorder, Decision};
use uuid::Uuid;

use super::WebhookContext;

/// まとめる受け口×理由の数の上限。
pub(crate) const MAX_KEYS: usize = 10_000;

/// 断った理由（監査の `reason`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RejectReason {
    /// 署名が無い・合わない・時刻が外れた・冪等キーの形が違う（401）。
    Signature,
    /// 受け口ごとのレート制限（429）。
    WebhookRate,
    /// テナントのレート制限（429）。
    TenantRate,
    /// ワークフローの queued の run が上限（429）。
    QueueFull,
}

impl RejectReason {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RejectReason::Signature => "signature",
            RejectReason::WebhookRate => "webhook_rate_limited",
            RejectReason::TenantRate => "tenant_rate_limited",
            RejectReason::QueueFull => "queue_full",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    tenant_id: String,
    org: String,
    workflow_id: Uuid,
    webhook_id: Uuid,
    reason: RejectReason,
}

/// 断った受信の回数（プロセス内）。
#[derive(Debug, Default)]
pub struct RejectAudit {
    counts: Mutex<HashMap<Key, u64>>,
}

impl RejectAudit {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 断った受信を 1 つ数える。
    pub fn note(&self, ctx: &WebhookContext, reason: RejectReason) {
        let key = Key {
            tenant_id: ctx.tenant_id.clone(),
            org: ctx.org.clone(),
            workflow_id: ctx.workflow_id,
            webhook_id: ctx.webhook_id,
            reason,
        };
        let Ok(mut counts) = self.counts.lock() else {
            return;
        };
        if counts.len() >= MAX_KEYS && !counts.contains_key(&key) {
            tracing::warn!(
                tenant = %ctx.tenant_id,
                webhook = %ctx.webhook_id,
                reason = reason.as_str(),
                "Webhook の拒否の数を数えきれない（まとめる受け口が多すぎる）"
            );
            return;
        }
        *counts.entry(key).or_insert(0) += 1;
    }

    /// 数えた分を取り出して空にする。
    fn drain(&self) -> Vec<(Key, u64)> {
        self.counts
            .lock()
            .map(|mut c| c.drain().collect())
            .unwrap_or_default()
    }

    /// 数えた分を監査に 1 行ずつ残す（1 分に 1 回呼ぶ）。書けなかった行は警告して捨てる。書いた行の数を返す。
    pub async fn flush(&self, db: &PgPool) -> usize {
        let recorder = AuditRecorder::new(db.clone());
        let mut written = 0;
        for (key, count) in self.drain() {
            let ctx = WebhookContext {
                tenant_id: key.tenant_id.clone(),
                org: key.org.clone(),
                workflow_id: key.workflow_id,
                webhook_id: key.webhook_id,
            };
            let Some(auth) = super::intake::synthetic_ctx(&ctx) else {
                continue;
            };
            let object_id = key.webhook_id.to_string();
            let entry = AuditEntry {
                action: AuditAction::WorkflowWebhookReject,
                object_type: "workflow_webhook",
                object_id: &object_id,
                decision: Decision::Deny,
                trace_id: None,
                metadata: json!({
                    "reason": key.reason.as_str(),
                    "count": count,
                    "workflow_id": key.workflow_id,
                }),
            };
            match recorder.record(&auth, entry).await {
                Ok(()) => written += 1,
                Err(e) => {
                    tracing::warn!(tenant = %key.tenant_id, webhook = %key.webhook_id, error = %e, "Webhook の拒否の監査を書けない");
                }
            }
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(n: u128) -> WebhookContext {
        WebhookContext {
            tenant_id: "t".into(),
            org: "o".into(),
            workflow_id: Uuid::from_u128(1),
            webhook_id: Uuid::from_u128(n),
        }
    }

    #[test]
    fn counts_per_webhook_and_reason() {
        let a = RejectAudit::new();
        a.note(&ctx(1), RejectReason::Signature);
        a.note(&ctx(1), RejectReason::Signature);
        a.note(&ctx(1), RejectReason::QueueFull);
        a.note(&ctx(2), RejectReason::Signature);
        let mut got: Vec<(u128, &str, u64)> = a
            .drain()
            .into_iter()
            .map(|(k, n)| (k.webhook_id.as_u128(), k.reason.as_str(), n))
            .collect();
        got.sort_unstable();
        assert_eq!(
            got,
            vec![
                (1, "queue_full", 1),
                (1, "signature", 2),
                (2, "signature", 1)
            ]
        );
        assert!(a.drain().is_empty(), "取り出したら空になる");
    }

    #[test]
    fn keys_are_capped() {
        let a = RejectAudit::new();
        for n in 0..=(MAX_KEYS as u128) {
            a.note(&ctx(n), RejectReason::WebhookRate);
        }
        // すでにある鍵は上限でも数える。
        a.note(&ctx(0), RejectReason::WebhookRate);
        let drained = a.drain();
        assert_eq!(drained.len(), MAX_KEYS);
        assert!(drained
            .iter()
            .any(|(k, n)| k.webhook_id.as_u128() == 0 && *n == 2));
        for r in [
            RejectReason::Signature,
            RejectReason::WebhookRate,
            RejectReason::TenantRate,
            RejectReason::QueueFull,
        ] {
            assert!(!r.as_str().is_empty());
        }
    }
}
