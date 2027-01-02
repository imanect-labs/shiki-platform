//! StorageService のエラー型。API 層で HTTP ステータスへマップする。

use crate::object_store::ObjectStoreError;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// 認可 check に失敗（403）。
    #[error("権限がありません")]
    Forbidden,
    /// 対象ノード/アップロードが存在しない（404）。
    #[error("対象が見つかりません")]
    NotFound,
    /// 同一フォルダ内の名前衝突など（409）。
    #[error("名前が競合しています")]
    Conflict,
    /// 冪等キー付きの内部書込で、同じキーに別の書込（op_digest の違い）か未完の予約が残っていた（409）。
    ///
    /// 名前の衝突（[`Self::Conflict`]）と分ける。呼び出し側（ワークフローの storage.write・csv.write）は名前の
    /// 衝突を「同じ名前のファイルがある」と言い、csv.write は番号を付けた名前で試し直すので、ここを同じ誤りにすると
    /// 別の書込を名前の衝突と取り違える（BUG-97）。
    #[error("同じ冪等キーで別の書き込みがあります")]
    IdempotencyConflict,
    /// 申告した版（base_version）が今の版と違う（409・#827）。内容の更新のほか、削除・移動・改名でも使う。
    /// `current` は今の版（クライアントが最新を開き直す・上書きを選ぶ材料）。editor を確かめた後にだけ返す。
    #[error("ファイルが他の保存で更新されています（現在の版 {current}）")]
    VersionConflict { current: i64 },
    /// 「中が空のときだけ」の削除で、フォルダの中に生きているノードがある（409）。
    /// 版の違い（[`Self::VersionConflict`]）と分ける。中の件数や名前は持たせない。
    #[error("フォルダが空ではありません")]
    FolderNotEmpty,
    /// ブラウザの Office エディタ（WOPI ロック）で開かれているため、内容を差し替えられない（409）。
    /// 差し替えるとエディタの次の自動保存が古いメモリ上の内容で書き戻し、変更が黙って失われる。
    #[error("ファイルが Office エディタで開かれています")]
    Locked,
    /// 変化の続きの位置が使えない（期限切れ・読めない・410）。全件一覧から取り直す。理由は分けない。
    #[error("この位置からは続けられません。cursor を付けずに取り直してください")]
    ResyncRequired,
    /// 同じ人の呼び出しが多すぎる（429）。
    #[error("呼び出しが多すぎます")]
    RateLimited,
    /// 入力が不正（400）。
    #[error("不正な引数: {0}")]
    Invalid(String),
    /// content-addressing の整合性検証に失敗（宣言ハッシュ/サイズ不一致等）。
    #[error("整合性チェックに失敗: {0}")]
    Integrity(String),
    #[error("オブジェクトストア: {0}")]
    ObjectStore(#[from] ObjectStoreError),
    #[error("データベース: {0}")]
    Db(sqlx::Error),
    #[error("認可: {0}")]
    Authz(#[from] authz::AuthzError),
}

impl StorageError {
    /// エラーの種別。ログ・トレースには `Display` でなくこれを載せる（OpenFGA の応答本文や DB の文言が入るため・
    /// docs/design.md §4.9）。
    #[must_use]
    pub fn kind(&self) -> &'static str {
        crate::span_err::storage_kind(self)
    }
}

/// 同一フォルダ内の名前一意制約のインデックス名（migration 0001）。
const SIBLING_NAME_CONSTRAINT: &str = "node_sibling_name_uidx";

impl From<sqlx::Error> for StorageError {
    fn from(err: sqlx::Error) -> Self {
        // **名前衝突の一意制約だけ**を 409 Conflict に倒す。closure PK 等の想定外の一意違反まで
        // 409 にするとクライアントを誤誘導するため、それらは内部エラー（Db→500）のままにする。
        if let sqlx::Error::Database(ref db_err) = err {
            if db_err.is_unique_violation() && db_err.constraint() == Some(SIBLING_NAME_CONSTRAINT)
            {
                return StorageError::Conflict;
            }
        }
        StorageError::Db(err)
    }
}
