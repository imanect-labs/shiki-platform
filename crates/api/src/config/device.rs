//! Shiki Desktop の PC の登録と端末専用の入口の設定（`SHIKI__DEVICE__*`・docs/auth/desktop-device-protocol.md）。

use serde::{Deserialize, Serialize};

use super::{ConfigError, SecretsConfig};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceConfig {
    /// PC の登録と端末専用の入口を開けるか（既定 false。閉じている間、端末の API は 404）。
    pub enabled: bool,
    /// ブラウザとアプリから見た Shiki の origin（例 `https://shiki.example.com`）。鍵の証明の URL と比べる。
    /// 有効にするときは必須。
    pub public_origin: Option<String>,
    /// 1 人が登録できる台数。
    pub max_per_user: u32,
    /// 使わないと再ログインが要る日数。
    pub idle_days: u32,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        DeviceConfig {
            enabled: false,
            public_origin: None,
            max_per_user: 10,
            idle_days: 90,
        }
    }
}

impl DeviceConfig {
    /// 正規の形（末尾の `/` なし）の origin。URL として不正なら `None`。
    pub fn origin(&self) -> Option<String> {
        let url = reqwest::Url::parse(self.public_origin.as_deref()?).ok()?;
        let bare = matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none();
        bare.then(|| url.origin().ascii_serialization())
    }

    /// 有効にしたのに動かない構成は、起動を止める。
    pub(super) fn validate(&self, secrets: &SecretsConfig) -> Result<(), ConfigError> {
        let d = self;
        if !d.enabled {
            return Ok(());
        }
        let invalid = |m: &str| Err(ConfigError::Invalid(m.into()));
        if d.origin().is_none() {
            return invalid(
                "device.enabled には device.public_origin（例 https://shiki.example.com）が必要です",
            );
        }
        if secrets.master_key_file.is_none() {
            return invalid(
                "device.enabled には secrets.master_key_file が必要です（トークンの署名と暗号化に使う）",
            );
        }
        if d.max_per_user == 0 || d.idle_days == 0 {
            return invalid("device.max_per_user と device.idle_days は 1 以上が必要です");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_accepts_only_a_bare_origin() {
        let origin = |v: &str| {
            DeviceConfig {
                public_origin: Some(v.into()),
                ..DeviceConfig::default()
            }
            .origin()
        };
        assert_eq!(
            origin("https://Shiki.example.com/").as_deref(),
            Some("https://shiki.example.com")
        );
        assert_eq!(
            origin("http://localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        for bad in [
            "",
            "shiki.example.com",
            "ftp://shiki.example.com",
            "https://shiki.example.com/api",
            "https://u:p@shiki.example.com",
            "https://shiki.example.com/?x=1",
        ] {
            assert_eq!(origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn enabling_requires_the_origin_and_the_master_key() {
        let (mut device, mut secrets) = (DeviceConfig::default(), SecretsConfig::default());
        assert!(
            device.validate(&secrets).is_ok(),
            "既定は無効で、何も要らない"
        );
        device.enabled = true;
        assert!(device.validate(&secrets).is_err());
        device.public_origin = Some("https://shiki.example.com".into());
        assert!(device.validate(&secrets).is_err());
        secrets.master_key_file = Some("/run/secrets/master".into());
        assert!(device.validate(&secrets).is_ok());
        device.max_per_user = 0;
        assert!(device.validate(&secrets).is_err());
    }
}
