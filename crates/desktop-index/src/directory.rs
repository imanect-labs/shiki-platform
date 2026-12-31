//! Tantivy に渡すディレクトリ。エラーから絶対パスを取り除く。
//!
//! Tantivy は、裏のマージなどの失敗を自分でログに出す。標準の `MmapDirectory` のエラーには絶対パス（利用者の名前を
//! 含む）が入るので、Tantivy に渡る前に、索引の中での名前と失敗の種類だけにする。

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tantivy::directory::error::{
    DeleteError, LockError, OpenDirectoryError, OpenReadError, OpenWriteError,
};
use tantivy::directory::{
    Directory, DirectoryLock, FileHandle, Lock, MmapDirectory, WatchCallback, WatchHandle, WritePtr,
};

use crate::lock::FileLock;

/// 今の索引がどの区分からなるかを書いたファイル（Tantivy の決まり）。
pub(crate) const META_FILE: &str = "meta.json";

#[derive(Clone)]
pub(crate) struct PrivateDirectory(MmapDirectory, PathBuf);

impl PrivateDirectory {
    pub(crate) fn open(dir: &Path) -> Result<Self, OpenDirectoryError> {
        MmapDirectory::open(dir).map(|d| Self(d, dir.to_owned()))
    }
}

// 標準の Debug はディレクトリのパスを出す。
impl fmt::Debug for PrivateDirectory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrivateDirectory")
    }
}

/// 種類だけを残す（一時ファイルのエラー文には、絶対パスが入る）。
fn kind_only(e: &io::Error) -> io::Error {
    e.kind().into()
}

fn read_error(path: &Path) -> impl FnOnce(OpenReadError) -> OpenReadError + '_ {
    move |e| match e {
        OpenReadError::FileDoesNotExist(_) => OpenReadError::FileDoesNotExist(path.to_owned()),
        OpenReadError::IoError { io_error, .. } => {
            OpenReadError::wrap_io_error(kind_only(&io_error), path.to_owned())
        }
        other @ OpenReadError::IncompatibleIndex(_) => other,
    }
}

impl Directory for PrivateDirectory {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        self.0.get_file_handle(path).map_err(read_error(path))
    }

    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        self.0.delete(path).map_err(|e| match e {
            DeleteError::FileDoesNotExist(_) => DeleteError::FileDoesNotExist(path.to_owned()),
            DeleteError::IoError { io_error, .. } => DeleteError::IoError {
                io_error: Arc::new(kind_only(&io_error)),
                filepath: path.to_owned(),
            },
        })
    }

    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.0.exists(path).map_err(read_error(path))
    }

    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        self.0.open_write(path).map_err(|e| match e {
            OpenWriteError::FileAlreadyExists(_) => {
                OpenWriteError::FileAlreadyExists(path.to_owned())
            }
            OpenWriteError::IoError { io_error, .. } => {
                OpenWriteError::wrap_io_error(kind_only(&io_error), path.to_owned())
            }
        })
    }

    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        self.0.atomic_read(path).map_err(read_error(path))
    }

    fn atomic_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.0.atomic_write(path, data).map_err(|e| kind_only(&e))?;
        // Tantivy は、置き換えた後のディレクトリを同期しないまま、確定の成功を返し、古いファイルを消し始める。直後に
        // 電源が落ちると、確定したはずの内容が前の版に戻る。索引の版を決めるファイルだけは、ここで同期する。
        if path == Path::new(META_FILE) {
            self.sync_directory()?;
        }
        Ok(())
    }

    fn sync_directory(&self) -> io::Result<()> {
        self.0.sync_directory().map_err(|e| kind_only(&e))
    }

    fn acquire_lock(&self, lock: &Lock) -> Result<DirectoryLock, LockError> {
        // 標準の実装はファイルを閉じるだけで外すので、使わない（`FileLock` の説明を参照）。
        let path = self.1.join(&lock.filepath);
        let held = if lock.is_blocking {
            FileLock::acquire(&path).map(Some)
        } else {
            FileLock::try_acquire(&path)
        };
        held.map_err(|e| LockError::wrap_io_error(kind_only(&e)))?
            .map(|held| DirectoryLock::from(Box::new(held)))
            .ok_or(LockError::LockBusy)
    }

    fn watch(&self, callback: WatchCallback) -> tantivy::Result<WatchHandle> {
        self.0.watch(callback)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn errors_name_only_files_inside_the_index() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("rootmark");
        std::fs::create_dir(&root).unwrap();
        let dir = PrivateDirectory::open(&root).unwrap();
        let file = Path::new("x.store");
        let mut messages = vec![
            format!("{dir:?}"),
            format!("{:?}", dir.get_file_handle(file).err().unwrap()),
            format!("{:?}", dir.atomic_read(file).unwrap_err()),
            format!("{:?}", dir.delete(file).unwrap_err()),
        ];
        std::fs::write(root.join(file), b"x").unwrap();
        messages.push(format!("{:?}", dir.open_write(file).err().unwrap()));
        // 置き場所ごと無くなると、一時ファイルを作れない。
        std::fs::remove_dir_all(&root).unwrap();
        messages.push(format!("{:?}", dir.atomic_write(file, b"x").unwrap_err()));
        messages.push(format!("{:?}", dir.open_write(file).err().unwrap()));
        messages.push(format!(
            "{:?}",
            dir.acquire_lock(&tantivy::directory::INDEX_WRITER_LOCK)
                .err()
                .unwrap()
        ));
        for m in messages {
            assert!(!m.contains("rootmark"), "{m}");
        }
    }
}
