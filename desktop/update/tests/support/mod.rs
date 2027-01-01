//! テストの道具。署名の鍵は、その場で作って捨てる。

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

use minisign::KeyPair;
use semver::Version;
use sha2::{Digest, Sha256};
use shiki_desktop_managed::{Effective, Managed, Person, ServerPolicy};
use shiki_desktop_update::{
    Body, OsVersion, Platform, Request, Response, Transport, TransportError, TrustedKeys,
    UpdateConfig,
};
use url::Url;

pub const NOW: u64 = 1_800_000_000;
pub const PRODUCT: &str = "app.imanect.shiki.desktop";
pub const DESCRIPTION: &str = "https://updates.example.com/stable/latest.json";

pub struct Key(KeyPair);

impl Key {
    pub fn new() -> Self {
        Self(KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519).unwrap())
    }

    pub fn public(&self) -> String {
        self.0.pk.to_base64()
    }

    pub fn sign(&self, data: &[u8]) -> String {
        minisign::sign(None, &self.0.sk, Cursor::new(data), None, None)
            .unwrap()
            .into_string()
    }
}

pub fn allowed_settings() -> Effective {
    Effective::merge(
        &Managed::default(),
        &Person::default(),
        &ServerPolicy::default(),
    )
}

pub fn keys(trusted: &[&Key], revoked: &[&Key]) -> TrustedKeys {
    let trusted: Vec<String> = trusted.iter().map(|k| k.public()).collect();
    let revoked: Vec<String> = revoked.iter().map(|k| k.public()).collect();
    TrustedKeys::new(
        &trusted.iter().map(String::as_str).collect::<Vec<_>>(),
        &revoked.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .unwrap()
}

pub fn config_for(platform: Platform, keys: TrustedKeys) -> UpdateConfig {
    UpdateConfig::new(
        Url::parse(DESCRIPTION).unwrap(),
        &[Url::parse("https://cdn.example.com").unwrap()],
        PRODUCT,
        "stable",
        platform,
        Version::new(1, 0, 0),
        OsVersion::parse("14.0").unwrap(),
        keys,
    )
    .unwrap()
}

pub fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 署名する説明。`change` で一部を書き換える。
pub fn description(version: &str, package: &[u8], change: impl FnOnce(&mut Json)) -> Vec<u8> {
    let artifact = serde_json::json!({
        "file": "Shiki Desktop.pkg",
        "size": package.len(),
        "sha256": digest(package),
        "minimumOs": "12.0",
    });
    let mut json = serde_json::json!({
        "format": 1,
        "product": PRODUCT,
        "channel": "stable",
        "version": version,
        "issued": NOW - 3600,
        "expires": NOW + 7 * 86400,
        "platforms": { "darwin-aarch64": artifact, "windows-x86_64": artifact },
    });
    change(&mut json);
    serde_json::to_vec(&json).unwrap()
}

pub type Json = serde_json::Value;

/// 頼まれた URL と、続きの位置。
pub type Asked = (String, Option<u64>);

/// 決めた順に応答を返し、頼まれた内容を覚える。
#[derive(Default, Clone)]
pub struct Fake {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    pub requests: Arc<Mutex<Vec<Asked>>>,
}

#[derive(Default)]
pub struct Reply {
    pub status: u16,
    pub location: Option<String>,
    pub content_range: Option<String>,
    pub content_length: Option<u64>,
    pub chunks: VecDeque<Result<Vec<u8>, TransportError>>,
}

impl Reply {
    pub fn ok(body: &[u8]) -> Self {
        Self {
            status: 200,
            chunks: body.chunks(7).map(|c| Ok(c.to_vec())).collect(),
            ..Self::default()
        }
    }

    pub fn status(status: u16) -> Self {
        Self {
            status,
            ..Self::default()
        }
    }

    pub fn redirect(to: &str) -> Self {
        Self {
            status: 302,
            location: Some(to.to_owned()),
            ..Self::default()
        }
    }

    pub fn partial(body: &[u8], from: usize, total: usize) -> Self {
        Self {
            status: 206,
            content_range: Some(format!("bytes {from}-{}/{total}", total - 1)),
            ..Self::ok(&body[from..])
        }
    }

    /// `length` まで送った所で切れる。
    pub fn cut(body: &[u8], length: usize) -> Self {
        let mut reply = Self::ok(&body[..length]);
        reply.chunks.push_back(Err(TransportError::Other));
        reply
    }
}

impl Fake {
    pub fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        let fake = Self::default();
        fake.push(replies);
        fake
    }

    pub fn push(&self, replies: impl IntoIterator<Item = Reply>) {
        self.replies.lock().unwrap().extend(replies);
    }

    pub fn asked(&self) -> Vec<Asked> {
        self.requests.lock().unwrap().clone()
    }
}

pub struct FakeBody(VecDeque<Result<Vec<u8>, TransportError>>);

impl Body for FakeBody {
    async fn chunk(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        self.0.pop_front().transpose()
    }
}

impl Transport for Fake {
    type Body = FakeBody;

    async fn get(&self, request: Request) -> Result<Response<FakeBody>, TransportError> {
        self.requests
            .lock()
            .unwrap()
            .push((request.url.to_string(), request.range_from));
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or(TransportError::Connect)?;
        Ok(Response {
            status: reply.status,
            location: reply.location,
            content_range: reply.content_range,
            content_length: reply.content_length,
            body: FakeBody(reply.chunks),
        })
    }
}

/// `.app` を固めた配布物。`entries` は (パス, 中身)。中身が `None` ならディレクトリ。
pub fn archive(entries: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    for (path, content) in entries {
        let mut header = tar::Header::new_gnu();
        let bytes = content.unwrap_or_default();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_entry_type(if content.is_some() {
            tar::EntryType::Regular
        } else {
            tar::EntryType::Directory
        });
        // `..` を含む名前も試すので、名前の欄へ直に書く。
        header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
        header.set_cksum();
        tar.append(&header, bytes).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

pub fn info_plist(version: &str, identifier: &str) -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
         <key>CFBundleIdentifier</key><string>{identifier}</string>\
         <key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"
    )
    .into_bytes()
}

pub fn app_archive(version: &str, identifier: &str) -> Vec<u8> {
    archive(&[
        ("Shiki Desktop.app/", None),
        ("Shiki Desktop.app/Contents/", None),
        (
            "Shiki Desktop.app/Contents/Info.plist",
            Some(&info_plist(version, identifier)),
        ),
    ])
}

fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn pad(bytes: &mut Vec<u8>) {
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
}

/// `VS_VERSIONINFO` の節。
fn node(
    key: &str,
    is_text: bool,
    value_length: usize,
    value: &[u8],
    children: &[Vec<u8>],
) -> Vec<u8> {
    let mut out = vec![0; 6];
    out[2..4].copy_from_slice(&(value_length as u16).to_le_bytes());
    out[4..6].copy_from_slice(&u16::from(is_text).to_le_bytes());
    out.extend(wide(key));
    pad(&mut out);
    out.extend_from_slice(value);
    for child in children {
        pad(&mut out);
        out.extend_from_slice(child);
    }
    let length = (out.len() as u16).to_le_bytes();
    out[..2].copy_from_slice(&length);
    out
}

fn string(key: &str, value: &str) -> Vec<u8> {
    node(
        key,
        true,
        value.encode_utf16().count() + 1,
        &wide(value),
        &[],
    )
}

/// 版の資源だけを持つ最小の PE（64 bit）。NSIS のインストーラーと同じ形の表を作る。
pub fn installer(versions: &[&str]) -> Vec<u8> {
    let tables: Vec<Vec<u8>> = versions
        .iter()
        .map(|version| {
            node(
                "041104b0",
                true,
                0,
                &[],
                &[
                    string("ProductName", "Shiki Desktop"),
                    string("ProductVersion", version),
                ],
            )
        })
        .collect();
    let info = node(
        "VS_VERSION_INFO",
        false,
        52,
        &[0; 52],
        &[node("StringFileInfo", true, 0, &[], &tables)],
    );

    const RVA: u32 = 0x1000;
    const RAW: usize = 0x200;
    // 型 → 名前 → 言語 の 3 段の表（各 24 バイト）、資源の位置と大きさ（16 バイト）、中身。
    let mut resources = Vec::new();
    for (id, next) in [(16_u32, 0x8000_0018_u32), (1, 0x8000_0030), (0x411, 0x48)] {
        resources.extend([0; 12]);
        resources.extend(0_u16.to_le_bytes());
        resources.extend(1_u16.to_le_bytes());
        resources.extend(id.to_le_bytes());
        resources.extend(next.to_le_bytes());
    }
    resources.extend((RVA + 0x58).to_le_bytes());
    resources.extend((info.len() as u32).to_le_bytes());
    resources.extend([0; 8]);
    resources.extend(info);

    let mut file = vec![0; RAW];
    let put = |file: &mut Vec<u8>, at: usize, bytes: &[u8]| {
        file[at..at + bytes.len()].copy_from_slice(bytes);
    };
    put(&mut file, 0, b"MZ");
    put(&mut file, 0x3c, &0x40_u32.to_le_bytes());
    put(&mut file, 0x40, b"PE\0\0");
    put(&mut file, 0x46, &1_u16.to_le_bytes());
    put(&mut file, 0x54, &240_u16.to_le_bytes());
    put(&mut file, 0x58, &0x20b_u16.to_le_bytes());
    put(&mut file, 0x58 + 128, &RVA.to_le_bytes());
    let size = (resources.len() as u32).to_le_bytes();
    put(&mut file, 0x58 + 132, &size);
    let section = 0x58 + 240;
    put(&mut file, section, b".rsrc");
    put(&mut file, section + 12, &RVA.to_le_bytes());
    put(&mut file, section + 16, &size);
    put(&mut file, section + 20, &(RAW as u32).to_le_bytes());
    file.extend(resources);
    file
}
