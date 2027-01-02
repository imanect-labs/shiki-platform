//! 入れる直前の確かめ。

#![allow(clippy::unwrap_used, clippy::panic)]

mod support;

use std::fs;

use semver::Version;
use shiki_desktop_update::{
    check, download, open_package, CheckResult, CodeSignature, PackageError as P, Platform, Record,
    UpdateError, UpdatePermit, VerifiedPackage,
};
use support::*;

struct Fixed(bool);

impl CodeSignature for Fixed {
    fn is_ours(&self, _package: &[u8], _platform: Platform) -> bool {
        self.0
    }
}

/// `package` を版 2.0.0 として署名し、取って開く。
async fn open(platform: Platform, package: &[u8]) -> Result<VerifiedPackage, UpdateError> {
    open_with(platform, package, &Record::default(), |_| {}).await
}

async fn open_with(
    platform: Platform,
    package: &[u8],
    record: &Record,
    tamper: impl FnOnce(&std::path::Path),
) -> Result<VerifiedPackage, UpdateError> {
    let key = Key::new();
    let config = config_for(platform, keys(&[&key], &[]));
    let bytes = description("2.0.0", package, |j| {
        j["platforms"]["darwin-aarch64"]["installerSignature"] = "sig".into();
    });
    let fake = Fake::new([
        Reply::ok(&bytes),
        Reply::ok(key.sign(&bytes).as_bytes()),
        Reply::ok(package),
    ]);
    let settings = allowed_settings();
    let permit = UpdatePermit::new(&settings).unwrap();
    let CheckResult::Available(offer) =
        check(&permit, &config, &fake, &mut Record::default(), NOW).await?
    else {
        panic!("新しい版が無い");
    };
    let dir = tempfile::tempdir().unwrap();
    let path = download(&permit, &config, &fake, &offer, dir.path()).await?;
    tamper(&path);
    open_package(&config, &offer, record, &path)
}

fn refused(result: Result<VerifiedPackage, UpdateError>) -> P {
    match result {
        Err(UpdateError::Package(error)) => error,
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("受け付けた"),
    }
}

#[tokio::test]
async fn the_version_inside_must_match() {
    let mac = app_archive("2.0.0", PRODUCT);
    let package = open(Platform::MacAarch64, &mac).await.unwrap();
    let installable = package.approve(&Fixed(true)).unwrap();
    assert_eq!(installable.bytes(), mac);
    assert_eq!(installable.version(), &Version::new(2, 0, 0));
    assert_eq!(installable.installer_signature(), Some("sig"));

    let windows = installer(&["2.0.0"]);
    open(Platform::WindowsX86_64, &windows).await.unwrap();

    // 古い中身に、新しい版の番号を付けて署名しても通らない。
    for old in ["1.0.0", "2.0.1", "2.0.0-rc.1", "2.0"] {
        let mac = app_archive(old, PRODUCT);
        assert_eq!(
            refused(open(Platform::MacAarch64, &mac).await),
            P::VersionMismatch
        );
        let windows = installer(&[old]);
        assert_eq!(
            refused(open(Platform::WindowsX86_64, &windows).await),
            P::VersionMismatch
        );
    }
    let mixed = installer(&["2.0.0", "1.0.0"]);
    assert_eq!(
        refused(open(Platform::WindowsX86_64, &mixed).await),
        P::Unreadable
    );
    let other = app_archive("2.0.0", "app.example.other");
    assert_eq!(
        refused(open(Platform::MacAarch64, &other).await),
        P::IdentifierMismatch
    );
}

#[tokio::test]
async fn an_unreadable_or_tricky_package_is_refused() {
    let plist = info_plist("2.0.0", PRODUCT);
    let main = "A.app/Contents/Info.plist";
    let tricky = [
        archive(&[]),
        archive(&[("A.app/Contents/other", Some(b"x"))]),
        archive(&[("A/Contents/Info.plist", Some(&plist))]),
        // 先頭の段が 2 つ: 入れ替えでは後の方が上書きする。
        archive(&[
            (main, Some(&plist)),
            ("B.app/Contents/Info.plist", Some(b"x")),
        ]),
        archive(&[(main, Some(&plist)), (main, Some(&plist))]),
        archive(&[
            (main, Some(&plist)),
            ("A.app/contents/info.plist", Some(b"x")),
        ]),
        archive(&[(main, Some(&plist)), ("A.app/../x", Some(b"x"))]),
        archive(&[("A.app/Contents", Some(b"x")), (main, Some(&plist))]),
        archive(&[(main, None)]),
        b"not an archive".to_vec(),
    ];
    for package in &tricky {
        assert_eq!(
            refused(open(Platform::MacAarch64, package).await),
            P::Unreadable
        );
    }
    let mut broken = vec![installer(&["2.0.0"])[..200].to_vec(), b"MZ".to_vec()];
    broken.push(mac_bytes());
    for package in &broken {
        assert_eq!(
            refused(open(Platform::WindowsX86_64, package).await),
            P::Unreadable
        );
    }
}

fn mac_bytes() -> Vec<u8> {
    app_archive("2.0.0", PRODUCT)
}

#[test]
fn a_damaged_installer_never_panics() {
    // 途中で切れた PE や、長さを書き換えた PE を読んでも落ちない。
    let whole = installer(&["2.0.0"]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        for at in (0..whole.len()).step_by(3) {
            let mut damaged = whole.clone();
            damaged[at] ^= 0xff;
            let _ = open(Platform::WindowsX86_64, &damaged).await;
            if at > 0 {
                let _ = open(Platform::WindowsX86_64, &whole[..at]).await;
            }
        }
    });
}

#[tokio::test]
async fn it_is_checked_again_just_before_installing() {
    let mac = mac_bytes();
    let changed = open_with(Platform::MacAarch64, &mac, &Record::default(), |path| {
        let mut bytes = fs::read(path).unwrap();
        bytes[10] ^= 1;
        fs::write(path, bytes).unwrap();
    })
    .await;
    assert_eq!(refused(changed), P::Changed);

    let mut record = Record::default();
    record.started(&Version::new(2, 0, 0), NOW);
    let installed = open_with(Platform::MacAarch64, &mac, &record, |_| {}).await;
    assert_eq!(refused(installed), P::NotNewer);

    let package = open(Platform::MacAarch64, &mac).await.unwrap();
    let unsigned = package.approve(&Fixed(false));
    assert!(matches!(
        unsigned,
        Err(UpdateError::Package(P::CodeSignature))
    ));
}
