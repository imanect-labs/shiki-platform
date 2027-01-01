//! 大きさと行き先を限った取得。途中のファイルは `.part` に置き、SHA-256 が合ったものだけを名前を変えて置く。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use url::{Origin, Url};

use crate::check::{Offer, UpdateConfig, UpdatePermit};
use crate::error::{DownloadError, UpdateError};
use crate::transport::{Body, Request, Response, Transport};

const MAX_REDIRECTS: usize = 5;

/// 行ってよい先。`https` の決めた origin だけで、資格情報の付いた URL は使わない。
pub(crate) struct Allowed(Vec<Origin>);

impl Allowed {
    pub(crate) fn new(urls: &[&Url]) -> Result<Self, DownloadError> {
        let allowed = Self(urls.iter().map(|url| url.origin()).collect());
        urls.iter().try_for_each(|url| allowed.check(url))?;
        Ok(allowed)
    }

    pub(crate) fn check(&self, url: &Url) -> Result<(), DownloadError> {
        if url.scheme() != "https" {
            return Err(DownloadError::NotHttps);
        }
        let plain = url.username().is_empty() && url.password().is_none();
        if plain && self.0.contains(&url.origin()) {
            Ok(())
        } else {
            Err(DownloadError::HostNotAllowed)
        }
    }
}

/// 転送を 1 段ずつ確かめながら追う。
async fn fetch<T: Transport>(
    transport: &T,
    allowed: &Allowed,
    mut url: Url,
    range_from: Option<u64>,
) -> Result<Response<T::Body>, DownloadError> {
    for _ in 0..=MAX_REDIRECTS {
        allowed.check(&url)?;
        let response = transport
            .get(Request {
                url: url.clone(),
                range_from,
            })
            .await
            .map_err(DownloadError::Transport)?;
        if !matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            return Ok(response);
        }
        url = response
            .location
            .as_deref()
            .and_then(|location| url.join(location).ok())
            .ok_or(DownloadError::BadRedirect)?;
    }
    Err(DownloadError::TooManyRedirects)
}

/// 説明と署名のような小さいものを、上限を決めて丸ごと受け取る。
pub(crate) async fn fetch_small<T: Transport>(
    transport: &T,
    allowed: &Allowed,
    url: Url,
    limit: u64,
) -> Result<Vec<u8>, DownloadError> {
    let mut response = fetch(transport, allowed, url, None).await?;
    if response.status != 200 {
        return Err(DownloadError::Status(response.status));
    }
    if response.content_length.is_some_and(|length| length > limit) {
        return Err(DownloadError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .body
        .chunk()
        .await
        .map_err(DownloadError::Transport)?
    {
        if (bytes.len() + chunk.len()) as u64 > limit {
            return Err(DownloadError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// 配布物を `dir` に取り、確かめ終えたファイルの場所を返す。
///
/// 途中で切れても `.part` を残し、次は続きから取る。`dir` はこの用途だけに使う場所にする
/// （ほかの版の `.part` と `.pkg` は消す）。ファイル名は SHA-256 で、配布元の付けた名前は使わない。
pub async fn download<T: Transport>(
    _permit: &UpdatePermit<'_>,
    config: &UpdateConfig,
    transport: &T,
    offer: &Offer,
    dir: &Path,
) -> Result<PathBuf, UpdateError> {
    fs::create_dir_all(dir)?;
    let done = package_path(dir, offer);
    let part = dir.join(format!("{}.part", offer.sha256));
    discard_others(dir, &[&done, &part])?;
    if matches(&done, offer)? {
        return Ok(done);
    }
    remove(&done)?;

    // 続きを頼んで断られたら、1 度だけ最初から取り直す。
    for _ in 0..2 {
        let have = match fs::metadata(&part) {
            Ok(metadata) if metadata.len() <= offer.size => metadata.len(),
            Ok(_) => {
                remove(&part)?;
                0
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error.into()),
        };
        if have == offer.size {
            return finish(&part, &done, offer);
        }
        let range = (have > 0).then_some(have);
        let response = fetch(transport, &config.allowed, offer.url.clone(), range).await?;
        let from = match response.status {
            200 => 0,
            206 if range.is_some()
                && continues(response.content_range.as_deref(), have, offer.size) =>
            {
                have
            }
            206 | 416 if range.is_some() => {
                remove(&part)?;
                continue;
            }
            status => return Err(DownloadError::Status(status).into()),
        };
        receive(response, &part, from, offer.size).await?;
        return finish(&part, &done, offer);
    }
    Err(DownloadError::Incomplete.into())
}

pub(crate) fn package_path(dir: &Path, offer: &Offer) -> PathBuf {
    dir.join(format!("{}.pkg", offer.sha256))
}

/// `bytes 100-199/200` の形が、持っている続きから最後までか。
fn continues(content_range: Option<&str>, have: u64, size: u64) -> bool {
    let Some((range, total)) = content_range
        .and_then(|value| value.strip_prefix("bytes "))
        .and_then(|value| value.split_once('/'))
    else {
        return false;
    };
    range == format!("{have}-{}", size - 1) && (total == "*" || total.parse() == Ok(size))
}

async fn receive<B: Body>(
    mut response: Response<B>,
    part: &Path,
    from: u64,
    size: u64,
) -> Result<(), UpdateError> {
    if response
        .content_length
        .is_some_and(|length| length > size - from)
    {
        remove(part)?;
        return Err(DownloadError::TooLarge.into());
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(from > 0)
        .truncate(from == 0)
        .open(part)?;
    let mut have = from;
    loop {
        match response.body.chunk().await {
            Ok(Some(chunk)) => {
                have += chunk.len() as u64;
                if have > size {
                    drop(file);
                    remove(part)?;
                    return Err(DownloadError::TooLarge.into());
                }
                file.write_all(&chunk)?;
            }
            Ok(None) => break,
            Err(error) => {
                file.sync_all()?;
                return Err(DownloadError::Transport(error).into());
            }
        }
    }
    file.sync_all()?;
    if have < size {
        return Err(DownloadError::Incomplete.into());
    }
    Ok(())
}

fn finish(part: &Path, done: &Path, offer: &Offer) -> Result<PathBuf, UpdateError> {
    if !matches(part, offer)? {
        remove(part)?;
        return Err(DownloadError::Mismatch.into());
    }
    fs::rename(part, done)?;
    Ok(done.to_path_buf())
}

/// 大きさと SHA-256 が説明どおりのファイルがあるか。
fn matches(path: &Path, offer: &Offer) -> io::Result<bool> {
    match read_verified(path, offer) {
        Ok(bytes) => Ok(bytes.is_some()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// 読んだ中身そのものを確かめて返す（確かめた後でファイルを読み直さない）。合わなければ `None`。
pub(crate) fn read_verified(path: &Path, offer: &Offer) -> io::Result<Option<Vec<u8>>> {
    let file = File::open(path)?;
    if file.metadata()?.len() != offer.size {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(offer.size + 1).read_to_end(&mut bytes)?;
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((bytes.len() as u64 == offer.size && digest == offer.sha256).then_some(bytes))
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// 前の版の取りかけと配布物を消す。この仕組みが付けた名前のものだけを消す。
fn discard_others(dir: &Path, keep: &[&Path]) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let ours = path
            .extension()
            .is_some_and(|extension| extension == "part" || extension == "pkg")
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.len() == 64);
        if ours && !keep.contains(&path.as_path()) {
            remove(&path)?;
        }
    }
    Ok(())
}
