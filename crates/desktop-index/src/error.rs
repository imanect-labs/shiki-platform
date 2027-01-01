use std::io;

use tantivy::directory::error::{LockError, OpenDirectoryError, OpenReadError, OpenWriteError};
use tantivy::TantivyError;

use crate::types::FolderId;

pub type Result<T> = std::result::Result<T, IndexError>;

/// 索引の操作の失敗。
///
/// ログに出してよいものだけを持つ。下の層（Tantivy・OS）のエラー文には絶対パスや入力の一部が混ざるので、種類だけを
/// 写して元のエラーは捨てる（`source()` も返さない）。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IndexError {
    /// 相対パスとして受け付けられない。
    #[error("相対パスが不正です")]
    InvalidPath,
    /// 入力が上限を超えた。
    #[error("{what}が上限（{limit}）を超えています")]
    TooLarge { what: &'static str, limit: usize },
    /// 別のプロセスが同じ置き場所を使っている。
    #[error("索引を別のプロセスが使っています")]
    InUse,
    /// このフォルダの索引は無い（まだ作っていないか、消した）。
    #[error("フォルダ {0} の索引がありません")]
    NotIndexed(FolderId),
    /// 作ったときと、形式か区切り方の版が違う。フォルダを消して入れ直す。
    #[error("フォルダ {0} の索引の版が違います（作り直しが必要です）")]
    VersionMismatch(FolderId),
    /// 壊れている。フォルダを消して入れ直す。
    #[error("フォルダ {0} の索引が壊れています（作り直しが必要です）")]
    Corrupt(FolderId),
    /// 消した内容の一部が、まだファイルに残っている（使用中など）。呼び直せば続きから消す。
    #[error("消した内容が索引のファイルに残っています")]
    EraseIncomplete,
    /// ファイルの操作に失敗した。
    #[error("{op}に失敗しました（{kind}）")]
    Io {
        op: &'static str,
        kind: io::ErrorKind,
    },
    /// 全文検索のライブラリか、このライブラリの中の失敗。
    #[error("{op}に失敗しました")]
    Internal { op: &'static str },
}

impl IndexError {
    /// 直すにはフォルダの索引を作り直すしかないか。作り直しは呼ぶ側が始める。
    #[must_use]
    pub fn needs_rebuild(&self) -> bool {
        matches!(self, Self::VersionMismatch(_) | Self::Corrupt(_))
    }

    pub(crate) fn io(op: &'static str) -> impl FnOnce(io::Error) -> Self {
        move |e| Self::Io { op, kind: e.kind() }
    }

    /// Tantivy のエラーを写す。文言は捨てる。
    pub(crate) fn engine(op: &'static str, folder: FolderId) -> impl FnOnce(TantivyError) -> Self {
        move |e| match e {
            TantivyError::IoError(e) => from_io(op, folder, &e),
            TantivyError::OpenReadError(e) => match e {
                OpenReadError::IoError { io_error, .. } => from_io(op, folder, &io_error),
                OpenReadError::FileDoesNotExist(_) => Self::Corrupt(folder),
                OpenReadError::IncompatibleIndex(_) => Self::VersionMismatch(folder),
            },
            TantivyError::OpenWriteError(OpenWriteError::IoError { io_error, .. }) => Self::Io {
                op,
                kind: io_error.kind(),
            },
            TantivyError::OpenDirectoryError(OpenDirectoryError::IoError { io_error, .. }) => {
                Self::Io {
                    op,
                    kind: io_error.kind(),
                }
            }
            TantivyError::OpenDirectoryError(OpenDirectoryError::DoesNotExist(_)) => {
                Self::NotIndexed(folder)
            }
            TantivyError::IncompatibleIndex(_) => Self::VersionMismatch(folder),
            TantivyError::DataCorruption(_) | TantivyError::DeserializeError(_) => {
                Self::Corrupt(folder)
            }
            TantivyError::LockFailure(LockError::LockBusy, _) => Self::InUse,
            TantivyError::LockFailure(LockError::IoError(e), _) => Self::Io { op, kind: e.kind() },
            _ => Self::Internal { op },
        }
    }
}

/// 中身がおかしいときの IO エラー（途中で切れている等）は、OS の失敗ではなく壊れているものとして扱う。
fn from_io(op: &'static str, folder: FolderId, e: &io::Error) -> IndexError {
    match e.kind() {
        io::ErrorKind::UnexpectedEof
        | io::ErrorKind::InvalidData
        | io::ErrorKind::InvalidInput
        | io::ErrorKind::NotFound => IndexError::Corrupt(folder),
        kind => IndexError::Io { op, kind },
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use uuid::Uuid;

    use super::*;

    const SECRET: &str = "/home/someone/secret";

    fn map(e: TantivyError) -> IndexError {
        IndexError::engine("検索", FolderId(Uuid::nil()))(e)
    }

    #[test]
    fn library_errors_are_classified_without_their_text() {
        let folder = FolderId(Uuid::nil());
        let io = |kind| Arc::new(io::Error::new(kind, SECRET));
        let path = PathBuf::from(SECRET);
        let denied = IndexError::Io {
            op: "検索",
            kind: io::ErrorKind::PermissionDenied,
        };
        let cases = [
            (
                TantivyError::IoError(io(io::ErrorKind::PermissionDenied)),
                denied.clone(),
            ),
            (
                TantivyError::IoError(io(io::ErrorKind::UnexpectedEof)),
                IndexError::Corrupt(folder),
            ),
            (
                OpenReadError::FileDoesNotExist(path.clone()).into(),
                IndexError::Corrupt(folder),
            ),
            (
                OpenReadError::IoError {
                    io_error: io(io::ErrorKind::PermissionDenied),
                    filepath: path.clone(),
                }
                .into(),
                denied.clone(),
            ),
            (
                OpenWriteError::IoError {
                    io_error: io(io::ErrorKind::PermissionDenied),
                    filepath: path.clone(),
                }
                .into(),
                denied.clone(),
            ),
            (
                OpenDirectoryError::DoesNotExist(path.clone()).into(),
                IndexError::NotIndexed(folder),
            ),
            (
                OpenDirectoryError::IoError {
                    io_error: io(io::ErrorKind::PermissionDenied),
                    directory_path: path,
                }
                .into(),
                denied,
            ),
            (
                TantivyError::InvalidArgument(SECRET.into()),
                IndexError::Internal { op: "検索" },
            ),
        ];
        for (from, want) in cases {
            let got = map(from);
            assert_eq!(got, want);
            assert!(!format!("{got} {got:?}").contains("secret"));
        }
    }

    #[test]
    fn only_unusable_indexes_ask_for_rebuild() {
        let folder = FolderId(Uuid::nil());
        assert!(IndexError::Corrupt(folder).needs_rebuild());
        assert!(IndexError::VersionMismatch(folder).needs_rebuild());
        assert!(!IndexError::InUse.needs_rebuild());
        assert!(!IndexError::NotIndexed(folder).needs_rebuild());
    }
}
