//! Shiki Desktop が「どこへつなぐか」「何を窓の中で開くか」を決める部分。
//!
//! 安全の線（docs/shiki-desktop.md §9）はここに集める。GUI にも通信にも依存しないので、どの OS でも
//! 単体テストで確かめられる。

mod address;
mod login;
mod navigation;

pub use address::{is_allowed_transport, AddressError, ServerAddress};
pub use login::{LoginArea, LoginError};
pub use navigation::{Decision, Policy};
