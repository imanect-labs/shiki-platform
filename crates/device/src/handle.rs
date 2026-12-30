//! 推測できない秘密と、それがどのテナントのものかを束ねた文字列（`<秘密>.<テナント>`）。
//!
//! 台帳の表はテナントで分かれているので、要求だけからテナントを決められる必要がある（セッションの Cookie と
//! 同じ考え方）。秘密は base64url で `.` を含まないので、最初の `.` で分ける。DB にはハッシュだけを置く。

use authz::TenantId;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::RngCore;
use sha2::{Digest, Sha256};

/// 受け取る文字列の長さの上限。
const MAX_LEN: usize = 512;

pub struct Handle {
    pub tenant: TenantId,
    secret: String,
}

impl Handle {
    /// 新しい秘密（32 バイトの乱数）を作る。
    pub fn generate(tenant: &TenantId) -> Self {
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        Handle {
            tenant: tenant.clone(),
            secret: URL_SAFE_NO_PAD.encode(bytes),
        }
    }

    /// 受け取った文字列を分ける。形が違えば `None`。
    pub fn parse(value: &str) -> Option<Self> {
        if value.len() > MAX_LEN {
            return None;
        }
        let (secret, tenant) = value.split_once('.')?;
        if secret.is_empty() {
            return None;
        }
        Some(Handle {
            tenant: TenantId::parse(tenant).ok()?,
            secret: secret.to_string(),
        })
    }

    /// 相手に渡す文字列。
    pub fn expose(&self) -> String {
        format!("{}.{}", self.secret, self.tenant.as_str())
    }

    /// DB に置くハッシュ。
    pub fn hash(&self) -> Vec<u8> {
        Sha256::digest(self.secret.as_bytes()).to_vec()
    }
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Handle(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_hides_the_secret() {
        let tenant = TenantId::parse("acme").unwrap();
        let made = Handle::generate(&tenant);
        let read = Handle::parse(&made.expose()).unwrap();
        assert_eq!(read.hash(), made.hash());
        assert_eq!(read.tenant.as_str(), "acme");
        assert_ne!(Handle::generate(&tenant).hash(), made.hash());
        assert_eq!(format!("{made:?}"), "Handle(<redacted>)");
    }

    #[test]
    fn rejects_malformed_values() {
        for bad in [
            "",
            "secret",
            ".acme",
            "secret.",
            "secret.a:b",
            &"x".repeat(600),
        ] {
            assert!(Handle::parse(bad).is_none(), "{bad}");
        }
    }
}
