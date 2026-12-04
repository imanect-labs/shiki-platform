//! Webhook の受信のレート制限の設定（`workflow.webhook.rate_limits`・engine.md §5.7.5）。

use serde::{Deserialize, Serialize};
use workflow_engine::ratelimit::BucketConfig;
use workflow_engine::webhook::WebhookLimits;

/// `workflow.webhook` の設定。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WebhookConfig {
    #[serde(default)]
    pub rate_limits: WebhookRateLimits,
}

/// 3 段のレート制限（回／分）。0 は書けない（受けないなら `gateway.hooks_port` を外す）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WebhookRateLimits {
    /// IP ごとの失敗（404・401）の回数／分。
    #[serde(default = "default_ip_fail")]
    pub ip_failures_per_min: u32,
    /// 受け口ごとの回数／分。
    #[serde(default = "default_webhook")]
    pub webhook_per_min: u32,
    /// 受け口ごとのバースト。
    #[serde(default = "default_webhook_burst")]
    pub webhook_burst: u32,
    /// テナントごとの回数／分。
    #[serde(default = "default_tenant")]
    pub tenant_per_min: u32,
}

fn default_ip_fail() -> u32 {
    30
}
fn default_webhook() -> u32 {
    60
}
fn default_webhook_burst() -> u32 {
    120
}
fn default_tenant() -> u32 {
    600
}

impl Default for WebhookRateLimits {
    fn default() -> Self {
        WebhookRateLimits {
            ip_failures_per_min: default_ip_fail(),
            webhook_per_min: default_webhook(),
            webhook_burst: default_webhook_burst(),
            tenant_per_min: default_tenant(),
        }
    }
}

impl WebhookRateLimits {
    /// 受付に渡す上限（0 の値は 1 に上げる・バーストは毎分の値より小さくしない）。
    #[must_use]
    pub fn to_limits(self) -> WebhookLimits {
        let per_min = |n: u32| f64::from(n.max(1)) / 60.0;
        WebhookLimits {
            ip_fail: BucketConfig {
                capacity: self.ip_failures_per_min.max(1),
                refill_per_sec: per_min(self.ip_failures_per_min),
            },
            webhook: BucketConfig {
                capacity: self.webhook_burst.max(self.webhook_per_min).max(1),
                refill_per_sec: per_min(self.webhook_per_min),
            },
            tenant: BucketConfig {
                capacity: self.tenant_per_min.max(1),
                refill_per_sec: per_min(self.tenant_per_min),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_engine() {
        let l = WebhookRateLimits::default().to_limits();
        let e = WebhookLimits::default();
        assert_eq!(l.ip_fail.capacity, e.ip_fail.capacity);
        assert!((l.ip_fail.refill_per_sec - e.ip_fail.refill_per_sec).abs() < 1e-9);
        assert_eq!(l.webhook.capacity, e.webhook.capacity);
        assert!((l.webhook.refill_per_sec - e.webhook.refill_per_sec).abs() < 1e-9);
        assert_eq!(l.tenant.capacity, e.tenant.capacity);
        assert!((l.tenant.refill_per_sec - e.tenant.refill_per_sec).abs() < 1e-9);
    }

    #[test]
    fn zero_and_small_bursts_are_lifted() {
        let l = WebhookRateLimits {
            ip_failures_per_min: 0,
            webhook_per_min: 90,
            webhook_burst: 10,
            tenant_per_min: 0,
        }
        .to_limits();
        assert_eq!(l.ip_fail.capacity, 1);
        assert_eq!(l.webhook.capacity, 90);
        assert_eq!(l.tenant.capacity, 1);
        let c: WebhookConfig =
            serde_json::from_str(r#"{"rate_limits":{"tenant_per_min":1200}}"#).unwrap();
        assert_eq!(c.rate_limits.tenant_per_min, 1200);
        assert_eq!(c.rate_limits.webhook_burst, 120);
    }
}
