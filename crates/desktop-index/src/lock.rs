//! ファイルのロック。

use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;

/// 持っている間、ほかから取れないロック。プロセスが落ちれば OS が放す。
///
/// 捨てるときに明示的に外す。ファイルを閉じるだけだと、アプリの別のスレッドが子プロセスを起動する一瞬、子に
/// 引き継がれたファイルがロックを持ち続け、閉じた直後に開くと「使用中」になる。
pub(crate) struct FileLock(File);

impl FileLock {
    fn file(path: &Path) -> io::Result<File> {
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
    }

    /// 待たずに取る。ほかが持っていれば `None`。
    pub(crate) fn try_acquire(path: &Path) -> io::Result<Option<Self>> {
        let file = Self::file(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    /// 取れるまで待つ。
    pub(crate) fn acquire(path: &Path) -> io::Result<Self> {
        let file = Self::file(path)?;
        file.lock()?;
        Ok(Self(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // 失敗しても、ファイルを閉じれば外れる。
        drop(self.0.unlock());
    }
}
