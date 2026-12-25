use std::io;

pub type Result<T> = std::result::Result<T, Error>;

/// 断った・失敗した理由。呼ぶ側が見分けられるように型で分ける。
///
/// パスは一切持たない（絶対パスやファイル名を、ログや画面に漏らさないため）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("許可したフォルダの外を指している（{0}）")]
    Outside(OutsideReason),
    #[error("使えないパス（{0}）")]
    InvalidPath(InvalidPath),
    #[error("リンクなので開かない")]
    Link,
    #[error("ほかの名前からも参照されている（ハードリンク）ので開かない")]
    HardLinked,
    #[error("ほかのプログラムが使用中")]
    InUse,
    #[error("読み取る権限が無い")]
    PermissionDenied,
    #[error("まだこの端末にダウンロードされていない")]
    NotDownloaded,
    #[error("見つからない")]
    NotFound,
    #[error("ファイルではない")]
    NotAFile,
    #[error("フォルダではない")]
    NotADirectory,
    #[error("扱わない種類（デバイス・パイプ・ソケット、または見分けられないもの）")]
    Unsupported,
    #[error("読み取りの間に、移動・置き換えがあった")]
    Changed,
    #[error("許可したフォルダとして使えない指定")]
    InvalidRoot,
    #[error("許可したフォルダが消えた・移された・置き換えられた")]
    RootUnavailable,
    #[error("上限を超えた（{0}）")]
    LimitExceeded(Limit),
    /// 上のどれでもない OS のエラー。`code` は OS のエラー番号。
    #[error("OS のエラー（{kind}・番号 {code:?}）")]
    Io {
        kind: io::ErrorKind,
        code: Option<i32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OutsideReason {
    #[error("絶対パス")]
    Absolute,
    #[error("`..`")]
    Parent,
    #[error("ドライブ名")]
    Drive,
    #[error("UNC・デバイスパス")]
    UncOrDevice,
    #[error("別のボリューム")]
    OtherVolume,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidPath {
    #[error("空の要素")]
    EmptyComponent,
    #[error("`.`")]
    CurrentDir,
    #[error("NUL 文字")]
    Nul,
    #[error("代替データストリーム")]
    Stream,
    #[error("OS の予約名")]
    ReservedName,
    #[error("末尾の空白・ピリオド")]
    TrailingSpaceOrDot,
    #[error("名前に使えない文字")]
    Character,
    #[error("長すぎる")]
    TooLong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Limit {
    #[error("1 回に読む大きさ")]
    ReadBytes,
    #[error("1 つのフォルダの件数")]
    DirEntries,
}
