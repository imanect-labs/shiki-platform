//! 端末のアクセストークン（HS256 の JWT）の発行と検証。
//!
//! 発行するのも確かめるのもサーバーだけなので共通鍵を使う。有効かどうかの正は端末の台帳で、呼び出し側は
//! 要求のたびに台帳の失効と世代を [`AccessClaims`] と照合する。

use hmac::{Hmac, Mac};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::proof::KeyThumbprint;

/// Desktop 専用の audience。Connect・Ops・ミニアプリ・外部 LLM と共用しない（PIT-27）。
pub const AUDIENCE: &str = "shiki-desktop";
/// 有効な長さ（秒）。
pub const ACCESS_TOKEN_TTL_SECS: i64 = 300;

const TOKEN_TYPE: &str = "shiki-desktop-at+jwt";
/// マスターキーから署名の鍵を作るときの用途の印。
const KEY_LABEL: &[u8] = b"shiki/device/desktop-access-token/v1";

/// トークンを断った（または作れなかった）理由。トークンの中身は文に入れない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("端末のトークンが正しくありません")]
    Invalid,
    #[error("端末のトークンの期限が切れています")]
    Expired,
    #[error("端末のトークンを作れません")]
    Issue,
}

/// 検証を通ったトークンの中身。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessClaims {
    pub device_id: Uuid,
    pub user_id: String,
    pub tenant_id: String,
    /// 端末の世代。台帳の世代と違えば断る。
    pub generation: i64,
    /// この鍵の証明が付いた要求でだけ使える。
    pub thumbprint: KeyThumbprint,
}

#[derive(Serialize, Deserialize)]
struct WireClaims {
    iss: String,
    aud: String,
    sub: String,
    tenant: String,
    device: Uuid,
    #[serde(rename = "gen")]
    generation: i64,
    cnf: Confirmation,
    iat: i64,
    exp: i64,
}

/// 鍵への束縛（RFC 9449 §6.1）。
#[derive(Serialize, Deserialize)]
struct Confirmation {
    jkt: String,
}

/// トークンの署名の鍵。
#[derive(Clone)]
pub struct TokenKey(Zeroizing<[u8; 32]>);

impl TokenKey {
    /// マスターキーから Desktop のトークン専用の鍵を作る。同じマスターキーを持つ全サーバーで同じになる。
    pub fn derive_from_master(master: &[u8; 32]) -> Result<Self, TokenError> {
        let mut mac =
            <Hmac<Sha256> as Mac>::new_from_slice(master).map_err(|_| TokenError::Issue)?;
        mac.update(KEY_LABEL);
        Ok(TokenKey(Zeroizing::new(mac.finalize().into_bytes().into())))
    }

    /// `now`（UNIX 秒）から [`ACCESS_TOKEN_TTL_SECS`] だけ使えるトークンを作る。`issuer` はサーバーの公開の URL。
    pub fn issue(
        &self,
        issuer: &str,
        claims: &AccessClaims,
        now: i64,
    ) -> Result<String, TokenError> {
        let header = Header {
            typ: Some(TOKEN_TYPE.into()),
            ..Header::new(Algorithm::HS256)
        };
        let wire = WireClaims {
            iss: issuer.into(),
            aud: AUDIENCE.into(),
            sub: claims.user_id.clone(),
            tenant: claims.tenant_id.clone(),
            device: claims.device_id,
            generation: claims.generation,
            cnf: Confirmation {
                jkt: claims.thumbprint.as_str().into(),
            },
            iat: now,
            exp: now + ACCESS_TOKEN_TTL_SECS,
        };
        jsonwebtoken::encode(&header, &wire, &EncodingKey::from_secret(self.0.as_slice()))
            .map_err(|_| TokenError::Issue)
    }

    /// 署名・種類・発行元・audience・期限を確かめる。鍵の証明との照合は [`AccessClaims::thumbprint`] で行う。
    pub fn verify(&self, issuer: &str, token: &str, now: i64) -> Result<AccessClaims, TokenError> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_issuer(&[issuer]);
        validation.set_audience(&[AUDIENCE]);
        validation.set_required_spec_claims(&["exp", "aud", "iss", "sub"]);
        // 期限は、発行と同じ時計（引数）で下で見る。
        validation.validate_exp = false;
        let data = jsonwebtoken::decode::<WireClaims>(
            token,
            &DecodingKey::from_secret(self.0.as_slice()),
            &validation,
        )
        .map_err(|_| TokenError::Invalid)?;
        if data.header.typ.as_deref() != Some(TOKEN_TYPE) {
            return Err(TokenError::Invalid);
        }
        let wire = data.claims;
        let thumbprint = KeyThumbprint::parse(&wire.cnf.jkt).ok_or(TokenError::Invalid)?;
        if now >= wire.exp {
            return Err(TokenError::Expired);
        }
        Ok(AccessClaims {
            device_id: wire.device,
            user_id: wire.sub,
            tenant_id: wire.tenant,
            generation: wire.generation,
            thumbprint,
        })
    }
}

impl std::fmt::Debug for TokenKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenKey(<redacted>)")
    }
}

#[cfg(test)]
#[path = "token_tests.rs"]
mod tests;
