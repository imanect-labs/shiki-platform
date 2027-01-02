//! 端末の鍵の証明（DPoP・RFC 9449）の検証。ES256 だけを受け付ける。

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::{Algorithm, DecodingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;

/// 証明の長さの上限（バイト）。署名を確かめる前に断る。
pub const MAX_PROOF_LEN: usize = 4096;
/// `iat` とサーバーの時計の差の上限（秒）。
pub const MAX_CLOCK_SKEW_SECS: i64 = 60;
/// 使い回しの検知で `jti` を覚えておく長さ（秒）。証明が通りうる時間（前後の差の合計）より長くする。
pub const REPLAY_WINDOW_SECS: u64 = 2 * MAX_CLOCK_SKEW_SECS.unsigned_abs() + 30;

const PROOF_TYPE: &str = "dpop+jwt";
/// 128 bit を base64url にした長さ（22 文字）から。
const JTI_LEN: std::ops::RangeInclusive<usize> = 22..=128;
/// P-256 の座標 1 つの長さ（バイト）。
const COORDINATE_LEN: usize = 32;

/// 証明を断った理由。証明の中身は文に入れない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProofError {
    #[error("証明の形が正しくありません")]
    Malformed,
    #[error("証明の種類か署名の方式が違います")]
    UnsupportedType,
    #[error("証明の公開鍵が使えません")]
    InvalidKey,
    #[error("証明の署名が合いません")]
    BadSignature,
    #[error("証明のメソッドか URL が要求と違います")]
    WrongTarget,
    #[error("証明がこのトークンのものではありません")]
    WrongToken,
    #[error("証明の時刻がサーバーの時計と離れています")]
    ClockSkew,
}

/// 公開鍵の指紋（RFC 7638・SHA-256・base64url）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyThumbprint(String);

impl KeyThumbprint {
    /// 保存した値や要求の引数から作る。32 バイトの base64url でなければ `None`。
    pub fn parse(value: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(value).ok()?;
        (bytes.len() == 32).then(|| KeyThumbprint(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 正規の形（32 バイトの base64url）と確かめた座標から作る。項目は辞書順・空白なし（RFC 7638 §3）。
    fn of_p256(x: &str, y: &str) -> Self {
        let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
        KeyThumbprint(URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes())))
    }
}

/// 証明が満たすべき要求の側の値。
#[derive(Debug, Clone, Copy)]
pub struct ProofExpectation<'a> {
    pub method: &'a str,
    /// 設定した公開の URL から組んだ、呼ばれた API の URL（サーバーが見た Host やパスを使わない）。
    pub url: &'a Url,
    /// 一緒に届いたアクセストークン。`Some` なら `ath` が必須で、`None` なら `ath` があれば断る。
    pub access_token: Option<&'a str>,
    /// 今の時刻（UNIX 秒）。
    pub now: i64,
}

/// 検証を通った証明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedProof {
    pub thumbprint: KeyThumbprint,
    /// 呼び出し側が、鍵の指紋と組にして [`REPLAY_WINDOW_SECS`] の間覚え、2 回目を断る。
    pub jti: String,
}

#[derive(Deserialize)]
struct Header {
    typ: String,
    alg: String,
    jwk: Jwk,
    /// 解釈しない拡張を必須とする指定。付いていれば断る（RFC 7515 §4.1.11）。
    crit: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Jwk {
    kty: String,
    crv: String,
    x: String,
    y: String,
    /// 秘密の鍵。値は読まず、有るかだけを見る。
    d: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Payload {
    htm: String,
    htu: String,
    iat: i64,
    jti: String,
    ath: Option<String>,
}

/// 証明を検証する。使い回しは見ない（[`VerifiedProof::jti`]）。
///
/// 時刻は署名の後に見る。[`ProofError::ClockSkew`] は、鍵を持つ相手にだけ返る。
pub fn verify_proof(
    proof: &str,
    expected: &ProofExpectation<'_>,
) -> Result<VerifiedProof, ProofError> {
    if proof.len() > MAX_PROOF_LEN {
        return Err(ProofError::Malformed);
    }
    let (message, signature) = proof.rsplit_once('.').ok_or(ProofError::Malformed)?;
    let (header, payload) = message.split_once('.').ok_or(ProofError::Malformed)?;

    let header: Header = decode_part(header)?;
    if header.typ != PROOF_TYPE || header.alg != "ES256" || header.crit.is_some() {
        return Err(ProofError::UnsupportedType);
    }
    let (key, thumbprint) = public_key(&header.jwk)?;
    let signed =
        jsonwebtoken::crypto::verify(signature, message.as_bytes(), &key, Algorithm::ES256)
            .map_err(|_| ProofError::BadSignature)?;
    if !signed {
        return Err(ProofError::BadSignature);
    }

    let payload: Payload = decode_part(payload)?;
    if !JTI_LEN.contains(&payload.jti.len()) || !payload.jti.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ProofError::Malformed);
    }
    if payload.htm != expected.method || !same_target(&payload.htu, expected.url) {
        return Err(ProofError::WrongTarget);
    }
    if payload.ath != expected.access_token.map(token_hash) {
        return Err(ProofError::WrongToken);
    }
    if expected.now.abs_diff(payload.iat) > MAX_CLOCK_SKEW_SECS.unsigned_abs() {
        return Err(ProofError::ClockSkew);
    }
    Ok(VerifiedProof {
        thumbprint,
        jti: payload.jti,
    })
}

/// `ath` の値（トークンの SHA-256・base64url）。
fn token_hash(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

fn decode_part<T: serde::de::DeserializeOwned>(part: &str) -> Result<T, ProofError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(part)
        .map_err(|_| ProofError::Malformed)?;
    serde_json::from_slice(&bytes).map_err(|_| ProofError::Malformed)
}

fn public_key(jwk: &Jwk) -> Result<(DecodingKey, KeyThumbprint), ProofError> {
    let coordinate_ok = |value: &str| {
        URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == COORDINATE_LEN)
    };
    if jwk.kty != "EC"
        || jwk.crv != "P-256"
        || jwk.d.is_some()
        || !coordinate_ok(&jwk.x)
        || !coordinate_ok(&jwk.y)
    {
        return Err(ProofError::InvalidKey);
    }
    let key =
        DecodingKey::from_ec_components(&jwk.x, &jwk.y).map_err(|_| ProofError::InvalidKey)?;
    Ok((key, KeyThumbprint::of_p256(&jwk.x, &jwk.y)))
}

/// `htu` が呼ばれた API と同じか。ホストの大文字と既定のポートの書き方の違いは `Url` がそろえる。
fn same_target(htu: &str, expected: &Url) -> bool {
    Url::parse(htu).is_ok_and(|url| {
        url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.origin() == expected.origin()
            && url.path() == expected.path()
    })
}

#[cfg(test)]
#[path = "proof_tests.rs"]
mod tests;
