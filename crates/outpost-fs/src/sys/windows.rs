//! Windows。`NtCreateFile` で、親のハンドルを起点に 1 段ずつ開く。
//!
//! 名前は Win32 のパスの変換（末尾のピリオドを落とす、`CON` をデバイスにする、260 文字の制限など）を通らない。

mod ffi;

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::offset_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::{Duration, SystemTime};

use windows_sys::Wdk::Storage::FileSystem::FILE_NON_DIRECTORY_FILE;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_CLOUD_FILE_IN_USE, ERROR_DELETE_PENDING, ERROR_DIRECTORY,
    ERROR_FILE_NOT_FOUND, ERROR_FILE_OFFLINE, ERROR_HANDLE_EOF, ERROR_INVALID_NAME,
    ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION,
    NTSTATUS, STATUS_CLOUD_FILE_IN_USE, STATUS_DELETE_PENDING, STATUS_FILE_DELETED,
    STATUS_FILE_IS_A_DIRECTORY, STATUS_FILE_IS_OFFLINE, STATUS_NAME_TOO_LONG,
    STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_INVALID, STATUS_OPLOCK_BREAK_IN_PROGRESS,
    STATUS_REPARSE_POINT_ENCOUNTERED,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_ID_INFO,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_STANDARD_INFO, SYNCHRONIZE,
};
use windows_sys::Win32::System::SystemServices::{
    IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD_MASK, IO_REPARSE_TAG_MOUNT_POINT,
};

use super::RawEntry;
use crate::error::{Error, InvalidPath, Result};
use crate::policy::{Class, Facts, FileId};

/// UNC・デバイスパスを除く。割り当てたネットワークドライブ（`Z:`）は、ここでは見分けない。
pub(crate) fn is_local_disk(prefix: Prefix<'_>) -> bool {
    matches!(prefix, Prefix::Disk(_) | Prefix::VerbatimDisk(_))
}

pub(crate) fn open_root(path: &Path) -> Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | SYNCHRONIZE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        // BACKUP_SEMANTICS は、フォルダを開くのに要る指定。
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| from_io(&e))
}

pub(crate) fn real_path(path: &Path) -> Result<PathBuf> {
    let real = path.canonicalize().map_err(|e| from_io(&e))?;
    // 割り当てたネットワークドライブ（`Z:`）は、ここで UNC のパスになる。
    match real.components().next() {
        Some(Component::Prefix(prefix)) if is_local_disk(prefix.kind()) => Ok(real),
        _ => Err(Error::InvalidRoot),
    }
}

/// ここに足す前に、そのファイルシステムを一時フォルダにして、このクレートの全テストを回す。
pub(crate) fn check_filesystem(handle: &File) -> Result<()> {
    let name = ffi::filesystem_name(handle).map_err(|e| from_io(&e))?;
    if name == "NTFS" {
        Ok(())
    } else {
        Err(Error::InvalidRoot)
    }
}

/// 許可したフォルダの 1 つ上と、許可したフォルダの名前。それより上のフォルダは、許可したフォルダのハンドルを
/// 開いている間、OS が移動を断る。
pub(crate) fn steps_to(real: &Path) -> (PathBuf, Vec<OsString>) {
    match (real.parent(), real.file_name()) {
        (Some(parent), Some(name)) => (parent.to_path_buf(), vec![name.to_owned()]),
        _ => (real.to_path_buf(), Vec::new()),
    }
}

/// リンクを解いたパス（`real_path` が返す `\\?\C:\…` の形）を、属性を見るためだけに開く。
///
/// `open_root` と違い、BACKUP_SEMANTICS を付けない。付けると、バックアップの特権が有効なプロセス（管理者が
/// Git Bash から起こしたものなど）が DACL を素通りし、「開けるのに、ほかの環境では使えない」を見逃す。
pub(crate) fn open_top(path: &Path) -> Result<File> {
    ffi::open_at(None, &nt_path(path)?, 0, 0).map_err(from_status)
}

pub(crate) fn open_step(parent: &File, name: &OsStr) -> Result<File> {
    let name: Vec<u16> = name.encode_wide().collect();
    ffi::open_at(Some(parent), &name, 0, 0).map_err(from_status)
}

/// `\\?\C:\a` → `\??\C:\a`（NT の絶対パス）。
fn nt_path(path: &Path) -> Result<Vec<u16>> {
    const WIN32: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    const NT: [u16; 4] = [b'\\' as u16, b'?' as u16, b'?' as u16, b'\\' as u16];
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let rest = wide.strip_prefix(&WIN32).ok_or(Error::InvalidRoot)?;
    Ok([&NT, rest].concat())
}

pub(crate) fn probe(dir: &File, name: &str) -> Result<Facts> {
    // 属性だけを見る開き方は、排他で開かれていても断られず、oplock も破らない。
    facts(&open_at(dir, name, 0, 0)?)
}

pub(crate) fn open_dir(dir: &File, name: &str) -> Result<File> {
    // フォルダかどうかは、呼ぶ側が開いたハンドルで確かめる。FILE_DIRECTORY_FILE は FILE_OPEN_NO_RECALL と
    // 一緒に指定できない（ERROR_INVALID_PARAMETER になる）。ダウンロードを始めない方を優先する。
    open_at(dir, name, 0, 0)
}

pub(crate) fn open_list(dir: &File, name: Option<&str>) -> Result<File> {
    open_at(dir, name.unwrap_or(""), FILE_LIST_DIRECTORY, 0)
}

pub(crate) fn open_file(dir: &File, name: &str) -> Result<File> {
    open_at(dir, name, FILE_READ_DATA, FILE_NON_DIRECTORY_FILE)
}

fn open_at(dir: &File, name: &str, access: u32, options: u32) -> Result<File> {
    let name: Vec<u16> = name.encode_utf16().collect();
    ffi::open_at(Some(dir), &name, access, options).map_err(from_status)
}

pub(crate) fn facts(handle: &File) -> Result<Facts> {
    let tag: FILE_ATTRIBUTE_TAG_INFO = query(handle)?;
    let standard: FILE_STANDARD_INFO = query(handle)?;
    let basic: FILE_BASIC_INFO = query(handle)?;
    let id: FILE_ID_INFO = query(handle)?;
    if standard.DeletePending {
        return Err(Error::NotFound);
    }
    Ok(Facts {
        class: class_of(tag.FileAttributes, tag.ReparseTag),
        id: FileId {
            volume: id.VolumeSerialNumber,
            file: u128::from_le_bytes(id.FileId.Identifier),
        },
        links: u64::from(standard.NumberOfLinks),
        size: u64::try_from(standard.EndOfFile).unwrap_or(0),
        modified: from_filetime(basic.LastWriteTime),
        changed: (i128::from(basic.ChangeTime) - i128::from(UNIX_EPOCH_TICKS)) * 100,
        not_downloaded: is_not_downloaded(tag.FileAttributes),
    })
}

fn query<T: ffi::Info>(handle: &File) -> Result<T> {
    ffi::query(handle).map_err(|e| {
        // ファイル ID などを返せないファイルシステム（FAT など）。同じ実体かを確かめられないので扱わない。
        if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            Error::Unsupported
        } else {
            from_io(&e)
        }
    })
}

pub(crate) fn read_at(handle: &File, buf: &mut [u8], offset: u64) -> Result<usize> {
    match handle.seek_read(buf, offset) {
        Err(e) if e.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) => Ok(0),
        other => other.map_err(|e| from_io(&e)),
    }
}

fn class_of(attributes: u32, reparse_tag: u32) -> Class {
    /// 「別の名前の代理」を表すビット。シンボリックリンク、ジャンクション、WSL のリンクなどに立つ。
    const NAME_SURROGATE: u32 = 0x2000_0000;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        if reparse_tag & NAME_SURROGATE != 0 || reparse_tag == IO_REPARSE_TAG_MOUNT_POINT {
            return Class::Link;
        }
        // OneDrive など。中身が手元にあるかは、属性（is_not_downloaded）で見る。
        if reparse_tag & !IO_REPARSE_TAG_CLOUD_MASK != IO_REPARSE_TAG_CLOUD {
            return Class::Other;
        }
    }
    if attributes & FILE_ATTRIBUTE_DEVICE != 0 {
        Class::Other
    } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        Class::Dir
    } else {
        Class::File
    }
}

fn is_not_downloaded(attributes: u32) -> bool {
    attributes
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}

/// 1601 年から 1970 年まで（100 ナノ秒単位）。
const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;

/// 1601 年からの 100 ナノ秒単位の時刻。
fn from_filetime(ticks: i64) -> Option<SystemTime> {
    let ticks = u64::try_from(ticks.checked_sub(UNIX_EPOCH_TICKS)?).ok()?;
    let nanos = u32::try_from(ticks % 10_000_000 * 100).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::new(ticks / 10_000_000, nanos))
}

pub(crate) struct DirReader {
    dir: File,
    buf: Box<ffi::DirBuf>,
    started: bool,
    /// 次の 1 件の位置。`None` なら、OS から続きを受け取る。
    next: Option<usize>,
}

impl DirReader {
    // ほかの OS と形をそろえるため Result を返す。
    #[allow(clippy::unnecessary_wraps)]
    pub(crate) fn new(dir: File) -> Result<Self> {
        Ok(Self {
            dir,
            buf: Box::new(ffi::DirBuf([0; 16 * 1024])),
            started: false,
            next: None,
        })
    }

    pub(crate) fn next_entry(&mut self) -> Result<Option<RawEntry>> {
        loop {
            let at = if let Some(at) = self.next {
                at
            } else {
                let more = ffi::read_dir(&self.dir, &mut self.buf, !self.started)
                    .map_err(|e| from_io(&e))?;
                self.started = true;
                if !more {
                    return Ok(None);
                }
                0
            };
            let record = self.buf.0.get(at..).unwrap_or_default();
            let (raw, step) = parse_record(record).ok_or(Error::Io {
                kind: io::ErrorKind::InvalidData,
                code: None,
            })?;
            self.next = (step != 0).then_some(at + step);
            if let Some(raw) = raw {
                return Ok(Some(raw));
            }
        }
    }
}

/// `FILE_FULL_DIR_INFO` を 1 件読む。次の件までの距離（0 は最後）も返す。`.` と `..` は `None`。
fn parse_record(record: &[u8]) -> Option<(Option<RawEntry>, usize)> {
    fn field<const N: usize>(record: &[u8], at: usize) -> Option<[u8; N]> {
        record.get(at..at + N)?.try_into().ok()
    }
    let u32_at = |at| field(record, at).map(u32::from_le_bytes);
    let i64_at = |at| field(record, at).map(i64::from_le_bytes);

    let step = u32_at(offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset))? as usize;
    let attributes = u32_at(offset_of!(FILE_FULL_DIR_INFO, FileAttributes))?;
    // リンクなどでは、この欄に reparse tag が入る。
    let reparse_tag = u32_at(offset_of!(FILE_FULL_DIR_INFO, EaSize))?;
    let size = i64_at(offset_of!(FILE_FULL_DIR_INFO, EndOfFile))?;
    let modified = i64_at(offset_of!(FILE_FULL_DIR_INFO, LastWriteTime))?;
    let name_len = u32_at(offset_of!(FILE_FULL_DIR_INFO, FileNameLength))? as usize;
    let name_at = offset_of!(FILE_FULL_DIR_INFO, FileName);
    let name: Vec<u16> = record
        .get(name_at..name_at.checked_add(name_len)?)?
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let (name, name_is_lossy) = match String::from_utf16(&name) {
        Ok(name) => (name, false),
        Err(_) => (String::from_utf16_lossy(&name), true),
    };
    if name == "." || name == ".." {
        return Some((None, step));
    }
    let raw = RawEntry {
        name,
        name_is_lossy,
        class: class_of(attributes, reparse_tag),
        not_downloaded: is_not_downloaded(attributes),
        // 別のボリュームのマウントポイントは、リンクとして出る。
        volume: None,
        size: u64::try_from(size).unwrap_or(0),
        modified: from_filetime(modified),
    };
    Some((Some(raw), step))
}

fn from_status(status: NTSTATUS) -> Error {
    match status {
        STATUS_OPLOCK_BREAK_IN_PROGRESS | STATUS_CLOUD_FILE_IN_USE => Error::InUse,
        // 削除の途中。Win32 のエラーに直すと「権限なし」と区別できなくなる。
        STATUS_DELETE_PENDING | STATUS_FILE_DELETED => Error::NotFound,
        STATUS_FILE_IS_A_DIRECTORY => Error::NotAFile,
        STATUS_NOT_A_DIRECTORY => Error::NotADirectory,
        STATUS_REPARSE_POINT_ENCOUNTERED => Error::Link,
        STATUS_NAME_TOO_LONG => Error::InvalidPath(InvalidPath::TooLong),
        STATUS_OBJECT_NAME_INVALID => Error::InvalidPath(InvalidPath::Character),
        STATUS_FILE_IS_OFFLINE => Error::NotDownloaded,
        // Cloud Files（OneDrive など）のエラーの範囲（STATUS_CLOUD_FILE_*）。
        other if other.cast_unsigned() & 0xFFFF_FF00 == 0xC000_CF00 => Error::NotDownloaded,
        other => from_win32(ffi::win32_code(other)),
    }
}

pub(crate) fn from_io(error: &io::Error) -> Error {
    match error.raw_os_error() {
        Some(code) => from_win32(code.cast_unsigned()),
        None => Error::Io {
            kind: error.kind(),
            code: None,
        },
    }
}

fn from_win32(code: u32) -> Error {
    match code {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_DELETE_PENDING => Error::NotFound,
        ERROR_ACCESS_DENIED => Error::PermissionDenied,
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_CLOUD_FILE_IN_USE => Error::InUse,
        ERROR_DIRECTORY => Error::NotADirectory,
        ERROR_INVALID_NAME => Error::InvalidPath(InvalidPath::Character),
        // Cloud Files のエラー（ERROR_CLOUD_FILE_*）は、この範囲に並ぶ。
        ERROR_FILE_OFFLINE | 358 | 362..=366 | 374..=398 | 404 | 426 | 434 | 475 => {
            Error::NotDownloaded
        }
        other => Error::Io {
            kind: io::Error::from_raw_os_error(other as i32).kind(),
            code: Some(other as i32),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{
        STATUS_ACCESS_DENIED, STATUS_CLOUD_FILE_PROVIDER_NOT_RUNNING, STATUS_OBJECT_NAME_NOT_FOUND,
        STATUS_OBJECT_PATH_NOT_FOUND, STATUS_SHARING_VIOLATION,
    };
    use windows_sys::Win32::System::SystemServices::{
        IO_REPARSE_TAG_CLOUD_F, IO_REPARSE_TAG_DEDUP, IO_REPARSE_TAG_SYMLINK,
    };

    #[test]
    fn 見分けられない_reparse_tag_は断る() {
        let reparse = FILE_ATTRIBUTE_REPARSE_POINT;
        assert_eq!(class_of(reparse, IO_REPARSE_TAG_SYMLINK), Class::Link);
        assert_eq!(class_of(reparse, IO_REPARSE_TAG_MOUNT_POINT), Class::Link);
        assert_eq!(class_of(reparse, IO_REPARSE_TAG_DEDUP), Class::Other);
        assert_eq!(class_of(reparse, 0x0000_1234), Class::Other);
        assert_eq!(class_of(reparse, IO_REPARSE_TAG_CLOUD), Class::File);
        assert_eq!(
            class_of(reparse | FILE_ATTRIBUTE_DIRECTORY, IO_REPARSE_TAG_CLOUD_F),
            Class::Dir
        );
        assert_eq!(class_of(FILE_ATTRIBUTE_DEVICE, 0), Class::Other);
    }

    #[test]
    fn os_のエラーを理由に分ける() {
        for (status, want) in [
            (STATUS_OBJECT_NAME_NOT_FOUND, Error::NotFound),
            (STATUS_OBJECT_PATH_NOT_FOUND, Error::NotFound),
            (STATUS_DELETE_PENDING, Error::NotFound),
            (STATUS_ACCESS_DENIED, Error::PermissionDenied),
            (STATUS_SHARING_VIOLATION, Error::InUse),
            (STATUS_NOT_A_DIRECTORY, Error::NotADirectory),
            (STATUS_FILE_IS_OFFLINE, Error::NotDownloaded),
            (STATUS_CLOUD_FILE_PROVIDER_NOT_RUNNING, Error::NotDownloaded),
        ] {
            assert_eq!(from_status(status), want, "{status:#x}");
        }
    }

    #[test]
    fn nt_の絶対パスに直す() {
        let wide = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        assert_eq!(
            nt_path(Path::new(r"\\?\C:\資料\a")),
            Ok(wide(r"\??\C:\資料\a"))
        );
        assert_eq!(nt_path(Path::new(r"\\?\C:\")), Ok(wide(r"\??\C:\")));
        assert_eq!(nt_path(Path::new(r"C:\a")), Err(Error::InvalidRoot));
    }

    #[test]
    fn 壊れた一覧は読まない() {
        assert!(parse_record(&[]).is_none());
        let mut record = [0_u8; 80];
        record[offset_of!(FILE_FULL_DIR_INFO, FileNameLength)] = 255;
        assert!(parse_record(&record).is_none());
    }
}
