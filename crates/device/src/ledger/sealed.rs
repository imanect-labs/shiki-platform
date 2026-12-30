//! Keycloak の offline のトークンの封（行ごとの DEK をマスターキーで包む）。

use secrets::row_seal::{self, RowSeal, ROW_SEAL_ENC_VERSION};
use secrets::{CryptoError, KeyProvider, WrappedKey};
use uuid::Uuid;
use zeroize::Zeroizing;

const PURPOSE: &str = "keycloak_offline_token";
pub(super) const DEVICE: &str = "desktop_device";
pub(super) const GRANT: &str = "desktop_device_grant";

/// 封をした列（6 列をそろえて読み書きする）。項目の名前は列の名前に合わせる。
#[allow(clippy::struct_field_names)]
#[derive(sqlx::FromRow)]
pub(super) struct Sealed {
    pub upstream_sealed: Vec<u8>,
    pub upstream_nonce: Vec<u8>,
    pub encrypted_dek: Vec<u8>,
    pub dek_nonce: Vec<u8>,
    pub key_provider: String,
    pub enc_version: i16,
}

/// 封が属する行。
#[derive(Clone, Copy)]
pub(super) struct Place<'a> {
    pub table: &'static str,
    pub tenant_id: &'a str,
    pub org: &'a str,
    pub id: Uuid,
}

impl<'a> Place<'a> {
    fn seal(self) -> RowSeal<'a> {
        RowSeal {
            domain: self.table,
            tenant_id: self.tenant_id,
            org: self.org,
            id: self.id,
        }
    }
}

pub(super) async fn seal(
    keys: &dyn KeyProvider,
    place: Place<'_>,
    token: &str,
) -> Result<Sealed, CryptoError> {
    let dek = row_seal::new_dek();
    let wrapped = keys.wrap(&dek.0).await?;
    let value = place.seal().seal(&dek, PURPOSE, token.as_bytes())?;
    Ok(Sealed {
        upstream_sealed: value.ciphertext,
        upstream_nonce: value.nonce,
        encrypted_dek: wrapped.encrypted_dek,
        dek_nonce: wrapped.nonce,
        key_provider: wrapped.provider_id,
        enc_version: ROW_SEAL_ENC_VERSION,
    })
}

pub(super) async fn open(
    keys: &dyn KeyProvider,
    place: Place<'_>,
    sealed: Sealed,
) -> Result<Zeroizing<String>, CryptoError> {
    if sealed.key_provider != keys.id() {
        return Err(CryptoError::Decrypt);
    }
    let dek = keys
        .unwrap(&WrappedKey {
            encrypted_dek: sealed.encrypted_dek,
            nonce: sealed.dek_nonce,
            provider_id: sealed.key_provider,
        })
        .await?;
    let plain = place.seal().open(
        &dek,
        sealed.enc_version,
        PURPOSE,
        &sealed.upstream_nonce,
        &sealed.upstream_sealed,
    )?;
    String::from_utf8(plain)
        .map(Zeroizing::new)
        .map_err(|_| CryptoError::Decrypt)
}
