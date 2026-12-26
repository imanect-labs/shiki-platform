//! macOS の、スレッドごとの I/O の方針。**macOS で `unsafe` を許すのは、このファイルだけ。**
#![allow(unsafe_code)]

use std::io;
use std::marker::PhantomData;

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

#[cfg(test)]
mod tests {
    use super::*;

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
