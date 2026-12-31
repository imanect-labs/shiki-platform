use std::io;

use crate::types::BindingField;

pub type Result<T> = std::result::Result<T, Error>;

/// 断った・失敗した理由。呼ぶ側が見分けられるように型で分ける。
///
/// ID・鍵・値・パスと、redb の説明文（表の名前などが入る）は持たない。ログや画面に漏らさないため。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("台帳が無い")]
    Missing,
    #[error("同じ場所に既にファイルがある")]
    AlreadyExists,
    #[error("台帳が壊れている（{0}）")]
    Damaged(Damage),
    #[error("このアプリより新しい版の台帳（版 {found}）")]
    TooNew { found: u64 },
    #[error("別の相手に束ねた台帳（{0}が違う）")]
    WrongBinding(BindingField),
    #[error("ほかのプロセスが使用中")]
    InUse,
    #[error("読み書きする権限が無い")]
    PermissionDenied,
    #[error("ディスクの空きが足りない")]
    DiskFull,
    /// 前の書き込みが失敗し、残ったかどうか分からない。開き直すまで読み書きを受け付けない。
    #[error("前の書き込みが失敗したので、開き直しが要る")]
    ReopenRequired,
    #[error("上限に達した（{0}）")]
    Full(Bound),
    /// 上限を超えているが、期間を過ぎた記録を消せば空く。[`crate::Ledger::clean_up`] を呼んでから、やり直す。
    #[error("期間を過ぎた記録の掃除が要る")]
    CleanUpRequired,
    #[error("使えない値（{0}）")]
    Invalid(Invalid),
    #[error("始めた記録が無い操作")]
    NotStarted,
    #[error("別の結果で決着済みの操作")]
    AlreadySettled,
    #[error("まだ送っていない操作")]
    NotSent,
    #[error("送る待ち行列にある操作は「分からない」にできない")]
    StillQueued,
    /// 上のどれでもない OS のエラー。`code` は OS のエラー番号。
    #[error("OS のエラー（{kind}・番号 {code:?}）")]
    Io {
        kind: io::ErrorKind,
        code: Option<i32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Damage {
    #[error("空のファイル")]
    Empty,
    #[error("台帳の形をしていない")]
    NotALedger,
    #[error("中身が検査に通らない")]
    Corrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Bound {
    #[error("操作の件数")]
    Operations,
    #[error("決着していない操作の件数")]
    Unsettled,
    #[error("送る待ち行列の件数")]
    Queued,
    #[error("記録の件数")]
    Records,
    #[error("記録の大きさの合計")]
    Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Invalid {
    #[error("操作 ID")]
    OperationId,
    #[error("種類")]
    Kind,
    #[error("束ねる相手が空")]
    Binding,
    #[error("記録の鍵の長さ")]
    RecordKey,
    #[error("記録の値の長さ")]
    RecordValue,
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        use io::ErrorKind as K;
        match e.kind() {
            K::NotFound => Self::Missing,
            K::AlreadyExists => Self::AlreadyExists,
            K::PermissionDenied | K::ReadOnlyFilesystem => Self::PermissionDenied,
            K::StorageFull | K::QuotaExceeded | K::FileTooLarge => Self::DiskFull,
            // redb は、自分の形でないファイルを InvalidData、途中で切れたファイルを UnexpectedEof で返す。
            K::InvalidData => Self::Damaged(Damage::NotALedger),
            K::UnexpectedEof => Self::Damaged(Damage::Corrupted),
            kind => Self::Io {
                kind,
                code: e.raw_os_error(),
            },
        }
    }
}

impl From<redb::StorageError> for Error {
    fn from(e: redb::StorageError) -> Self {
        use redb::StorageError as S;
        match e {
            S::Io(e) => e.into(),
            S::PreviousIo | S::DatabaseClosed | S::LockPoisoned(_) => Self::ReopenRequired,
            S::Corrupted(_) => Self::Damaged(Damage::Corrupted),
            _ => Self::Io {
                kind: io::ErrorKind::Other,
                code: None,
            },
        }
    }
}

impl From<redb::DatabaseError> for Error {
    fn from(e: redb::DatabaseError) -> Self {
        use redb::DatabaseError as D;
        match e {
            D::DatabaseAlreadyOpen | D::LockProtocolMismatch => Self::InUse,
            D::Storage(e) => e.into(),
            _ => Self::Damaged(Damage::Corrupted),
        }
    }
}

impl From<redb::TransactionError> for Error {
    fn from(e: redb::TransactionError) -> Self {
        match e {
            redb::TransactionError::Storage(e) => e.into(),
            _ => Self::ReopenRequired,
        }
    }
}

impl From<redb::TableError> for Error {
    fn from(e: redb::TableError) -> Self {
        match e {
            redb::TableError::Storage(e) => e.into(),
            redb::TableError::TableDoesNotExist(_) => Self::Damaged(Damage::NotALedger),
            _ => Self::Damaged(Damage::Corrupted),
        }
    }
}

impl From<redb::CommitError> for Error {
    fn from(e: redb::CommitError) -> Self {
        match e {
            redb::CommitError::Storage(e) => e.into(),
            _ => Self::ReopenRequired,
        }
    }
}
