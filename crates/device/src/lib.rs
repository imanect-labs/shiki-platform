//! Shiki Desktop の端末: 鍵の証明・アクセストークン・台帳（契約: `docs/auth/desktop-device-protocol.md`）。
//!
//! - [`proof`]・[`token`] は副作用の無い検証。使い回しの記録（`jti`）は呼び出し側が行う。
//! - [`ledger`] は端末・1 回限りのコード・組織の設定の表の、ただ 1 つの読み書きの入口。
//!
//! 端末は利用者の権限を増やさない。ここは「どの利用者の、有効な端末か」だけを答え、認可は従来どおり
//! `AuthContext` から先のチョークポイントが行う。

pub mod handle;
pub mod ledger;
pub mod proof;
pub mod token;

pub use handle::Handle;
pub use ledger::{
    Consumed, Device, DeviceError, DeviceLedger, DevicePage, DeviceState, ListState, Login,
    NewLogin, Platform, Renewal, RevokeReason, RevokedDevice,
};
pub use proof::{verify_proof, KeyThumbprint, ProofError, ProofExpectation, VerifiedProof};
pub use token::{AccessClaims, TokenError, TokenKey};
