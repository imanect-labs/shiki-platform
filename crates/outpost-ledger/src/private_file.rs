//! 本人だけが読み書きできるファイルを作る。

use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(windows)]
mod windows;

/// 新しく作る。既にあれば失敗する。
#[cfg(unix)]
pub(crate) fn create_new(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// 新しく作る。既にあれば失敗する。フォルダの権限は継がない。
#[cfg(windows)]
pub(crate) fn create_new(path: &Path) -> io::Result<File> {
    windows::create_new(path)
}
