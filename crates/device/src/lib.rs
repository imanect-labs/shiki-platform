//! Shiki Desktop の端末の鍵の証明とアクセストークン（契約: `docs/auth/desktop-device-protocol.md`）。
//!
//! 副作用の無い検証だけを置く。使い回しの記録（`jti`）と、端末・利用者がまだ有効かの確かめは呼び出し側が行う。
//! **ここを通っただけでは認証は済んでいない。**

pub mod proof;
pub mod token;

pub use proof::{verify_proof, KeyThumbprint, ProofError, ProofExpectation, VerifiedProof};
pub use token::{AccessClaims, TokenError, TokenKey};
