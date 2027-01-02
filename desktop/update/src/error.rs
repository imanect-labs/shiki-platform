//! 失敗の種類。
//!
//! 表示と `Debug` のどちらにも、パス、ファイル名、URL、トークン、外から来た文字列を**持たせない**。
//! そのまま診断に残せるようにするためで、値は列挙と数だけにする。

use std::fmt;
use std::io;

use crate::keys::SignatureError;
use crate::transport::TransportError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Signature(SignatureError),
    Description(DescriptionError),
    Download(DownloadError),
    Package(PackageError),
    /// 手元のファイルを読み書きできない。
    Io(io::ErrorKind),
}

/// 署名は合っているが、説明を使えない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescriptionError {
    Unreadable,
    /// 知らない形式の番号。
    Format,
    /// 別の製品の説明。
    Product,
    /// 別の配布の列の説明。
    Channel,
    /// 期限が切れている。配布元が止まっているか、古い説明を見せ続けられている。
    Expired,
    /// この PC の時計が大きく遅れている。
    ClockBehind,
    /// 前に受け取った説明より古い。
    Stale,
    /// この OS と CPU 向けのファイルが無い。
    NoPlatform,
    /// OS が古い。
    OsTooOld,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadError {
    /// 配布元のアドレスに、問い合わせや `#` が付いているか、下の階層を作れない。
    BadUrl,
    /// `https` ではない。
    NotHttps,
    /// 許していない行き先。
    HostNotAllowed,
    TooManyRedirects,
    /// 行き先の無い転送。
    BadRedirect,
    Status(u16),
    /// 決めた大きさを超えた。
    TooLarge,
    /// 途中で切れた。次に続きから取る。
    Incomplete,
    /// 大きさか SHA-256 が説明と違う。捨てた。
    Mismatch,
    Transport(TransportError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageError {
    /// 置いたファイルが説明と違う。
    Changed,
    /// 中身を読めない。
    Unreadable,
    /// 中身の版が、署名した版と違う。
    VersionMismatch,
    /// 別のアプリが入っている。
    IdentifierMismatch,
    /// 今の版か、入れたことのある版より新しくない。
    NotNewer,
    /// OS のコード署名を確かめられない。
    CodeSignature,
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Signature(error) => error.fmt(f),
            Self::Description(error) => error.fmt(f),
            Self::Download(error) => error.fmt(f),
            Self::Package(error) => error.fmt(f),
            Self::Io(kind) => write!(f, "更新のファイルを読み書きできません（{kind:?}）。"),
        }
    }
}

impl fmt::Display for DescriptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unreadable => "更新の説明を読めません。",
            Self::Format => "更新の説明が、このアプリの読めない形式です。",
            Self::Product => "別の製品の更新の説明です。",
            Self::Channel => "別の配布の列の更新の説明です。",
            Self::Expired => {
                "更新の説明の期限が切れています。この PC の日付と時刻も確かめてください。"
            }
            Self::ClockBehind => "この PC の時計が遅れています。日付と時刻を確かめてください。",
            Self::Stale => "前に受け取ったものより古い更新の説明です。",
            Self::NoPlatform => "この PC 向けの更新がありません。",
            Self::OsTooOld => "この OS の版では、新しい版を使えません。",
        })
    }
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadUrl => f.write_str("更新の配布元のアドレスが使えない形です。"),
            Self::NotHttps => f.write_str("https ではない行き先からは取りません。"),
            Self::HostNotAllowed => f.write_str("許していない行き先からは取りません。"),
            Self::TooManyRedirects => f.write_str("転送が多すぎます。"),
            Self::BadRedirect => f.write_str("転送の行き先が正しくありません。"),
            Self::Status(status) => write!(f, "更新の配布元が {status} を返しました。"),
            Self::TooLarge => f.write_str("受け取った大きさが決めた値を超えました。"),
            Self::Incomplete => f.write_str("ダウンロードが途中で切れました。"),
            Self::Mismatch => f.write_str("受け取ったファイルが説明と違うため、捨てました。"),
            Self::Transport(error) => error.fmt(f),
        }
    }
}

impl fmt::Display for PackageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Changed => "置いてある更新のファイルが説明と違います。",
            Self::Unreadable => "更新のファイルの中身を読めません。",
            Self::VersionMismatch => "更新のファイルの中身の版が違います。",
            Self::IdentifierMismatch => "更新のファイルに別のアプリが入っています。",
            Self::NotNewer => "今の版と同じか古いので、入れません。",
            Self::CodeSignature => "更新のファイルのコード署名を確かめられません。",
        })
    }
}

impl std::error::Error for UpdateError {}

impl From<SignatureError> for UpdateError {
    fn from(error: SignatureError) -> Self {
        Self::Signature(error)
    }
}

impl From<DescriptionError> for UpdateError {
    fn from(error: DescriptionError) -> Self {
        Self::Description(error)
    }
}

impl From<DownloadError> for UpdateError {
    fn from(error: DownloadError) -> Self {
        Self::Download(error)
    }
}

impl From<PackageError> for UpdateError {
    fn from(error: PackageError) -> Self {
        Self::Package(error)
    }
}

impl From<io::Error> for UpdateError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}
