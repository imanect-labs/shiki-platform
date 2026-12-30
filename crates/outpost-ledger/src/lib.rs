//! 途中で落ちても、同じ操作を二度したり、したことを忘れたりしないための、端末の中の台帳（Outpost の
//! `outpost-ledger`）。
//!
//! # 使い方
//! 1. [`Ledger::begin`] で「これからこの操作をする」と書く。返った時点でディスクへの書き込みを終えている。
//! 2. [`Begin::New`] のときだけ操作をする。
//! 3. [`Ledger::finish`] で、済んだ・しなかった・分からない、を書く。
//!
//! 起動したら [`Ledger::unsettled`] を見て、[`State::Interrupted`] と [`State::Unknown`] の操作を、呼ぶ側が
//! 実物と比べて [`Ledger::finish`] で決着させる。台帳は実物を見ないので、済んだかどうかを推測しない。
//!
//! # 守ること
//! - **空から作り直さない。** 無い・壊れているときは [`Error::Missing`]・[`Error::Damaged`] を返す。作るのは
//!   [`Ledger::create`] だけ。無くなったのか、まだ作っていないのかは台帳には分からないので、一度作ったことは
//!   呼ぶ側が別に覚える。
//! - **記録できなければ始めさせない。** 書けない・上限のときは `begin` がエラーを返す。エラーのときに記録が残ったか
//!   どうかは決まっていない（残っていれば、開き直したときに [`State::Interrupted`] として見える）。
//! - **決着していない操作は消さない。** 期間で消すのは、決着した記録だけ。
//! - **本文を入れる場所を作らない。** ID と種類は短い印、内容は digest だけを受け取る。[`Tx::put_record`] は
//!   小さな記録の置き場所で、中身の意味を知らない。
//! - エラーと `Debug` の表示に、ID・digest・鍵・値・パスを出さない。
//!
//! # 守らないこと
//! - 台帳と、ファイルやサーバーへの効果を、まとめて 1 回だけにする保証はしない。
//! - 台帳を丸ごと昔の写しに戻されると、正しい台帳として開く。書き込みの間に別のファイルに差し替えられたら
//!   [`Error::Missing`] を返すが、成功を返した後の差し替えは防げない。
//! - 端末の時計を信じる。時計が先へ飛ぶと、決着した記録が早く消える。飛んでいる間に決着した記録は、
//!   時計が戻った後も、その時刻を過ぎるまで残る。
//! - 台帳はローカルのディスクに置く。ネットワークのドライブでは、排他も書き込みの完了も当てにできない。
//! - 非同期の関数は持たない。書き込みはディスクを待つので、呼ぶ側で別のスレッドに移す。
//!
//! 確かめた範囲と確かめていないことは `docs/outpost-ledger-evidence.md`。

mod error;
mod format;
mod ledger;
mod private_file;
mod tx;
mod types;

pub use error::{Bound, Damage, Error, Invalid, Result};
pub use ledger::{Ledger, Usage};
pub use tx::Tx;
pub use types::{
    Begin, Binding, BindingField, Digest, Kind, Limits, Operation, OperationId, Outcome, Record,
    State,
};
