//! 更新の説明に署名してよい鍵（minisign の Ed25519）。
//!
//! 鍵は複数持てる。入れ替えるときは、新しい鍵を足した版を配り、しばらく両方で署名してから古い鍵を外すか失効にする。
//! 失効の一覧はアプリに入れて配り、外から受け取らない（奪われた鍵で、正しい鍵を失効させられないように）。

use std::fmt;

use minisign_verify::{PublicKey, Signature};

/// 署名のファイルに並べられる署名の数。鍵を入れ替える間は 2 つ付ける。
const MAX_SIGNATURES: usize = 4;
const BLOCK_START: &str = "untrusted comment:";

#[derive(Debug, Clone)]
pub struct TrustedKeys {
    trusted: Vec<PublicKey>,
    revoked: Vec<PublicKey>,
}

/// 鍵の一覧の書き間違い。アプリを作るときの誤り。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    Unreadable,
    /// 信じる鍵が 1 つも残らない。
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureError {
    Unreadable,
    /// 信じる鍵のどれでもない。
    Untrusted,
    /// 失効させた鍵の署名しか無い。
    Revoked,
}

impl fmt::Display for SignatureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unreadable => "更新の署名を読めません。",
            Self::Untrusted => "更新の署名を確かめられません。",
            Self::Revoked => "失効した鍵で署名されています。",
        })
    }
}

impl TrustedKeys {
    /// `trusted` と `revoked` は、minisign の公開鍵の base64（`.pub` の 2 行目）。両方にある鍵は失効とする。
    pub fn new(trusted: &[&str], revoked: &[&str]) -> Result<Self, KeyError> {
        let parse = |list: &[&str]| {
            list.iter()
                .map(|key| PublicKey::from_base64(key).map_err(|_| KeyError::Unreadable))
                .collect::<Result<Vec<_>, _>>()
        };
        let revoked = parse(revoked)?;
        let mut trusted = parse(trusted)?;
        trusted.retain(|key| !revoked.contains(key));
        if trusted.is_empty() {
            return Err(KeyError::Empty);
        }
        Ok(Self { trusted, revoked })
    }

    /// `signature` は `.minisig` の中身。複数並べてあれば、信じる鍵の正しい署名が 1 つあればよい。
    pub(crate) fn verify(&self, data: &[u8], signature: &str) -> Result<(), SignatureError> {
        let signatures = parse(signature)?;
        let signed_by = |keys: &[PublicKey]| {
            signatures.iter().any(|signature| {
                // 古い形式（ハッシュを取らない署名）は受け付けない。
                keys.iter()
                    .any(|key| key.verify(data, signature, false).is_ok())
            })
        };
        if signed_by(&self.trusted) {
            Ok(())
        } else if signed_by(&self.revoked) {
            Err(SignatureError::Revoked)
        } else {
            Err(SignatureError::Untrusted)
        }
    }
}

fn parse(text: &str) -> Result<Vec<Signature>, SignatureError> {
    let mut blocks: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.starts_with(BLOCK_START) {
            if blocks.len() == MAX_SIGNATURES {
                return Err(SignatureError::Unreadable);
            }
            blocks.push(String::new());
        }
        let block = blocks.last_mut().ok_or(SignatureError::Unreadable)?;
        block.push_str(line);
        block.push('\n');
    }
    if blocks.is_empty() {
        return Err(SignatureError::Unreadable);
    }
    blocks
        .iter()
        .map(|block| Signature::decode(block).map_err(|_| SignatureError::Unreadable))
        .collect()
}
