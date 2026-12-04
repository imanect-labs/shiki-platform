//! hooks リスナ（Webhook の受け口）の設定の検証（engine.md §5.7.1）。

use super::tests::valid_config;
use crate::config::{AppConfig, ConfigError};

fn invalid(c: &AppConfig) -> String {
    match c.validate().unwrap_err() {
        ConfigError::Invalid(m) => m,
        ConfigError::Load(e) => panic!("{e}"),
    }
}

fn hooks_on() -> AppConfig {
    let mut c = valid_config();
    c.gateway.hooks_port = Some(8092);
    c.gateway.hooks_base_url = Some("https://hooks.example.com".into());
    c.secrets.master_key_file = Some("/run/secrets/master.key".into());
    c.workflow.enabled = true;
    c
}

#[test]
fn hooks_are_off_by_default() {
    let c = valid_config();
    assert!(c.gateway.hooks_port.is_none());
    assert!(c.hooks_host().is_none());
    c.validate().unwrap();
}

#[test]
fn a_complete_hooks_config_passes_and_names_its_host() {
    let mut c = hooks_on();
    c.validate().unwrap();
    assert_eq!(c.hooks_host().as_deref(), Some("hooks.example.com"));
    c.gateway.hooks_base_url = Some("http://HOOKS.local:8092/".into());
    c.validate().unwrap();
    assert_eq!(c.hooks_host().as_deref(), Some("hooks.local"));
    // ポートが無ければ受け口は無い（base URL だけ書いても送信を断る対象にしない）。
    c.gateway.hooks_port = None;
    assert!(c.hooks_host().is_none());
}

#[test]
fn incomplete_hooks_configs_stop_the_start() {
    let mut c = hooks_on();
    c.gateway.hooks_base_url = None;
    assert!(invalid(&c).contains("hooks_base_url"));
    for bad in [
        "hooks.example.com",
        "ftp://hooks.example.com",
        "https://hooks.example.com/?a=1",
        "https://hooks.example.com/#x",
        // エディタに見せる URL に資格情報を載せない。
        "https://user:pass@hooks.example.com",
        "https://user@hooks.example.com",
    ] {
        c.gateway.hooks_base_url = Some(bad.into());
        assert!(invalid(&c).contains("hooks_base_url"), "{bad}");
    }
    let mut c = hooks_on();
    c.secrets.master_key_file = None;
    assert!(invalid(&c).contains("master_key_file"));
    let mut c = hooks_on();
    c.workflow.enabled = false;
    assert!(invalid(&c).contains("workflow.enabled"));
}

#[test]
fn trusted_proxies_must_be_readable() {
    let mut c = valid_config();
    c.gateway.trusted_proxies = vec!["10.0.0.0/8".into(), "192.0.2.1".into()];
    c.validate().unwrap();
    c.gateway.trusted_proxies.push("proxy.internal".into());
    assert!(invalid(&c).contains("trusted_proxies"));
}

/// compose の `${VAR:-}` が渡す空文字は未設定（受けない構成）として読み、数字の文字列のポートは読む。
#[test]
fn compose_placeholders_read_as_unset() {
    use figment::providers::{Format, Serialized, Toml};
    let read = |toml: &str| {
        figment::Figment::new()
            .merge(Serialized::defaults(super::tests::valid_config()))
            .merge(Toml::string(toml))
            .extract::<AppConfig>()
            .map_err(Box::new)
    };
    let c = read(
        "[gateway]\nhooks_port = \"\"\nhooks_base_url = \" \"\n[secrets]\nmaster_key_file = \"\"\n",
    )
    .unwrap();
    assert!(c.gateway.hooks_port.is_none());
    assert!(c.gateway.hooks_base_url.is_none());
    assert!(c.secrets.master_key_file.is_none());
    c.validate().unwrap();

    let c = read(
        "[gateway]\nhooks_port = \"8092\"\nhooks_base_url = \"http://localhost:8092\"\n\
         [secrets]\nmaster_key_file = \"/run/secrets/master.key\"\n[workflow]\nenabled = true\n",
    )
    .unwrap();
    assert_eq!(c.gateway.hooks_port, Some(8092));
    c.validate().unwrap();
    assert_eq!(c.hooks_host().as_deref(), Some("localhost"));

    assert!(read("[gateway]\nhooks_port = \"70000\"\n").is_err());
    assert!(read("[gateway]\nhooks_port = \"port\"\n").is_err());
}
