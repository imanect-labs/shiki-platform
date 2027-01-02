//! 取得の制限と、途中からの再開。

#![allow(clippy::unwrap_used, clippy::panic)]

mod support;

use std::fs;
use std::path::PathBuf;

use shiki_desktop_update::{
    check, download, CheckResult, DownloadError as E, Offer, Platform, Record, TransportError,
    UpdateConfig, UpdateError, UpdatePermit,
};
use support::*;
use url::Url;

const PACKAGE: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
const URL: &str = "https://updates.example.com/stable/Shiki%20Desktop.pkg";

struct Setup {
    config: UpdateConfig,
    offer: Offer,
    dir: tempfile::TempDir,
}

async fn setup() -> Setup {
    let key = Key::new();
    let config = config_for(Platform::MacAarch64, keys(&[&key], &[]));
    let bytes = description("2.0.0", PACKAGE, |_| {});
    let fake = Fake::new([Reply::ok(&bytes), Reply::ok(key.sign(&bytes).as_bytes())]);
    let settings = allowed_settings();
    let permit = UpdatePermit::new(&settings).unwrap();
    let result = check(&permit, &config, &fake, &mut Record::default(), NOW)
        .await
        .unwrap();
    let CheckResult::Available(offer) = result else {
        panic!("新しい版が無い");
    };
    Setup {
        config,
        offer,
        dir: tempfile::tempdir().unwrap(),
    }
}

impl Setup {
    async fn run(&self, fake: &Fake) -> Result<PathBuf, UpdateError> {
        let settings = allowed_settings();
        let permit = UpdatePermit::new(&settings).unwrap();
        download(&permit, &self.config, fake, &self.offer, self.dir.path()).await
    }

    /// 置かれたファイルの拡張子。`pkg` は確かめ終えたもの。
    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dir.path())
            .unwrap()
            .map(|e| {
                let path = e.unwrap().path();
                path.extension().unwrap().to_str().unwrap().to_owned()
            })
            .collect();
        names.sort();
        names
    }
}

fn failed(error: E) -> Result<PathBuf, UpdateError> {
    Err(UpdateError::Download(error))
}

#[tokio::test]
async fn a_whole_file_is_checked_and_kept_once() {
    let setup = setup().await;
    let fake = Fake::new([Reply::ok(PACKAGE)]);
    let path = setup.run(&fake).await.unwrap();
    assert_eq!(fs::read(&path).unwrap(), PACKAGE);
    assert_eq!(fake.asked(), [(URL.to_owned(), None)]);
    assert_eq!(setup.files(), ["pkg"]);
    // 2 回目は通信しない。
    let untouched = Fake::default();
    assert_eq!(setup.run(&untouched).await.unwrap(), path);
    assert!(untouched.asked().is_empty());
    // 置いた後で中身が変わっていたら、取り直す。
    fs::write(&path, b"tampered").unwrap();
    let again = Fake::new([Reply::ok(PACKAGE)]);
    setup.run(&again).await.unwrap();
    assert_eq!(fs::read(&path).unwrap(), PACKAGE);
}

#[tokio::test]
async fn an_interrupted_download_continues() {
    let setup = setup().await;
    let cut = Fake::new([Reply::cut(PACKAGE, 10)]);
    assert_eq!(
        setup.run(&cut).await,
        failed(E::Transport(TransportError::Other))
    );
    assert_eq!(setup.files(), ["part"]);
    // 黙って短く終わっても、入れる形にはしない。
    let mut truncated = Reply::partial(PACKAGE, 10, PACKAGE.len());
    truncated.chunks.truncate(1);
    let short = Fake::new([truncated]);
    assert_eq!(setup.run(&short).await, failed(E::Incomplete));
    assert_eq!(setup.files(), ["part"]);

    let rest = Fake::new([Reply::partial(PACKAGE, 17, PACKAGE.len())]);
    let path = setup.run(&rest).await.unwrap();
    assert_eq!(rest.asked(), [(URL.to_owned(), Some(17))]);
    assert_eq!(fs::read(path).unwrap(), PACKAGE);
}

#[tokio::test]
async fn a_server_that_cannot_resume_starts_over() {
    let total = PACKAGE.len();
    // 続きを無視して全部を返す、範囲外と言う、違う位置を返す。
    let answers = [
        vec![Reply::ok(PACKAGE)],
        vec![Reply::status(416), Reply::ok(PACKAGE)],
        vec![Reply::partial(PACKAGE, 4, total), Reply::ok(PACKAGE)],
        vec![Reply::partial(PACKAGE, 10, total + 1), Reply::ok(PACKAGE)],
    ];
    for replies in answers {
        let setup = setup().await;
        let cut = Fake::new([Reply::cut(PACKAGE, 10)]);
        setup.run(&cut).await.unwrap_err();
        let fake = Fake::new(replies);
        let path = setup.run(&fake).await.unwrap();
        assert_eq!(fs::read(path).unwrap(), PACKAGE);
    }
}

#[tokio::test]
async fn wrong_content_and_size_are_thrown_away() {
    let setup = setup().await;
    let mut other = PACKAGE.to_vec();
    other[0] ^= 1;
    let fake = Fake::new([Reply::ok(&other)]);
    assert_eq!(setup.run(&fake).await, failed(E::Mismatch));
    assert!(setup.files().is_empty());

    let mut long = PACKAGE.to_vec();
    long.push(b'!');
    let fake = Fake::new([Reply::ok(&long)]);
    assert_eq!(setup.run(&fake).await, failed(E::TooLarge));
    assert!(setup.files().is_empty());

    let mut declared = Reply::ok(PACKAGE);
    declared.content_length = Some(1 << 40);
    assert_eq!(setup.run(&Fake::new([declared])).await, failed(E::TooLarge));
    assert_eq!(
        setup.run(&Fake::new([Reply::status(503)])).await,
        failed(E::Status(503))
    );
}

#[tokio::test]
async fn redirects_go_only_to_allowed_https_hosts() {
    let setup = setup().await;
    let cases = [
        ("http://cdn.example.com/a", E::NotHttps),
        ("https://evil.example.net/a", E::HostNotAllowed),
        ("https://cdn.example.com:8443/a", E::HostNotAllowed),
        ("https://user:pw@cdn.example.com/a", E::HostNotAllowed),
        (
            "//updates.example.com.evil.example.net/a",
            E::HostNotAllowed,
        ),
    ];
    for (to, error) in cases {
        let fake = Fake::new([Reply::redirect(to)]);
        assert_eq!(setup.run(&fake).await, failed(error), "{to}");
        assert_eq!(fake.asked().len(), 1, "{to}");
    }
    let lost = Fake::new([Reply::status(302)]);
    assert_eq!(setup.run(&lost).await, failed(E::BadRedirect));
    let round = Fake::new((0..9).map(|_| Reply::redirect("https://cdn.example.com/a")));
    assert_eq!(setup.run(&round).await, failed(E::TooManyRedirects));
    assert_eq!(round.asked().len(), 6);

    let fine = Fake::new([
        Reply::redirect("https://cdn.example.com/a?token=x"),
        Reply::redirect("/b"),
        Reply::ok(PACKAGE),
    ]);
    setup.run(&fine).await.unwrap();
    let urls: Vec<String> = fine.asked().into_iter().map(|(url, _)| url).collect();
    assert_eq!(urls[2], "https://cdn.example.com/b");
}

#[tokio::test]
async fn files_of_other_releases_are_removed() {
    let setup = setup().await;
    let old = setup.dir.path().join(format!("{}.pkg", "a".repeat(64)));
    let note = setup.dir.path().join("keep.txt");
    fs::write(&old, b"old").unwrap();
    fs::write(&note, b"note").unwrap();
    setup.run(&Fake::new([Reply::ok(PACKAGE)])).await.unwrap();
    assert!(!old.exists() && note.exists());
}

#[test]
fn the_description_must_be_plain_https() {
    let key = Key::new();
    for url in [
        "http://updates.example.com/latest.json",
        "https://user@updates.example.com/latest.json",
        "https://updates.example.com/latest.json?token=x",
    ] {
        let result = UpdateConfig::new(
            Url::parse(url).unwrap(),
            &[],
            PRODUCT,
            "stable",
            Platform::MacAarch64,
            semver::Version::new(1, 0, 0),
            shiki_desktop_update::OsVersion::parse("14").unwrap(),
            keys(&[&key], &[]),
        );
        assert!(result.is_err(), "{url}");
    }
}
