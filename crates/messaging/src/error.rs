/// messaging のエラー。
///
/// 読めないチャンネル・発言は [`Error::NotFound`] で返し、存在を開示しない
/// （非公開チャンネルと他人の DM は非メンバーには存在ごと見えない）。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// 対象が無い、または読めない（存在を開示しない）。
    #[error("not found")]
    NotFound,
    /// 読めるが、その操作は許されない（投稿・管理・退出の制約など）。
    #[error("forbidden: {0}")]
    Forbidden(&'static str),
    /// 一意制約・楽観ロックの衝突（同名チャンネル・設定の同時更新）。
    #[error("conflict: {0}")]
    Conflict(&'static str),
    /// 入力が不正。
    #[error("invalid: {0}")]
    Invalid(String),
    /// 認可基盤の失敗（fail-closed で拒否側に倒す）。
    #[error("authz: {0}")]
    Authz(#[from] authz::AuthzError),
    /// DB の失敗。
    #[error("db: {0}")]
    Db(#[from] sqlx::Error),
    /// 監査・ストレージの失敗。
    #[error("storage: {0}")]
    Storage(#[from] storage::StorageError),
    /// 依存する機能が無効（LLM 未設定など）。
    #[error("unavailable: {0}")]
    Unavailable(&'static str),
    /// 拒否（監査に残す前の内部の値）。公開メソッドが DB の接続を返した後に監査へ残し、
    /// [`Error::Forbidden`] に変えて返す（接続を持ったまま 2 本目を取らない）。外へは出さない。
    #[error("forbidden: {}", .0.message)]
    Denied(Box<Denial>),
}

/// 監査に残す拒否の中身（[`Error::Denied`]）。
#[derive(Debug)]
pub struct Denial {
    pub object_type: &'static str,
    pub id: uuid::Uuid,
    pub op: &'static str,
    /// 利用者に返す文言（[`Error::Forbidden`] の中身）。
    pub message: &'static str,
}
