//! ほかのクレートの表が持つ暗号文の、**行と列の用途に束縛した封**（Webhook の受け口など・engine.md §5.7.2）。
//!
//! シークレットの行（[`crate::row_aad`]）と同じ envelope（AES-256-GCM・DEK を [`KeyProvider`](crate::KeyProvider) で
//! 包む）を、暗号を二重に実装せずにほかの表から使うための小さな公開の API。トレイトは足さない。
//!
//! - 行ごとに DEK を 1 つ持ち（[`new_dek`] で作って包む）、暗号文ごとに nonce を分ける（[`RowSeal::seal`] が毎回作る）。
//! - AAD は「どの表の（`domain`）・どの行の（`tenant_id`・`org`・`id`）・どの列の（`purpose`）暗号文か」に束縛する。
//!   DB へ書ける攻撃者が、暗号文を別の行・別の列（たとえば署名の鍵の暗号文を URL のトークンの列）へ移しても、
//!   認証タグが合わずに開けない。
//! - ラベルはシークレットの行の AAD（`shiki.secret.row.v1`）と別にする（シークレットの暗号文をこちらの列へ移しても
//!   開けない）。
//!
//! 版は [`ROW_SEAL_ENC_VERSION`] だけ（表の `enc_version` 列に書く）。未知の版は開かない（fail-closed）。

use uuid::Uuid;

use crate::crypto::{self, CryptoError, KeyGuard};

/// 封の版（表の `enc_version` 列に書く値）。
pub const ROW_SEAL_ENC_VERSION: i16 = 1;

/// v1 の AAD のドメイン分離ラベル（シークレットの行の AAD と分ける）。
const AAD_LABEL_V1: &[u8] = b"shiki.row_seal.v1\0";

/// 封じた値（暗号文と nonce）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedValue {
    pub ciphertext: Vec<u8>,
    pub nonce: Vec<u8>,
}

/// 新しい DEK（32 バイトの乱数）。Drop でゼロ化する。行を作るときに 1 回作り、`KeyProvider::wrap` で包んで保存する。
#[must_use]
pub fn new_dek() -> KeyGuard {
    KeyGuard(crypto::generate_key())
}

/// 暗号文が属する表・行（AAD の素材）。
#[derive(Debug, Clone, Copy)]
pub struct RowSeal<'a> {
    /// 表の印（`"workflow_webhook"` など）。ほかの表の暗号文と混ざらないようにする。
    pub domain: &'static str,
    pub tenant_id: &'a str,
    pub org: &'a str,
    /// 行の id（行の中で変わらないもの）。
    pub id: Uuid,
}

impl RowSeal<'_> {
    /// AAD を組む。可変長のフィールドは長さを前に置いて連結する（区切りの曖昧さを作らない）。
    fn aad(&self, purpose: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            AAD_LABEL_V1.len()
                + 16
                + self.domain.len()
                + self.tenant_id.len()
                + self.org.len()
                + 16
                + purpose.len(),
        );
        out.extend_from_slice(AAD_LABEL_V1);
        push_len_prefixed(&mut out, self.domain.as_bytes());
        push_len_prefixed(&mut out, self.tenant_id.as_bytes());
        push_len_prefixed(&mut out, self.org.as_bytes());
        out.extend_from_slice(self.id.as_bytes());
        push_len_prefixed(&mut out, purpose.as_bytes());
        out
    }

    /// 行の DEK で、列の用途（`purpose`）に束縛して封じる（nonce は毎回作る）。
    ///
    /// # Errors
    /// DEK の長さが違う・暗号化に失敗したとき。
    pub fn seal(
        &self,
        dek: &KeyGuard,
        purpose: &str,
        plaintext: &[u8],
    ) -> Result<SealedValue, CryptoError> {
        let s = crypto::seal(&dek.0, plaintext, &self.aad(purpose))?;
        Ok(SealedValue {
            ciphertext: s.ciphertext,
            nonce: s.nonce,
        })
    }

    /// 封じたときと同じ表・行・列の用途・版でだけ開く。
    ///
    /// # Errors
    /// 版が [`ROW_SEAL_ENC_VERSION`] でない・行や用途が違う・改ざんされたときは [`CryptoError::Decrypt`]。
    pub fn open(
        &self,
        dek: &KeyGuard,
        enc_version: i16,
        purpose: &str,
        nonce: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        if enc_version != ROW_SEAL_ENC_VERSION {
            return Err(CryptoError::Decrypt);
        }
        crypto::open(&dek.0, nonce, ciphertext, &self.aad(purpose))
    }
}

fn push_len_prefixed(out: &mut Vec<u8>, field: &[u8]) {
    // 識別子と用途は短い。u32::MAX を超える長さは Postgres の text の上限（1GB）を超えるので来ない。
    let len = u32::try_from(field.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(field);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::row_aad::RowBinding;

    fn row<'a>(tenant_id: &'a str, org: &'a str, id: Uuid) -> RowSeal<'a> {
        RowSeal {
            domain: "workflow_webhook",
            tenant_id,
            org,
            id,
        }
    }

    #[test]
    fn roundtrip_and_fresh_nonce() {
        let dek = new_dek();
        let r = row("t1", "o1", Uuid::new_v4());
        let a = r.seal(&dek, "secret", b"whsec_x").unwrap();
        let b = r.seal(&dek, "secret", b"whsec_x").unwrap();
        assert_ne!(a.nonce, b.nonce, "暗号文ごとに nonce を分ける");
        let opened = r
            .open(
                &dek,
                ROW_SEAL_ENC_VERSION,
                "secret",
                &a.nonce,
                &a.ciphertext,
            )
            .unwrap();
        assert_eq!(opened, b"whsec_x");
    }

    /// 別の行・別の列・別の表・別の版・別の DEK では開けない。
    #[test]
    fn binding_is_enforced() {
        let dek = new_dek();
        let id = Uuid::new_v4();
        let r = row("t1", "o1", id);
        let s = r.seal(&dek, "secret", b"k").unwrap();
        let fails = |r: RowSeal<'_>, dek: &KeyGuard, v: i16, purpose: &str| {
            assert_eq!(
                r.open(dek, v, purpose, &s.nonce, &s.ciphertext),
                Err(CryptoError::Decrypt),
                "{purpose}"
            );
        };
        fails(r, &dek, ROW_SEAL_ENC_VERSION, "token");
        fails(r, &dek, ROW_SEAL_ENC_VERSION, "prev_secret");
        fails(row("t2", "o1", id), &dek, ROW_SEAL_ENC_VERSION, "secret");
        fails(row("t1", "o2", id), &dek, ROW_SEAL_ENC_VERSION, "secret");
        fails(
            row("t1", "o1", Uuid::new_v4()),
            &dek,
            ROW_SEAL_ENC_VERSION,
            "secret",
        );
        let other_table = RowSeal {
            domain: "other",
            ..r
        };
        fails(other_table, &dek, ROW_SEAL_ENC_VERSION, "secret");
        fails(r, &dek, 0, "secret");
        fails(r, &dek, 2, "secret");
        fails(r, &new_dek(), ROW_SEAL_ENC_VERSION, "secret");
    }

    /// 長さを前に置くので、フィールドの境目をずらしても同じ AAD にならない。
    #[test]
    fn field_boundaries_are_unambiguous() {
        let id = Uuid::nil();
        assert_ne!(row("ab", "c", id).aad("p"), row("a", "bc", id).aad("p"));
        assert_ne!(row("a", "b", id).aad("cp"), row("a", "bc", id).aad("p"));
    }

    /// シークレットの行の暗号文は、同じ行の識別子でもこちらでは開けない（ラベルを分けている）。
    #[test]
    fn secret_row_ciphertext_does_not_open_here() {
        let dek = new_dek();
        let id = Uuid::new_v4();
        let secret_row = RowBinding {
            tenant_id: "t1",
            org: "o1",
            id,
        };
        let s = secret_row.seal(&dek.0, b"v").unwrap();
        let r = row("t1", "o1", id);
        for purpose in ["", "secret"] {
            assert_eq!(
                r.open(&dek, ROW_SEAL_ENC_VERSION, purpose, &s.nonce, &s.ciphertext),
                Err(CryptoError::Decrypt)
            );
        }
    }
}
