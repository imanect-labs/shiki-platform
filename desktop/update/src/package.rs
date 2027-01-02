//! 入れる直前の確かめ。中身の版を署名した版と比べ、OS のコード署名を通す。

mod bundle;
mod pe;

use std::path::Path;

use semver::Version;

use crate::check::{Offer, UpdateConfig};
use crate::download::read_verified;
use crate::error::{PackageError, UpdateError};
use crate::manifest::Platform;
use crate::record::Record;

/// 説明と中身が合った配布物。中身はまだ取り出せない（[`approve`](Self::approve) を通す）。
pub struct VerifiedPackage {
    bytes: Vec<u8>,
    version: Version,
    platform: Platform,
    installer_signature: Option<String>,
}

/// OS のコード署名の確かめ（Windows は Authenticode、macOS は署名と公証）。アプリ本体が OS の口で作る。
pub trait CodeSignature {
    /// 配布物が自分たちの証明書で署名されていれば `true`。確かめられないときは `false`。
    fn is_ours(&self, package: &[u8], platform: Platform) -> bool;
}

/// 入れてよい配布物。
pub struct InstallablePackage(VerifiedPackage);

/// ダウンロードしたファイルを開き直して確かめる。下限の版は、この時点の記録でもう一度比べる。
pub fn open_package(
    config: &UpdateConfig,
    offer: &Offer,
    record: &Record,
    path: &Path,
) -> Result<VerifiedPackage, UpdateError> {
    if !offer
        .version
        .cmp_precedence(record.floor(&config.running))
        .is_gt()
    {
        return Err(PackageError::NotNewer.into());
    }
    let bytes = read_verified(path, offer)?.ok_or(PackageError::Changed)?;
    let inner = match config.platform {
        Platform::WindowsX86_64 | Platform::WindowsAarch64 => pe::product_version(&bytes),
        Platform::MacAarch64 | Platform::MacX86_64 => {
            let info = bundle::info(&bytes)?;
            if info.identifier != config.product {
                return Err(PackageError::IdentifierMismatch.into());
            }
            Some(info.version)
        }
    };
    let inner = inner.ok_or(PackageError::Unreadable)?;
    if Version::parse(&inner).ok().as_ref() != Some(&offer.version) {
        return Err(PackageError::VersionMismatch.into());
    }
    Ok(VerifiedPackage {
        bytes,
        version: offer.version.clone(),
        platform: config.platform,
        installer_signature: offer.installer_signature.clone(),
    })
}

impl VerifiedPackage {
    pub fn approve(self, check: &dyn CodeSignature) -> Result<InstallablePackage, UpdateError> {
        if !check.is_ours(&self.bytes, self.platform) {
            return Err(PackageError::CodeSignature.into());
        }
        Ok(InstallablePackage(self))
    }
}

impl InstallablePackage {
    /// 確かめた中身そのもの。ファイルを読み直さず、これを入れ替えの部品へ渡す。
    pub fn bytes(&self) -> &[u8] {
        &self.0.bytes
    }

    pub fn version(&self) -> &Version {
        &self.0.version
    }

    pub fn installer_signature(&self) -> Option<&str> {
        self.0.installer_signature.as_deref()
    }
}
