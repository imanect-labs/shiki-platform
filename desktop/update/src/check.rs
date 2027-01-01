//! 署名した説明を取り、使ってよい版かを決める。

use semver::Version;
use shiki_desktop_managed::{Effective, UpdateBlock};
use url::Url;

use crate::download::{fetch_small, Allowed};
use crate::error::{DescriptionError, DownloadError, UpdateError};
use crate::keys::TrustedKeys;
use crate::manifest::{Manifest, OsVersion, Platform};
use crate::record::Record;
use crate::transport::Transport;

/// この PC の時計のずれとして許す幅。
const CLOCK_TOLERANCE: u64 = 48 * 60 * 60;
const MAX_DESCRIPTION: u64 = 256 * 1024;
const MAX_SIGNATURE: u64 = 16 * 1024;

/// 通信してよいという許し。[`check`] と [`download`](crate::download) は、これが無いと呼べない。
///
/// 作ったときの設定を見ているだけなので、覚えておかず、操作のたびに設定を読み直して作る。
pub struct UpdatePermit<'a>(#[allow(dead_code)] &'a Effective);

impl<'a> UpdatePermit<'a> {
    pub fn new(settings: &'a Effective) -> Result<Self, UpdateBlock> {
        settings.update_network()?;
        Ok(Self(settings))
    }
}

/// このアプリが受け付ける更新の条件。
pub struct UpdateConfig {
    pub(crate) description: Url,
    pub(crate) signature: Url,
    pub(crate) allowed: Allowed,
    /// 説明の `product` と一致させる。macOS では中身の `CFBundleIdentifier` とも一致させる。
    pub(crate) product: String,
    pub(crate) channel: String,
    pub(crate) platform: Platform,
    pub(crate) running: Version,
    pub(crate) os: OsVersion,
    pub(crate) keys: TrustedKeys,
}

impl UpdateConfig {
    /// `description` は説明の URL。署名は同じ名前に `.minisig` を足した場所に置き、配布物は同じ階層に置く。
    /// `extra_hosts` は、説明の行き先のほかに転送を許す先（origin だけを見る）。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        description: Url,
        extra_hosts: &[Url],
        product: &str,
        channel: &str,
        platform: Platform,
        running: Version,
        os: OsVersion,
        keys: TrustedKeys,
    ) -> Result<Self, DownloadError> {
        if description.query().is_some() || description.fragment().is_some() {
            return Err(DownloadError::BadUrl);
        }
        let mut origins = vec![&description];
        origins.extend(extra_hosts);
        let allowed = Allowed::new(&origins)?;
        allowed.check(&description)?;
        let mut signature = description.clone();
        signature.set_path(&format!("{}.minisig", description.path()));
        Ok(Self {
            description,
            signature,
            allowed,
            product: product.to_owned(),
            channel: channel.to_owned(),
            platform,
            running,
            os,
            keys,
        })
    }
}

/// 受け付けた更新。署名を確かめた説明からしか作れない。
#[derive(Clone)]
pub struct Offer {
    pub(crate) version: Version,
    pub(crate) url: Url,
    pub(crate) size: u64,
    pub(crate) sha256: String,
    pub(crate) installer_signature: Option<String>,
}

impl Offer {
    pub fn version(&self) -> &Version {
        &self.version
    }

    pub fn size(&self) -> u64 {
        self.size
    }
}

pub enum CheckResult {
    /// 今の版か、入れたことのある版より新しいものは無い。
    NotNewer,
    Available(Offer),
}

/// 説明を取って確かめる。`now` は UNIX 秒。
///
/// 受け付けた説明の発行時刻は `record` に書くので、呼んだ後に保存する。
pub async fn check<T: Transport>(
    _permit: &UpdatePermit<'_>,
    config: &UpdateConfig,
    transport: &T,
    record: &mut Record,
    now: u64,
) -> Result<CheckResult, UpdateError> {
    let description = fetch_small(
        transport,
        &config.allowed,
        config.description.clone(),
        MAX_DESCRIPTION,
    )
    .await?;
    let signature = fetch_small(
        transport,
        &config.allowed,
        config.signature.clone(),
        MAX_SIGNATURE,
    )
    .await?;
    accept(config, &description, &signature, record, now)
}

fn accept(
    config: &UpdateConfig,
    description: &[u8],
    signature: &[u8],
    record: &mut Record,
    now: u64,
) -> Result<CheckResult, UpdateError> {
    let signature =
        std::str::from_utf8(signature).map_err(|_| crate::keys::SignatureError::Unreadable)?;
    config.keys.verify(description, signature)?;
    let manifest = Manifest::parse(description)?;
    if manifest.product != config.product {
        return Err(DescriptionError::Product.into());
    }
    if manifest.channel != config.channel {
        return Err(DescriptionError::Channel.into());
    }
    if manifest.issued > now.saturating_add(CLOCK_TOLERANCE) {
        return Err(DescriptionError::ClockBehind.into());
    }
    if manifest.issued < record.latest_issued {
        return Err(DescriptionError::Stale.into());
    }
    if now > manifest.expires.saturating_add(CLOCK_TOLERANCE) {
        return Err(DescriptionError::Expired.into());
    }
    record.latest_issued = manifest.issued;

    let floor = record.floor(&config.running);
    if !manifest.version.cmp_precedence(floor).is_gt() {
        return Ok(CheckResult::NotNewer);
    }
    let artifact = manifest
        .artifact(config.platform)
        .ok_or(DescriptionError::NoPlatform)?;
    if OsVersion::parse(&artifact.minimum_os).is_none_or(|minimum| config.os < minimum) {
        return Err(DescriptionError::OsTooOld.into());
    }
    let mut url = config.description.clone();
    url.path_segments_mut()
        .map_err(|()| DownloadError::BadUrl)?
        .pop()
        .push(&artifact.file);
    Ok(CheckResult::Available(Offer {
        version: manifest.version.clone(),
        url,
        size: artifact.size,
        sha256: artifact.sha256.clone(),
        installer_signature: artifact.installer_signature.clone(),
    }))
}
