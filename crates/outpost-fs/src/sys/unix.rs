//! Linux / macOS。`openat`・`fstat` などを、rustix の安全な API で呼ぶ。

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::{Duration, SystemTime};

use rustix::fd::OwnedFd;
#[cfg(target_os = "macos")]
use rustix::fs::AtFlags;
use rustix::fs::{Dir, FileType, Mode, OFlags, Stat, CWD};
use rustix::io::Errno;

use super::RawEntry;
use crate::error::{Error, InvalidPath, OutsideReason, Result};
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

pub(crate) fn real_path(path: &Path) -> Result<PathBuf> {
    path.canonicalize().map_err(|e| from_io(&e))
}

/// `/` と、そこから許可したフォルダまでの名前。
pub(crate) fn steps_to(real: &Path) -> (PathBuf, Vec<OsString>) {
    let names = real
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_owned()),
            _ => None,
        })
        .collect();
    (PathBuf::from("/"), names)
}

/// 許可したフォルダまでの段を開く指定。読む権限が無くても、通り抜けられれば開ける。
#[cfg(target_os = "linux")]
const STEP_FLAGS: OFlags = OFlags::PATH
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
#[cfg(target_os = "macos")]
const STEP_FLAGS: OFlags =
    OFlags::from_bits_retain(libc::O_SEARCH.cast_unsigned() | DIR_FLAGS.bits());

pub(crate) fn open_top(path: &Path) -> Result<File> {
    rustix::fs::openat(CWD, path, STEP_FLAGS, Mode::empty())
        .map(File::from)
        .map_err(from_errno)
}

/// マウントは越える（`/home` が別のボリュームでもよい）。種類は、呼ぶ側が開いたハンドルで確かめる。
pub(crate) fn open_step(parent: &File, name: &OsStr) -> Result<File> {
    rustix::fs::openat(parent, name, STEP_FLAGS, Mode::empty())
        .map(File::from)
        .map_err(from_errno)
}

/// 移動すると変更時刻が変わると確かめたファイルシステムだけを通す。
///
/// `statfs` の番号は ext2・ext3・ext4 で同じなので、マウントの一覧にある名前で見分ける。
/// ここに足す前に、そのファイルシステムを一時フォルダにして、このクレートの全テストを回す。
#[cfg(target_os = "linux")]
pub(crate) fn check_filesystem(handle: &File) -> Result<()> {
    use rustix::fs::{AtFlags, StatxFlags};

    let stat = rustix::fs::statx(handle, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)
        .map_err(from_errno)?;
    if stat.stx_mask & StatxFlags::MNT_ID.bits() == 0 {
        return Err(Error::Unsupported);
    }
    let mounts = std::fs::read("/proc/self/mountinfo").map_err(|e| from_io(&e))?;
    match filesystem_name(&String::from_utf8_lossy(&mounts), stat.stx_mnt_id) {
        Some("ext4" | "tmpfs") => Ok(()),
        _ => Err(Error::InvalidRoot),
    }
}

/// `/proc/self/mountinfo` から、マウントの番号に当たるファイルシステムの名前を取る。
///
/// 1 行は「番号 親 … 任意の数の欄 - 名前 …」。パスの空白は `\040` と書かれるので、` - ` は区切りにしか出ない。
#[cfg(target_os = "linux")]
fn filesystem_name(mountinfo: &str, mount: u64) -> Option<&str> {
    let line = mountinfo
        .lines()
        .find(|line| line.split(' ').next().and_then(|id| id.parse().ok()) == Some(mount))?;
    line.split_once(" - ")?.1.split(' ').next()
}

#[cfg(target_os = "macos")]
pub(crate) fn check_filesystem(handle: &File) -> Result<()> {
    let stat = rustix::fs::fstatfs(handle).map_err(from_errno)?;
    let name = stat.f_fstypename.map(i8::cast_unsigned);
    if name.starts_with(b"apfs\0") {
        Ok(())
    } else {
        Err(Error::InvalidRoot)
    }
}

pub(crate) fn probe(dir: &File, name: &str) -> Result<Facts> {
    let stat = stat_at(dir, name).map_err(from_errno)?;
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
    open_beneath(dir, name, flags)
        .map(File::from)
        .map_err(from_errno)
}

/// `dir` の直下の `name` を開く。マウントポイントは、**越える前に** `XDEV` で断る。
///
/// 越えてから調べると、応答しないネットワークのマウントで、待たされ続けることがある。
/// 同じボリュームの bind mount も、ここで断れる。
#[cfg(target_os = "linux")]
fn open_beneath<P: rustix::path::Arg + Copy>(
    dir: &File,
    name: P,
    flags: OFlags,
) -> rustix::io::Result<OwnedFd> {
    use rustix::fs::ResolveFlags;

    // `openat2` の無い 5.6 より前のカーネルでは、越えずに調べる方法が無いので、使えない（`NOSYS`）。
    let resolve = ResolveFlags::NO_XDEV | ResolveFlags::NO_MAGICLINKS;
    rustix::fs::openat2(dir, name, flags, Mode::empty(), resolve)
}

/// macOS には、マウントを越える前に断る指定が無い。別のボリュームかは、開いた後の番号で見分ける。
/// 応答しないと待たされ続けるマウントは、先に `refuse_blocking_mounts` で断っている。
#[cfg(not(target_os = "linux"))]
fn open_beneath<P: rustix::path::Arg + Copy>(
    dir: &File,
    name: P,
    flags: OFlags,
) -> rustix::io::Result<OwnedFd> {
    rustix::fs::openat(dir, name, flags, Mode::empty())
}

/// `dir` の直下の `name` を、中身を開かず、リンクをたどらずに調べる。
#[cfg(target_os = "linux")]
fn stat_at<P: rustix::path::Arg + Copy>(dir: &File, name: P) -> rustix::io::Result<Stat> {
    // PATH は中身を開かないので、パイプで待たされず、読む権限も要らない。
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    rustix::fs::fstat(open_beneath(dir, name, flags)?)
}

#[cfg(not(target_os = "linux"))]
fn stat_at<P: rustix::path::Arg + Copy>(dir: &File, name: P) -> rustix::io::Result<Stat> {
    rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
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
            let mut unknown = Class::Other;
            let facts = match stat_at(&self.dir, raw_name) {
                Ok(stat) => Some(facts_of(&stat)),
                Err(Errno::XDEV) => {
                    unknown = Class::Mount;
                    None
                }
                // 一覧の途中で消えた。
                Err(Errno::NOENT) => continue,
                // 権限が無い、応答しないマウントポイント、など。1 件のために一覧全体を失敗にせず、
                // 名前だけを「見分けられない種類」として出す。
                Err(_) => None,
            };
            let name = raw_name.to_string_lossy();
            let name_is_lossy = raw_name.to_str().is_err();
            return Ok(Some(RawEntry {
                class: facts.map_or(unknown, |f| f.class),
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
        changed: i128::from(stat.st_ctime) * 1_000_000_000 + i128::from(stat.st_ctime_nsec),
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
        Errno::XDEV => Error::Outside(OutsideReason::OtherVolume),
        // macOS の TCC（フォルダへのアクセス許可）による拒否は PERM。
        Errno::ACCESS | Errno::PERM => Error::PermissionDenied,
        Errno::BUSY | Errno::TXTBSY | Errno::AGAIN => Error::InUse,
        // 未取得の中身を取りに行かない設定のプロセスが読んだとき（macOS）。
        #[cfg(target_os = "macos")]
        Errno::DEADLK => Error::NotDownloaded,
        Errno::NAMETOOLONG => Error::InvalidPath(InvalidPath::TooLong),
        // ソケット・相手のいないデバイスを開いた。
        // NOSYS は、この部品に要る機能の無いカーネル。
        Errno::NXIO | Errno::OPNOTSUPP | Errno::NOSYS => Error::Unsupported,
        other => Error::Io {
            kind: other.kind(),
            code: Some(other.raw_os_error()),
        },
    }
}

pub(crate) fn from_io(error: &io::Error) -> Error {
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
            (Errno::XDEV, Error::Outside(OutsideReason::OtherVolume)),
            (Errno::ACCESS, Error::PermissionDenied),
            (Errno::PERM, Error::PermissionDenied),
            (Errno::BUSY, Error::InUse),
            (Errno::NXIO, Error::Unsupported),
            (Errno::NAMETOOLONG, Error::InvalidPath(InvalidPath::TooLong)),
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

    #[test]
    fn デバイスは扱わない種類になる() {
        let null = File::open("/dev/null").expect("/dev/null");
        assert_eq!(facts(&null).expect("調べる").class, Class::Other);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ext2_と_ext3_は_ext4_と見分けて断る() {
        let mountinfo = "\
28 1 254:0 / / rw,relatime - ext4 /dev/vda rw
30 28 7:0 / /mnt/a\\040-\\040b rw master:1 shared:2 - ext2 /dev/loop0 rw
31 28 7:1 / /mnt/c rw - ext3 /dev/loop1 rw
310 28 0:5 / /dev/shm rw - tmpfs tmpfs rw";
        for (mount, want) in [
            (28, Some("ext4")),
            (30, Some("ext2")),
            (31, Some("ext3")),
            (310, Some("tmpfs")),
            (3, None),
        ] {
            assert_eq!(filesystem_name(mountinfo, mount), want, "{mount}");
        }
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
