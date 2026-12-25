//! Linux / macOS。`openat`・`fstat` などを、rustix の安全な API で呼ぶ。

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, Prefix};
use std::time::{Duration, SystemTime};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, Stat, CWD};
use rustix::io::Errno;

use super::RawEntry;
use crate::error::{Error, InvalidPath, Result};
use crate::policy::{Class, Facts, FileId};

/// `NOFOLLOW`: 最後の要素がリンクなら失敗する。1 段ずつ開くので、どの段でもリンクをたどらない。
const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// `NONBLOCK`: 調べた後にパイプへ差し替えられても、相手を待ち続けない（通常のファイルには影響しない）。
const FILE_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOCTTY)
    .union(OFlags::CLOEXEC);

pub(crate) fn is_local_disk(_: Prefix<'_>) -> bool {
    true
}

pub(crate) fn open_root(path: &Path) -> Result<File> {
    match rustix::fs::openat(CWD, path, DIR_FLAGS, Mode::empty()) {
        Ok(fd) => Ok(fd.into()),
        Err(errno) => Err(from_errno(errno)),
    }
}

pub(crate) fn probe(dir: &File, name: &str) -> Result<Facts> {
    let stat =
        rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(from_errno)?;
    let mut facts = facts_of(&stat);
    facts.not_downloaded |= is_icloud_stub(name);
    Ok(facts)
}

pub(crate) fn open_dir(dir: &File, name: &str) -> Result<File> {
    open_at(dir, name, DIR_FLAGS)
}

pub(crate) fn open_list(dir: &File, name: Option<&str>) -> Result<File> {
    open_at(dir, name.unwrap_or("."), DIR_FLAGS)
}

pub(crate) fn open_file(dir: &File, name: &str) -> Result<File> {
    open_at(dir, name, FILE_FLAGS)
}

fn open_at(dir: &File, name: &str, flags: OFlags) -> Result<File> {
    rustix::fs::openat(dir, name, flags, Mode::empty())
        .map(File::from)
        .map_err(from_errno)
}

pub(crate) fn facts(handle: &File) -> Result<Facts> {
    rustix::fs::fstat(handle)
        .map(|stat| facts_of(&stat))
        .map_err(from_errno)
}

pub(crate) fn read_at(handle: &File, buf: &mut [u8], offset: u64) -> Result<usize> {
    loop {
        match handle.read_at(buf, offset) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            other => return other.map_err(|e| from_io(&e)),
        }
    }
}

pub(crate) struct DirReader {
    dir: File,
    entries: Dir,
}

impl DirReader {
    pub(crate) fn new(dir: File) -> Result<Self> {
        let entries = Dir::read_from(&dir).map_err(from_errno)?;
        Ok(Self { dir, entries })
    }

    pub(crate) fn next_entry(&mut self) -> Result<Option<RawEntry>> {
        while let Some(entry) = self.entries.read() {
            let entry = entry.map_err(from_errno)?;
            let raw_name = entry.file_name();
            if matches!(raw_name.to_bytes(), b"." | b"..") {
                continue;
            }
            let facts = match rustix::fs::statat(&self.dir, raw_name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => Some(facts_of(&stat)),
                // 一覧の途中で消えた。
                Err(Errno::NOENT) => continue,
                // 中を調べる権限が無い。名前だけを「見分けられない種類」として出す。
                Err(Errno::ACCESS | Errno::PERM) => None,
                Err(errno) => return Err(from_errno(errno)),
            };
            let name = raw_name.to_string_lossy();
            let name_is_lossy = raw_name.to_str().is_err();
            return Ok(Some(RawEntry {
                class: facts.map_or(Class::Other, |f| f.class),
                not_downloaded: facts.is_some_and(|f| f.not_downloaded) || is_icloud_stub(&name),
                volume: facts.map(|f| f.id.volume),
                size: facts.map_or(0, |f| f.size),
                modified: facts.and_then(|f| f.modified),
                name: name.into_owned(),
                name_is_lossy,
            }));
        }
        Ok(None)
    }
}

// `Stat` の各フィールドの幅と符号は OS で違う。
#[allow(
    clippy::unnecessary_cast,
    clippy::cast_lossless,
    clippy::cast_sign_loss,
    clippy::useless_conversion
)]
fn facts_of(stat: &Stat) -> Facts {
    let class = match FileType::from_raw_mode(stat.st_mode) {
        FileType::RegularFile => Class::File,
        FileType::Directory => Class::Dir,
        FileType::Symlink => Class::Link,
        _ => Class::Other,
    };
    let modified = u64::try_from(stat.st_mtime).ok().and_then(|secs| {
        SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs, stat.st_mtime_nsec as u32))
    });
    Facts {
        class,
        id: FileId {
            volume: stat.st_dev as u64,
            file: u128::from(stat.st_ino as u64),
        },
        links: stat.st_nlink as u64,
        size: stat.st_size as u64,
        modified,
        not_downloaded: is_dataless(stat),
    }
}

/// iCloud Drive などの File Provider が、中身を端末から外したファイル・フォルダに付ける印（`SF_DATALESS`）。
#[cfg(target_os = "macos")]
fn is_dataless(stat: &Stat) -> bool {
    const SF_DATALESS: u32 = 0x4000_0000;
    stat.st_flags & SF_DATALESS != 0
}

#[cfg(not(target_os = "macos"))]
fn is_dataless(_: &Stat) -> bool {
    false
}

/// macOS 13 以前の iCloud Drive は、未取得の `a.txt` の代わりに `.a.txt.icloud` という小さなファイルを置く。
fn is_icloud_stub(name: &str) -> bool {
    cfg!(target_os = "macos")
        && name
            .strip_prefix('.')
            .and_then(|rest| rest.strip_suffix(".icloud"))
            .is_some_and(|original| !original.is_empty())
}

fn from_errno(errno: Errno) -> Error {
    match errno {
        Errno::NOENT => Error::NotFound,
        Errno::NOTDIR => Error::NotADirectory,
        Errno::ISDIR => Error::NotAFile,
        Errno::LOOP => Error::Link,
        // macOS の TCC（フォルダへのアクセス許可）による拒否は PERM。
        Errno::ACCESS | Errno::PERM => Error::PermissionDenied,
        Errno::BUSY | Errno::TXTBSY | Errno::AGAIN => Error::InUse,
        // 未取得の中身を取りに行かない設定のプロセスが読んだとき（macOS）。
        #[cfg(target_os = "macos")]
        Errno::DEADLK => Error::NotDownloaded,
        Errno::NAMETOOLONG => Error::InvalidPath(InvalidPath::TooLong),
        // ソケット・相手のいないデバイスを開いた。
        Errno::NXIO | Errno::OPNOTSUPP => Error::Unsupported,
        other => Error::Io {
            kind: other.kind(),
            code: Some(other.raw_os_error()),
        },
    }
}

fn from_io(error: &io::Error) -> Error {
    Errno::from_io_error(error).map_or(
        Error::Io {
            kind: error.kind(),
            code: None,
        },
        from_errno,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_のエラーを理由に分ける() {
        for (errno, want) in [
            (Errno::NOENT, Error::NotFound),
            (Errno::NOTDIR, Error::NotADirectory),
            (Errno::ISDIR, Error::NotAFile),
            (Errno::LOOP, Error::Link),
            (Errno::ACCESS, Error::PermissionDenied),
            (Errno::PERM, Error::PermissionDenied),
            (Errno::BUSY, Error::InUse),
            (Errno::NXIO, Error::Unsupported),
            (
                Errno::NAMETOOLONG,
                Error::InvalidPath(InvalidPath::TooLong),
            ),
        ] {
            assert_eq!(from_errno(errno), want);
        }
        let io = io::Error::from_raw_os_error(Errno::IO.raw_os_error());
        assert_eq!(
            from_io(&io),
            Error::Io {
                kind: io.kind(),
                code: Some(Errno::IO.raw_os_error())
            }
        );
        assert!(matches!(
            from_io(&io::Error::other("x")),
            Error::Io { code: None, .. }
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn 未取得の印を見分ける() {
        let file = tempfile::tempfile().expect("tempfile");
        let mut stat = rustix::fs::fstat(&file).expect("fstat");
        assert!(!facts_of(&stat).not_downloaded);
        stat.st_flags |= 0x4000_0000;
        assert!(facts_of(&stat).not_downloaded);
        assert!(is_icloud_stub(".見積.xlsx.icloud"));
        assert!(!is_icloud_stub("見積.xlsx.icloud"));
        assert!(!is_icloud_stub(".icloud"));
    }
}
