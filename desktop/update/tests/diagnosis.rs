//! 診断に残る文に、パス、ファイル名、資格情報の付いたアドレス、トークンが入らないこと。

#![allow(clippy::unwrap_used, clippy::panic)]

mod support;

use shiki_desktop_managed::{Layer, Managed, NameMatch, RawValue};
use shiki_desktop_update::{
    check, download, CheckResult, HttpTransport, Platform, Record, RecordFile, TransportError,
    UpdateError, UpdatePermit,
};
use support::*;

const SECRETS: [&str; 5] = [
    "s3cr3t",
    "someone",
    "private-file",
    "Shiki Desktop.pkg",
    "example",
];

fn clean(shown: &str) {
    for secret in SECRETS {
        assert!(!shown.contains(secret), "{secret} が出た: {shown}");
    }
}

fn clean_error(error: &UpdateError) {
    clean(&error.to_string());
    clean(&format!("{error:?}"));
}

#[tokio::test]
async fn errors_carry_nothing_from_outside() {
    let key = Key::new();
    let config = config_for(Platform::MacAarch64, keys(&[&key], &[]));
    let settings = allowed_settings();
    let permit = UpdatePermit::new(&settings).unwrap();
    let bad = [
        Reply::redirect("https://someone:s3cr3t@evil.example.net/private-file?token=s3cr3t"),
        Reply::redirect("http://updates.example.com/private-file"),
        Reply::redirect("::::s3cr3t"),
    ];
    for reply in bad {
        let fake = Fake::new([reply]);
        let result = check(&permit, &config, &fake, &mut Record::default(), NOW).await;
        clean_error(&result.map(drop).unwrap_err());
    }
    // 署名は合うが、読めない説明（中の文字列を誤りの文に写さない）。
    for text in [
        &br#"{"format":1,"private-file":"s3cr3t"}"#[..],
        br#"{"format":"s3cr3t"}"#,
        br#"/Users/someone/private-file"#,
    ] {
        let fake = Fake::new([Reply::ok(text), Reply::ok(key.sign(text).as_bytes())]);
        let result = check(&permit, &config, &fake, &mut Record::default(), NOW).await;
        clean_error(&result.map(drop).unwrap_err());
    }
    // 置き場所が使えない。
    let bytes = description("2.0.0", b"x", |_| {});
    let fake = Fake::new([Reply::ok(&bytes), Reply::ok(key.sign(&bytes).as_bytes())]);
    let CheckResult::Available(offer) = check(&permit, &config, &fake, &mut Record::default(), NOW)
        .await
        .unwrap()
    else {
        panic!("新しい版が無い");
    };
    let dir = tempfile::tempdir().unwrap();
    let blocked = dir.path().join("private-file");
    std::fs::write(&blocked, b"").unwrap();
    let result = download(&permit, &config, &Fake::default(), &offer, &blocked).await;
    clean_error(&result.map(drop).unwrap_err());

    let (record, how) = RecordFile::new(blocked.join("someone.json")).load();
    clean(&format!("{record:?} {how:?}"));
    let saved = RecordFile::new(blocked.join("someone.json")).save(&record);
    clean_error(&saved.unwrap_err().into());
}

#[tokio::test]
async fn the_real_transport_drops_the_url_from_its_errors() {
    use shiki_desktop_update::{Request, Transport};

    let transport = HttpTransport::direct().unwrap();
    // 使っていない自分の PC のポート。外には出ない。
    let url = "https://someone:s3cr3t@127.0.0.1:1/private-file?token=s3cr3t";
    let result = transport
        .get(Request {
            url: url.parse().unwrap(),
            range_from: None,
        })
        .await;
    let error: TransportError = result.map(drop).unwrap_err();
    clean(&format!("{error} {error:?}"));
}

#[test]
fn managed_problems_do_not_repeat_the_values() {
    let values = vec![
        (
            "ServerAddress".to_owned(),
            RawValue::Text("https://someone:s3cr3t@example.com".to_owned()),
        ),
        ("/Users/someone".to_owned(), RawValue::Bool(true)),
        (
            "AllowSync".to_owned(),
            RawValue::Text("private-file".to_owned()),
        ),
    ];
    let managed = Managed::from_layers(&[Layer::Values(values)], NameMatch::Exact);
    for problem in managed.problems() {
        clean(&problem.to_string());
    }
    clean(&format!("{managed:?}"));
}
