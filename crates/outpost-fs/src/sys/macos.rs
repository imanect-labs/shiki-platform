//! macOS の、スレッドごとの I/O の方針と、マウントの一覧。**macOS で `unsafe` を許すのは、このファイルだけ。**
#![allow(unsafe_code)]

use std::ffi::{CStr, OsStr};
use std::io;
use std::marker::PhantomData;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;

use crate::error::{Error, Result};

// <sys/resource.h> の値。libc クレートには無い。
const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: i32 = 3;
const IOPOL_SCOPE_THREAD: i32 = 1;
const IOPOL_MATERIALIZE_DATALESS_FILES_OFF: i32 = 1;

extern "C" {
    fn getiopolicy_np(iotype: i32, scope: i32) -> i32;
    fn setiopolicy_np(iotype: i32, scope: i32, policy: i32) -> i32;
}

fn get() -> Result<i32> {
    // SAFETY: 整数を渡すだけで、ポインタを受け取らない。
    let policy = unsafe {
        getiopolicy_np(
            IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
            IOPOL_SCOPE_THREAD,
        )
    };
    if policy < 0 {
        Err(last_error())
    } else {
        Ok(policy)
    }
}

fn set(policy: i32) -> Result<()> {
    // SAFETY: 整数を渡すだけで、ポインタを受け取らない。
    let result = unsafe {
        setiopolicy_np(
            IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
            IOPOL_SCOPE_THREAD,
            policy,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(last_error())
    }
}

fn last_error() -> Error {
    let error = io::Error::last_os_error();
    Error::Io {
        kind: error.kind(),
        code: error.raw_os_error(),
    }
}

/// 生きている間、このスレッドの I/O が、未取得の中身（iCloud Drive など）を取りに行かないようにする。
///
/// 未取得かを調べた後で中身が外されても、ダウンロードは始まらず、`EDEADLK`（[`Error::NotDownloaded`]）になる。
/// 設定はスレッドごとなので、別のスレッドへ渡せない形にする。
pub(crate) struct NoDownload {
    before: i32,
    _not_send: PhantomData<*const ()>,
}

impl NoDownload {
    pub(crate) fn new() -> Result<Self> {
        let before = get()?;
        set(IOPOL_MATERIALIZE_DATALESS_FILES_OFF)?;
        Ok(Self {
            before,
            _not_send: PhantomData,
        })
    }
}

impl Drop for NoDownload {
    fn drop(&mut self) {
        // 戻せなければ「取りに行かない」ままになる。安全側なので、失敗は無視する。
        set(self.before).ok();
    }
}

struct Mount {
    path: PathBuf,
    /// この端末の中のボリューム。ネットワークのマウントや、利用者のプログラムが実装するものには付かない。
    is_local: bool,
}

/// 今のマウントの一覧。`MNT_NOWAIT` なので、応答しないマウントがあっても待たされない。
fn mounts() -> Result<Vec<Mount>> {
    // SAFETY: 領域を渡さないときは、件数を返すだけ。
    let count = unsafe { libc::getfsstat(ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    // 件数を聞いてから増えることがあるので、余分に取る。
    let room = usize::try_from(count).map_err(|_| last_error())? + 16;
    let mut buf: Vec<libc::statfs> = Vec::with_capacity(room);
    let bytes = i32::try_from(room * size_of::<libc::statfs>()).map_err(|_| Error::Unsupported)?;
    // SAFETY: `buf` は `bytes` バイトの書き込める領域。
    let filled = unsafe { libc::getfsstat(buf.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    let filled = usize::try_from(filled).map_err(|_| last_error())?;
    if filled >= room {
        // 入り切らなかったかもしれない。見落とさないように断る。
        return Err(Error::Unsupported);
    }
    // SAFETY: OS が先頭から `filled` 件を書いた。
    unsafe { buf.set_len(filled) };
    Ok(buf
        .iter()
        .map(|entry| {
            // SAFETY: OS は、名前を NUL で終わらせて書く。
            let path = unsafe { CStr::from_ptr(entry.f_mntonname.as_ptr()) };
            Mount {
                path: PathBuf::from(OsStr::from_bytes(path.to_bytes())),
                is_local: entry.f_flags & libc::MNT_LOCAL.cast_unsigned() != 0,
            }
        })
        .collect())
}

/// `real`（許可したフォルダ）の中に、応答しないと待たされ続けるマウントがあれば、フォルダごと断る。
///
/// macOS には、マウントを越える前に断る指定が無い。名前を調べるだけで待たされるので、触る前に一覧で見分ける。
pub(crate) fn refuse_blocking_mounts(real: &Path) -> Result<()> {
    if mounts()?.iter().any(|mount| may_block(real, mount)) {
        Err(Error::InvalidRoot)
    } else {
        Ok(())
    }
}

fn may_block(real: &Path, mount: &Mount) -> bool {
    // 大文字と小文字を区別しないボリュームがあるので、断りすぎる側に倒して比べる。
    let folded = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    let (real, path) = (folded(real), folded(&mount.path));
    !mount.is_local && path != real && path.starts_with(&real)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 中にあるネットワークのマウントだけを断る() {
        let real = Path::new("/Users/me/Work");
        for (path, is_local, want) in [
            ("/Users/me/Work/nas", false, true),
            ("/users/ME/work/deep/nas", false, true),
            ("/Users/me/Work/usb", true, false),
            ("/Users/me/Workspace/nas", false, false),
            ("/Volumes/nas", false, false),
            ("/Users/me/Work", false, false),
        ] {
            let mount = Mount {
                path: path.into(),
                is_local,
            };
            assert_eq!(may_block(real, &mount), want, "{path}");
        }
    }

    #[test]
    fn マウントの一覧を読める() {
        let mounts = mounts().expect("一覧");
        assert!(mounts
            .iter()
            .any(|m| m.path == Path::new("/") && m.is_local));
    }

    const ON: i32 = 2;

    #[test]
    fn 呼び出し元が許していても取りに行かず終わったら元に戻す() {
        set(ON).expect("ON");
        {
            let _outer = NoDownload::new().expect("OFF");
            assert_eq!(get(), Ok(IOPOL_MATERIALIZE_DATALESS_FILES_OFF));
            drop(NoDownload::new().expect("入れ子"));
            assert_eq!(get(), Ok(IOPOL_MATERIALIZE_DATALESS_FILES_OFF));
        }
        assert_eq!(get(), Ok(ON));
    }
}
