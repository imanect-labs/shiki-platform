//! Shiki Desktop の更新の決まり（docs/desktop/update.md）。
//!
//! 流れは次の順で、前の段を通らないと次の段の型が手に入らない。
//!
//! 1. [`UpdatePermit`] — 組織と本人の設定が通信を許すときだけ作れる。これが無いと要求を 1 つも組み立てない。
//! 2. [`check`] — 署名した説明（版・ファイル・大きさ・SHA-256）を取り、[`Offer`] にする。
//! 3. [`download`] — 大きさと行き先を限って取り、SHA-256 まで合ったものだけを置く。
//! 4. [`open_package`] — もう一度確かめ、中身の版も比べて [`VerifiedPackage`] にする。
//! 5. [`VerifiedPackage::approve`] — OS のコード署名を確かめて [`InstallablePackage`] にする。
//!
//! いつ確かめ、いつ入れるかは [`schedule`] が決める。窓もタイマーも持たない。

mod check;
mod download;
mod error;
mod keys;
mod manifest;
mod package;
mod record;
pub mod schedule;
mod transport;

pub use check::{check, CheckResult, Offer, UpdateConfig, UpdatePermit};
pub use download::download;
pub use error::{DescriptionError, DownloadError, PackageError, UpdateError};
pub use keys::{KeyError, SignatureError, TrustedKeys};
pub use manifest::{OsVersion, Platform};
pub use package::{open_package, CodeSignature, InstallablePackage, VerifiedPackage};
pub use record::{Attempt, History, Loaded, Record, RecordFile};
pub use transport::{Body, HttpTransport, Request, Response, Transport, TransportError};
