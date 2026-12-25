//! Webhook のトリガを持つ版の有効化を止める理由（engine.md §5.7.1・§5.7.2）。材料は API 層が引いて渡す。

use std::collections::BTreeSet;

use uuid::Uuid;

use crate::ir::validate::{ValidationError, UNKNOWN_WEBHOOK};

/// 有効化を止める理由のコード: この環境が Webhook を受けない（`gateway.hooks_port` が無い・鍵の提供者が無い）。
pub const WEBHOOK_UNAVAILABLE: &str = "ir.webhook_unavailable";
/// 有効化を止める理由のコード: テナントの停止スイッチがオフ。
pub const WEBHOOK_DISABLED: &str = "ir.webhook_disabled";

/// 有効化の時点の受け口の状況。
#[derive(Debug, Clone)]
pub enum WebhookReadiness {
    /// この環境が Webhook を受けない。
    Unavailable,
    /// テナントの停止スイッチがオフ。
    Disabled,
    /// 受ける。このワークフローにある受け口の id（`ids_of_workflow`）。
    Ready(BTreeSet<String>),
}

/// IR が指す受け口（`referenced`）を、有効化の時点の状況に照らす（空なら止めない）。
#[must_use]
pub fn webhook_enable_blockers(
    referenced: &BTreeSet<Uuid>,
    readiness: &WebhookReadiness,
) -> Vec<ValidationError> {
    if referenced.is_empty() {
        return Vec::new();
    }
    match readiness {
        WebhookReadiness::Unavailable => vec![ValidationError::new(
            WEBHOOK_UNAVAILABLE,
            "この環境では Webhook を受けられません",
        )],
        WebhookReadiness::Disabled => vec![ValidationError::new(
            WEBHOOK_DISABLED,
            "このテナントでは Webhook が許可されていません",
        )],
        WebhookReadiness::Ready(ids) => referenced
            .iter()
            .filter(|id| !ids.contains(&id.to_string()))
            .map(|id| {
                ValidationError::new(
                    UNKNOWN_WEBHOOK,
                    format!(
                        "このワークフローの Webhook の受け口（{id}）が見つかりません。トリガの設定で URL を発行し直してください。"
                    ),
                )
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(v: &[ValidationError]) -> Vec<&str> {
        v.iter().map(|e| e.code.as_str()).collect()
    }

    #[test]
    fn workflows_without_webhooks_are_never_blocked() {
        for r in [
            WebhookReadiness::Unavailable,
            WebhookReadiness::Disabled,
            WebhookReadiness::Ready(BTreeSet::new()),
        ] {
            assert!(webhook_enable_blockers(&BTreeSet::new(), &r).is_empty());
        }
    }

    #[test]
    fn webhooks_need_the_environment_the_tenant_and_the_row() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let refs: BTreeSet<Uuid> = [a, b].into_iter().collect();
        assert_eq!(
            codes(&webhook_enable_blockers(
                &refs,
                &WebhookReadiness::Unavailable
            )),
            vec![WEBHOOK_UNAVAILABLE]
        );
        let disabled = webhook_enable_blockers(&refs, &WebhookReadiness::Disabled);
        assert_eq!(codes(&disabled), vec![WEBHOOK_DISABLED]);
        assert_eq!(
            disabled[0].message,
            "このテナントでは Webhook が許可されていません"
        );
        let only_a = WebhookReadiness::Ready([a.to_string()].into_iter().collect());
        let missing = webhook_enable_blockers(&refs, &only_a);
        assert_eq!(codes(&missing), vec![UNKNOWN_WEBHOOK]);
        assert!(missing[0].message.contains(&b.to_string()));
        let both = WebhookReadiness::Ready([a.to_string(), b.to_string()].into_iter().collect());
        assert!(webhook_enable_blockers(&refs, &both).is_empty());
    }
}
