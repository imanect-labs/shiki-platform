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

/// 今のマウントの一覧。`MNT_NOWAIT` なので、応答しないマウントがあっても待たされない。
fn mounts() -> Result<Vec<PathBuf>> {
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
            PathBuf::from(OsStr::from_bytes(path.to_bytes()))
        })
        .collect())
}

/// `real`（許可したフォルダ）の中に、別のマウントが 1 つでもあれば、フォルダごと断る。
///
/// macOS には、マウントを越える前に断る指定が無い。応答しないマウントは名前を調べるだけで待たされるので、
/// 触る前に一覧で見分ける。ネットワークの上にあるかは見ない。利用者のプログラムが実装するもの（macFUSE など）は、
/// ローカルを名乗れるため。
pub(crate) fn refuse_blocking_mounts(real: &Path) -> Result<()> {
    if mounts()?.iter().any(|mount| may_contain(real, mount)) {
        Err(Error::InvalidRoot)
    } else {
        Ok(())
    }
}

/// `mount` が `real` の中（`real` そのものは含まない）にあるかもしれないか。言い切れないときは「ある」とする。
fn may_contain(real: &Path, mount: &Path) -> bool {
    let inside = |real: &[String], mount: &[String]| {
        mount.len() > real.len() && real.iter().zip(mount).all(|(a, b)| may_be_same(a, b))
    };
    let (reals, mounts) = (spellings(real), spellings(mount));
    reals
        .iter()
        .any(|real| mounts.iter().any(|mount| inside(real, mount)))
}

/// 同じ場所を指しうる書き方を、要素に分けて返す。`/Users` の実体は `/System/Volumes/Data/Users` にあるので、
/// 書かれたままのものと、`/System/Volumes/Data` を最上位とみなしたものの 2 通りがある。
fn spellings(path: &Path) -> Vec<Vec<String>> {
    let parts: Vec<String> = path
        .to_string_lossy()
        .to_lowercase()
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    let mut out = vec![parts.clone()];
    if parts.starts_with(&["system", "volumes", "data"].map(str::to_owned)) {
        out.push(parts[3..].to_vec());
    }
    out
}

/// ASCII でない文字を含む名前は、別の書き方の同じ名前かもしれない（NFC と NFD、`K` と U+212A など）。
/// どちらかに含まれていれば、同じとみなす。
fn may_be_same(a: &str, b: &str) -> bool {
    a == b || !a.is_ascii() || !b.is_ascii()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 中にあるかもしれないマウントを断る() {
        for (real, mount, want) in [
            ("/Users/me/Work", "/Users/me/Work/nas", true),
            ("/Users/me/Work", "/users/ME/work/deep/nas", true),
            (
                "/Users/me/Work",
                "/System/Volumes/Data/Users/me/Work/nas",
                true,
            ),
            ("/System/Volumes/Data/Users/me", "/Users/me/nas", true),
            // 「ガ」の NFC と NFD。
            ("/Users/me/\u{30ac}", "/Users/me/\u{30ab}\u{3099}/nas", true),
            ("/", "/Volumes/usb", true),
            ("/Users/me/Work", "/Users/me/Workspace/nas", false),
            ("/Users/me/Work", "/Volumes/nas", false),
            ("/Users/me/Work", "/", false),
            ("/Volumes/usb", "/Volumes/usb", false),
            // 最上位そのもの・その上を許可したとき。
            ("/System/Volumes/Data", "/System/Volumes/Data/nas", true),
            ("/System/Volumes/Data", "/Users/me/nas", true),
            ("/System/Volumes/Data", "/Volumes/usb", true),
            ("/System/Volumes", "/System/Volumes/Data", true),
            // `;` と U+037E は、正規化すると同じ名前になる。
            ("/Users/me/a;b", "/Users/me/a\u{37e}b/nas", true),
            ("/Users/me/a\u{37e}b", "/Users/me/a;b/nas", true),
            // 言い切れないので断る。
            ("/Users/me/資料", "/Users/me/other/nas", true),
            ("/Users/me/資料", "/Volumes/nas/share/a", false),
            // ふつうの一時フォルダは、いつもある最上位のマウントに巻き込まれない。
            ("/private/var/folders/a", "/System/Volumes/Data", false),
            ("/private/var/folders/a", "/System/Volumes/VM", false),
        ] {
            assert_eq!(
                may_contain(Path::new(real), Path::new(mount)),
                want,
                "{real} {mount}"
            );
        }
    }

    #[test]
    fn マウントの一覧を読める() {
        let mounts = mounts().expect("一覧");
        assert!(mounts.iter().any(|mount| mount == Path::new("/")));
        // 最上位には、必ずほかのボリュームがある。
        assert_eq!(
            refuse_blocking_mounts(Path::new("/")),
            Err(Error::InvalidRoot)
        );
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
