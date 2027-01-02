//! 更新の説明（署名する JSON）。版もファイルの SHA-256 も、署名の内側にある。

use std::collections::BTreeMap;

use semver::Version;
use serde::Deserialize;

use crate::error::DescriptionError;

const FORMAT: u32 = 1;
/// 配布物の大きさの上限。説明に書かれていても、これを超えるものは取らない。
pub(crate) const MAX_PACKAGE: u64 = 1024 * 1024 * 1024;

/// 配る OS と CPU。名前は Tauri の更新の仕組みと揃える。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    WindowsX86_64,
    WindowsAarch64,
    MacAarch64,
    MacX86_64,
}

impl Platform {
    pub fn name(self) -> &'static str {
        match self {
            Self::WindowsX86_64 => "windows-x86_64",
            Self::WindowsAarch64 => "windows-aarch64",
            Self::MacAarch64 => "darwin-aarch64",
            Self::MacX86_64 => "darwin-x86_64",
        }
    }
}

/// OS の版（`10.0.19045`、`14.4` など）。書かれていない桁は 0。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct OsVersion([u32; 4]);

impl OsVersion {
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = [0_u32; 4];
        for (index, piece) in text.split('.').enumerate() {
            let digits = !piece.is_empty() && piece.bytes().all(|b| b.is_ascii_digit());
            *parts.get_mut(index)? = piece.parse().ok().filter(|_| digits)?;
        }
        Some(Self(parts))
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wire {
    format: u32,
    product: String,
    channel: String,
    version: Version,
    issued: u64,
    expires: u64,
    platforms: BTreeMap<String, Artifact>,
}

/// 1 つの OS と CPU 向けの配布物。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Artifact {
    /// 説明と同じ場所に置くファイルの名前。
    pub file: String,
    pub size: u64,
    /// 16 進 64 文字。
    pub sha256: String,
    pub minimum_os: String,
    /// OS ごとの入れ替えに使う部品へ渡す署名（`tauri signer` の出力）。この crate は読まない。
    #[serde(default)]
    pub installer_signature: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Manifest {
    pub product: String,
    pub channel: String,
    pub version: Version,
    pub issued: u64,
    pub expires: u64,
    platforms: BTreeMap<String, Artifact>,
}

impl Manifest {
    /// 署名を確かめた後の中身だけを渡す。
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, DescriptionError> {
        // 形式の番号を先に読む。新しい形式は、項目の形が違っても「読めない形式」と分かる。
        #[derive(Deserialize)]
        struct Header {
            format: u32,
        }
        let header: Header =
            serde_json::from_slice(bytes).map_err(|_| DescriptionError::Unreadable)?;
        if header.format != FORMAT {
            return Err(DescriptionError::Format);
        }
        let wire: Wire = serde_json::from_slice(bytes).map_err(|_| DescriptionError::Unreadable)?;
        let sound = wire.format == FORMAT
            && wire.issued < wire.expires
            && wire.platforms.values().all(Artifact::is_sound);
        if !sound {
            return Err(DescriptionError::Unreadable);
        }
        Ok(Self {
            product: wire.product,
            channel: wire.channel,
            version: wire.version,
            issued: wire.issued,
            expires: wire.expires,
            platforms: wire.platforms,
        })
    }

    pub(crate) fn artifact(&self, platform: Platform) -> Option<&Artifact> {
        self.platforms.get(platform.name())
    }
}

impl Artifact {
    fn is_sound(&self) -> bool {
        let name = !self.file.is_empty()
            && self.file.len() <= 128
            && !self.file.starts_with('.')
            && self
                .file
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || " ._-+".contains(c));
        let digest = self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        name && digest
            && (1..=MAX_PACKAGE).contains(&self.size)
            && OsVersion::parse(&self.minimum_os).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_versions_compare_by_number() {
        let parse = |text| OsVersion::parse(text).unwrap();
        assert!(parse("10.0.9") < parse("10.0.10"));
        assert_eq!(parse("12"), parse("12.0.0"));
        for bad in ["", "1..2", "1.2.3.4.5", "14.4 beta", "+1"] {
            assert_eq!(OsVersion::parse(bad), None, "{bad}");
        }
    }
}
