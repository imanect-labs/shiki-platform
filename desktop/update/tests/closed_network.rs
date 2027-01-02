//! 閉域と、自動更新を切ったときは、要求を 1 つも出さない。

#![allow(clippy::unwrap_used, clippy::panic)]

mod support;

use std::io;
use std::net::TcpListener;

use semver::Version;
use shiki_desktop_managed::{
    Effective, Feature, Layer, Managed, NameMatch, Person, RawValue, ServerPolicy,
};
use shiki_desktop_update::schedule::{plan, Action, Conditions, Package, Trigger};
use shiki_desktop_update::{
    check, Body, HttpTransport, OsVersion, Platform, Record, Request, Response, Transport,
    TransportError, UpdateConfig, UpdateError, UpdatePermit,
};
use support::*;
use url::Url;

/// 触れたらテストが落ちる通信の口。
struct Untouchable;

struct NoBody;

impl Body for NoBody {
    async fn chunk(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        Ok(None)
    }
}

impl Transport for Untouchable {
    type Body = NoBody;

    async fn get(&self, _request: Request) -> Result<Response<NoBody>, TransportError> {
        panic!("通信の口に触れた")
    }
}

fn managed(name: &str, value: bool) -> Managed {
    let values = vec![(name.to_owned(), RawValue::Bool(value))];
    Managed::from_layers(&[Layer::Values(values)], NameMatch::Exact)
}

/// 通信を許さない設定の全部。
fn blocked_settings() -> Vec<Effective> {
    let person = Person::default();
    let server = ServerPolicy::default();
    let mut off = Person::default();
    off.choices.insert(Feature::AutoUpdate, false);
    let mut forbidden = ServerPolicy::default();
    forbidden.forbidden.insert(Feature::AutoUpdate);
    let unreadable = Managed::from_layers(&[Layer::Unreadable], NameMatch::Exact);
    let merge = Effective::merge;
    vec![
        merge(&managed("ClosedNetwork", true), &person, &server),
        merge(&managed("AutoUpdate", false), &person, &server),
        merge(&managed("AutoUpdate", true), &person, &forbidden),
        merge(&Managed::default(), &off, &server),
        merge(&unreadable, &person, &server),
    ]
}

/// アプリが呼ぶ順（いつかを決め、許しを取り、確かめる）を、そのままなぞる。
async fn cycle<T: Transport>(
    settings: &Effective,
    config: &UpdateConfig,
    transport: &T,
    trigger: Trigger,
) -> Option<Result<(), UpdateError>> {
    let free = Conditions {
        since_input: None,
        window_visible: false,
        syncing: false,
        writing: false,
        approval: false,
        metered: None,
        on_battery: None,
    };
    let mut record = Record::default();
    let enabled = settings.update_network().is_ok();
    let next = plan(enabled, trigger, &record, &Package::None, &free, NOW);
    if !enabled {
        assert_eq!((next.action, next.wake_at), (Action::Nothing, None));
    }
    // 判断を飛ばして呼んでも、許しが作れないので通信できない。
    let permit = UpdatePermit::new(settings).ok()?;
    let result = check(&permit, config, transport, &mut record, NOW).await;
    Some(result.map(drop))
}

fn local_config(port: u16) -> UpdateConfig {
    let base = Url::parse(&format!("https://127.0.0.1:{port}/latest.json")).unwrap();
    let key = Key::new();
    UpdateConfig::new(
        base,
        &[],
        PRODUCT,
        "stable",
        Platform::MacAarch64,
        Version::new(1, 0, 0),
        OsVersion::parse("14").unwrap(),
        keys(&[&key], &[]),
    )
    .unwrap()
}

#[tokio::test]
async fn blocked_settings_never_touch_the_transport() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let config = local_config(listener.local_addr().unwrap().port());
    let real = HttpTransport::direct().unwrap();
    for settings in &blocked_settings() {
        for trigger in [
            Trigger::Automatic,
            Trigger::Quitting,
            Trigger::CheckRequested,
            Trigger::InstallRequested,
        ] {
            assert!(cycle(settings, &config, &Untouchable, trigger)
                .await
                .is_none());
            assert!(cycle(settings, &config, &real, trigger).await.is_none());
        }
    }
    let connection = listener.accept();
    assert_eq!(
        connection.map(drop).map_err(|e| e.kind()),
        Err(io::ErrorKind::WouldBlock),
        "接続があった"
    );
}

/// 上のテストが空振りでないことの確かめ。許す設定なら、同じ口が実際につなぎに来る。
#[tokio::test]
async fn allowed_settings_do_connect_to_the_listener() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let config = local_config(address.port());
    // TLS の応答はせず、つないできたら閉じる。
    let server = std::thread::spawn(move || listener.accept().map(drop).is_ok());
    let real = HttpTransport::direct().unwrap();
    let result = cycle(&allowed_settings(), &config, &real, Trigger::Automatic).await;
    assert!(matches!(result, Some(Err(UpdateError::Download(_)))));
    assert!(server.join().unwrap());
}
