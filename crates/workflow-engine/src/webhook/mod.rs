//! Webhook の受信（`webhook.received`・GAP-21・#1474）。設計の正は docs/workflow/engine.md §5.7・ir.md §6.5。
//!
//! 認証の無い面から run を起こす初めての経路なので、匿名の書き込み面（PIT-58・PIT-92）と同じ決まりで作る。
//!
//! - 受け口の行（[`WebhookStore`]）: 発行・鍵と URL の作り直し・消去・URL の表示・最近の受信・テナントの停止スイッチ。
//!   操作する人の権限（ワークフローの editor 以上）は API 層が確かめる。
//! - 受信の単一チョークポイント（[`WebhookIntake`]）。URL の引き当て・署名の確かめ・レート制限・冪等・発火・監査を
//!   ここに閉じる。HTTP の作法（メソッド・大きさ・Content-Type）は hooks のリスナが持つ。
//! - 署名と冪等キーの決まり（[`signature`]・純粋な関数）。
//!
//! テナント・ワークフロー・トリガは **URL のトークンから引いた行だけ**から決める（本文・クエリ・ヘッダーの値は宛先に
//! 使わない・PIT-58 ①）。[`WebhookContext`] は認可の根拠ではなく、監査と多テナントの絞り込みの帰属情報。

mod intake;
mod readiness;
mod reject;
pub mod signature;
mod store;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rand::RngCore;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub use intake::{IncomingWebhook, IntakeOutcome, WebhookIntake, WebhookLimits, HOOK_NAMESPACE};
pub use readiness::{
    webhook_enable_blockers, WebhookReadiness, WEBHOOK_DISABLED, WEBHOOK_UNAVAILABLE,
};
pub use reject::{RejectAudit, RejectReason};
pub use store::{
    DeliveryView, IssuedWebhook, WebhookError, WebhookStore, WebhookView, PREV_SECRET_GRACE,
};

/// 受け口の本文の上限（256 KiB・リスナが読み切らずに 413 で断る）。
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// 署名の鍵の接頭辞（送り手が鍵の種類を取り違えないように）。
pub const SECRET_PREFIX: &str = "whsec_";
/// URL のトークンの長さ（32 バイトの base64url・パディングなし）。
pub const TOKEN_LEN: usize = 43;
/// 最近の受信の件数の上限（エディタのトリガの設定に出す）。
pub const RECENT_DELIVERIES_LIMIT: i64 = 50;

/// 受け口の帰属（URL のトークンから引いた行だけから決める）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookContext {
    pub tenant_id: String,
    pub org: String,
    pub workflow_id: Uuid,
    pub webhook_id: Uuid,
}

impl WebhookContext {
    /// 監査の合成の主体（`webhook:<tenant>|<webhook_id>`・engine.md §5.7.8）。
    #[must_use]
    pub fn actor_id(&self) -> String {
        format!("webhook:{}|{}", self.tenant_id, self.webhook_id)
    }
}

fn random_32() -> [u8; 32] {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    b
}

/// 新しい URL のトークン（32 バイトの乱数の base64url・43 字）。
#[must_use]
pub(crate) fn new_token() -> String {
    URL_SAFE_NO_PAD.encode(random_32())
}

/// 新しい署名の鍵（`whsec_` ＋ 32 バイトの乱数の base64url）。HMAC の鍵はこの文字列の UTF-8 のバイト列そのもの。
#[must_use]
pub(crate) fn new_secret() -> String {
    format!("{SECRET_PREFIX}{}", URL_SAFE_NO_PAD.encode(random_32()))
}

/// URL のトークンの形（base64url の 43 字）か。形の違うものは引き当てずに 404 にする。
#[must_use]
pub fn valid_token(token: &str) -> bool {
    token.len() == TOKEN_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// URL のトークンの sha256（`workflow_webhook_route` の鍵）。
#[must_use]
pub(crate) fn token_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// ログ・trace に残すパス（`/w/` 以下を伏せる・engine.md §5.7.1）。
#[must_use]
pub fn redact_path(path: &str) -> String {
    match path.find("/w/") {
        Some(i) => format!("{}/w/***", &path[..i]),
        None => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_secrets_have_the_documented_shape() {
        let t = new_token();
        assert!(valid_token(&t), "{t}");
        assert_ne!(t, new_token());
        let s = new_secret();
        assert!(s.starts_with(SECRET_PREFIX) && s.len() == SECRET_PREFIX.len() + TOKEN_LEN);
        assert_ne!(s, new_secret());
        assert_eq!(token_hash(&t), token_hash(&t));
        assert_ne!(token_hash(&t), token_hash(&new_token()));
    }

    #[test]
    fn token_shape_is_strict() {
        assert!(!valid_token(""));
        assert!(!valid_token(&"a".repeat(TOKEN_LEN - 1)));
        assert!(!valid_token(&"a".repeat(TOKEN_LEN + 1)));
        assert!(!valid_token(&format!("{}=", "a".repeat(TOKEN_LEN - 1))));
        assert!(!valid_token(&format!("{}/", "a".repeat(TOKEN_LEN - 1))));
        assert!(valid_token(&format!("{}-_", "a".repeat(TOKEN_LEN - 2))));
    }

    #[test]
    fn paths_hide_the_token() {
        assert_eq!(redact_path("/w/abc"), "/w/***");
        assert_eq!(redact_path("/hooks/w/abc?x=1"), "/hooks/w/***");
        assert_eq!(redact_path("/healthz"), "/healthz");
    }

    #[test]
    fn actor_names_the_tenant_and_the_webhook() {
        let id = Uuid::nil();
        let ctx = WebhookContext {
            tenant_id: "t1".into(),
            org: "o".into(),
            workflow_id: id,
            webhook_id: id,
        };
        assert_eq!(ctx.actor_id(), format!("webhook:t1|{id}"));
    }
}
