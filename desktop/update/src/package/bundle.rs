//! macOS の配布物（`.app` を固めた `tar.gz`）から、`Info.plist` の版と ID を読む。
//!
//! 入れ替える部品は、先頭の 1 段を外して全部をアプリの中へ展開する。そのため、先頭が 1 つの `.app` で、
//! 展開先が `Contents/Info.plist` になる項目がちょうど 1 つのものだけを受け付ける。

use std::ffi::OsStr;
use std::io::{Cursor, Read};
use std::path::{Component, Path};

use flate2::read::GzDecoder;

use crate::error::PackageError;

/// 展開して読む量の上限（圧縮爆弾を止める）。
const MAX_UNPACKED: u64 = 2 * 1024 * 1024 * 1024;
const MAX_PLIST: u64 = 1024 * 1024;

pub(super) struct Info {
    pub version: String,
    pub identifier: String,
}

pub(super) fn info(archive: &[u8]) -> Result<Info, PackageError> {
    let mut archive = tar::Archive::new(GzDecoder::new(Cursor::new(archive)).take(MAX_UNPACKED));
    let mut root = None;
    let mut found = None;
    for entry in archive.entries().map_err(|_| PackageError::Unreadable)? {
        let mut entry = entry.map_err(|_| PackageError::Unreadable)?;
        let path = entry.path().map_err(|_| PackageError::Unreadable)?;
        let parts = plain_parts(&path).ok_or(PackageError::Unreadable)?;
        let Some((first, rest)) = parts.split_first() else {
            return Err(PackageError::Unreadable);
        };
        if root.get_or_insert_with(|| (*first).to_owned()).as_os_str() != *first {
            return Err(PackageError::Unreadable);
        }
        // APFS は大文字と小文字を区別しないことが多い。区別せずに数える。
        let is = |part: &OsStr, name: &str| part.eq_ignore_ascii_case(name);
        match rest {
            [contents] if is(contents, "Contents") => {
                if !entry.header().entry_type().is_dir() {
                    return Err(PackageError::Unreadable);
                }
            }
            [contents, plist] if is(contents, "Contents") && is(plist, "Info.plist") => {
                if found.is_some() || !entry.header().entry_type().is_file() {
                    return Err(PackageError::Unreadable);
                }
                let mut bytes = Vec::new();
                (&mut entry)
                    .take(MAX_PLIST)
                    .read_to_end(&mut bytes)
                    .map_err(|_| PackageError::Unreadable)?;
                found = Some(bytes);
            }
            _ => {}
        }
    }
    let is_app = root
        .as_deref()
        .is_some_and(|name| Path::new(name).extension().is_some_and(|e| e == "app"));
    let bytes = found.filter(|_| is_app).ok_or(PackageError::Unreadable)?;
    let plist = plist::Value::from_reader(Cursor::new(bytes))
        .ok()
        .and_then(plist::Value::into_dictionary)
        .ok_or(PackageError::Unreadable)?;
    let text = |key| {
        plist
            .get(key)
            .and_then(plist::Value::as_string)
            .map(str::to_owned)
            .ok_or(PackageError::Unreadable)
    };
    Ok(Info {
        version: text("CFBundleShortVersionString")?,
        identifier: text("CFBundleIdentifier")?,
    })
}

/// `..` や絶対パスを含まない、素直な相対パスの各段。
fn plain_parts(path: &Path) -> Option<Vec<&OsStr>> {
    path.components()
        .map(|component| match component {
            Component::Normal(part) => Some(part),
            _ => None,
        })
        .collect()
}
