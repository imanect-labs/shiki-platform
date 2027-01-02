//! どの説明を受け付けるか。

#![allow(clippy::unwrap_used, clippy::panic)]

mod support;

use semver::Version;
use shiki_desktop_update::{
    check, CheckResult, DescriptionError as D, Platform, Record, SignatureError as S, TrustedKeys,
    UpdateConfig, UpdateError, UpdatePermit,
};
use support::*;

const PACKAGE: &[u8] = b"package";

async fn accept(
    config: &UpdateConfig,
    description: &[u8],
    signature: &str,
    record: &mut Record,
    now: u64,
) -> Result<Option<Version>, UpdateError> {
    let settings = allowed_settings();
    let permit = UpdatePermit::new(&settings).unwrap();
    let fake = Fake::new([Reply::ok(description), Reply::ok(signature.as_bytes())]);
    let result = check(&permit, config, &fake, record, now).await?;
    let asked: Vec<String> = fake.asked().into_iter().map(|(url, _)| url).collect();
    assert_eq!(
        asked,
        [DESCRIPTION.to_owned(), format!("{DESCRIPTION}.minisig")]
    );
    Ok(match result {
        CheckResult::Available(offer) => Some(offer.version().clone()),
        CheckResult::NotNewer => None,
    })
}

async fn signed(
    version: &str,
    record: &mut Record,
    change: impl FnOnce(&mut Json),
) -> Result<Option<Version>, UpdateError> {
    let key = Key::new();
    let config = config_for(Platform::MacAarch64, keys(&[&key], &[]));
    let bytes = description(version, PACKAGE, change);
    accept(&config, &bytes, &key.sign(&bytes), record, NOW).await
}

async fn refused(change: impl FnOnce(&mut Json)) -> UpdateError {
    let mut record = Record::default();
    let error = signed("2.0.0", &mut record, change).await.unwrap_err();
    assert_eq!(record, Record::default(), "{error}");
    error
}

#[tokio::test]
async fn a_newer_signed_version_is_offered() {
    let mut record = Record::default();
    let got = signed("2.0.0", &mut record, |_| {}).await.unwrap();
    assert_eq!(got, Some(Version::new(2, 0, 0)));
    assert_eq!(record.latest_issued, NOW - 3600);
}

#[tokio::test]
async fn an_equal_or_older_version_is_not_offered() {
    for version in ["1.0.0", "1.0.0+rebuilt", "1.0.0-rc.1", "0.9.9"] {
        let got = signed(version, &mut Record::default(), |_| {}).await;
        assert_eq!(got, Ok(None), "{version}");
    }
    // 一度入れた版は、手で戻した後も下限になる。
    let mut record = Record::default();
    record.started(&Version::new(3, 0, 0), NOW);
    for version in ["2.0.0", "3.0.0"] {
        assert_eq!(signed(version, &mut record, |_| {}).await, Ok(None));
    }
    let newer = signed("3.0.1", &mut record, |_| {}).await.unwrap();
    assert_eq!(newer, Some(Version::new(3, 0, 1)));
}

#[tokio::test]
async fn only_trusted_keys_are_accepted_and_keys_can_rotate() {
    let (old, new, stranger) = (Key::new(), Key::new(), Key::new());
    let bytes = description("2.0.0", PACKAGE, |_| {});
    let both = format!("{}{}", old.sign(&bytes), new.sign(&bytes));
    let run = |trusted: TrustedKeys, signature: String| {
        let config = config_for(Platform::MacAarch64, trusted);
        let bytes = bytes.clone();
        async move { accept(&config, &bytes, &signature, &mut Record::default(), NOW).await }
    };
    let signature = |error| Err(UpdateError::Signature(error));
    let ok = Ok(Some(Version::new(2, 0, 0)));

    assert_eq!(run(keys(&[&old, &new], &[]), new.sign(&bytes)).await, ok);
    assert_eq!(run(keys(&[&old, &new], &[]), old.sign(&bytes)).await, ok);
    // 古いアプリも新しいアプリも、両方で署名した説明を読める。
    assert_eq!(run(keys(&[&old], &[]), both.clone()).await, ok);
    assert_eq!(run(keys(&[&old, &new], &[&old]), both).await, ok);
    assert_eq!(
        run(keys(&[&old, &new], &[&old]), old.sign(&bytes)).await,
        signature(S::Revoked)
    );
    assert_eq!(
        run(keys(&[&old], &[]), stranger.sign(&bytes)).await,
        signature(S::Untrusted)
    );
    // 別の中身への署名は使えない。
    assert_eq!(
        run(keys(&[&old], &[]), old.sign(b"other")).await,
        signature(S::Untrusted)
    );
    for junk in ["", "hello", "untrusted comment: x\ny\n"] {
        assert_eq!(
            run(keys(&[&old], &[]), junk.to_owned()).await,
            signature(S::Unreadable)
        );
    }
    let many = old.sign(&bytes).repeat(5);
    assert_eq!(
        run(keys(&[&old], &[]), many).await,
        signature(S::Unreadable)
    );
}

#[test]
fn a_key_list_without_a_usable_key_is_refused() {
    let key = Key::new().public();
    assert!(TrustedKeys::new(&[&key], &[&key]).is_err());
    assert!(TrustedKeys::new(&[], &[]).is_err());
    assert!(TrustedKeys::new(&["nonsense"], &[]).is_err());
}

#[tokio::test]
async fn the_version_cannot_be_rewritten_after_signing() {
    let key = Key::new();
    let config = config_for(Platform::MacAarch64, keys(&[&key], &[]));
    let old = description("0.9.0", PACKAGE, |_| {});
    let raised = String::from_utf8(old.clone())
        .unwrap()
        .replace("0.9.0", "9.0.0");
    let error = accept(
        &config,
        raised.as_bytes(),
        &key.sign(&old),
        &mut Record::default(),
        NOW,
    )
    .await;
    assert_eq!(error, Err(UpdateError::Signature(S::Untrusted)));
}

#[tokio::test]
async fn other_products_channels_and_formats_are_refused() {
    let description = |error| UpdateError::Description(error);
    assert_eq!(
        refused(|j| j["product"] = "app.example.other".into()).await,
        description(D::Product)
    );
    assert_eq!(
        refused(|j| j["channel"] = "beta".into()).await,
        description(D::Channel)
    );
    assert_eq!(
        refused(|j| j["format"] = 2.into()).await,
        description(D::Format)
    );
    for file in [
        "../setup.exe",
        "a/b.exe",
        "a%2F.exe",
        ".hidden",
        "",
        "a?x=1",
    ] {
        let got = refused(|j| j["platforms"]["darwin-aarch64"]["file"] = file.into()).await;
        assert_eq!(got, description(D::Unreadable), "{file}");
    }
    for (field, value) in [
        ("size", Json::from(0)),
        ("size", Json::from(2_u64 << 30)),
        ("sha256", Json::from("ABC")),
        ("minimumOs", Json::from("newest")),
    ] {
        let got = refused(|j| j["platforms"]["darwin-aarch64"][field] = value).await;
        assert_eq!(got, description(D::Unreadable), "{field}");
    }
    let no_platform = signed("2.0.0", &mut Record::default(), |j| {
        j["platforms"] = serde_json::json!({});
    })
    .await;
    assert_eq!(no_platform, Err(description(D::NoPlatform)));
    let old_os = signed("2.0.0", &mut Record::default(), |j| {
        j["platforms"]["darwin-aarch64"]["minimumOs"] = "15.0".into();
    })
    .await;
    assert_eq!(old_os, Err(description(D::OsTooOld)));
}

#[tokio::test]
async fn expiry_tolerates_a_wrong_clock_but_not_a_frozen_one() {
    const HOUR: u64 = 3600;
    let expired = UpdateError::Description(D::Expired);
    // 期限を少し過ぎただけなら、時計のずれとして受け付ける。
    for (late, ok) in [(47 * HOUR, true), (49 * HOUR, false)] {
        let got = signed("2.0.0", &mut Record::default(), |j| {
            j["issued"] = (NOW - 100 * HOUR).into();
            j["expires"] = (NOW - late).into();
        })
        .await;
        assert_eq!(got.is_ok(), ok, "{late}");
    }
    assert_eq!(
        refused(|j| {
            j["issued"] = (NOW - 100 * HOUR).into();
            j["expires"] = (NOW - 72 * HOUR).into();
        })
        .await,
        expired
    );
    assert_eq!(
        refused(|j| {
            j["issued"] = (NOW + 72 * HOUR).into();
            j["expires"] = (NOW + 96 * HOUR).into();
        })
        .await,
        UpdateError::Description(D::ClockBehind)
    );

    // 新しい説明を受け取った後は、それより古い説明を受け付けない。
    let mut record = Record::default();
    signed("2.0.0", &mut record, |j| j["issued"] = (NOW - HOUR).into())
        .await
        .unwrap();
    let older = signed("2.0.0", &mut record, |j| {
        j["issued"] = (NOW - 2 * HOUR).into();
    })
    .await;
    assert_eq!(older, Err(UpdateError::Description(D::Stale)));
}
