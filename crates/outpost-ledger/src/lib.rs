//! 端末のローカルに置く操作の記録簿（Outpost の `outpost-ledger`）。効果の前後を redb に残し、再起動した後に
//! 「適用済みか、照合が要るか」を決められるようにする。
//!
//! # 使い方
//! 1. [`Ledger::begin`] で操作を登録する。返った時点で、記録はディスクへ同期されている。
//! 2. [`Begin::New`] が返ったときに限り、効果（ファイルの置き換えなど）を適用する。
//! 3. [`Ledger::finish`] で [`Outcome`] を残す。
//!
//! 起動時は [`Ledger::unsettled`] で未決着の操作を取り出す。[`State::Interrupted`] と [`State::Unknown`] は、
//! 呼ぶ側が実物の digest などと照合し、[`Ledger::finish`] で決着させる。この部品は実物を見ず、推測もしない。
//!
//! # 保証
//! - **初期化は [`Ledger::create`] だけが行う。** [`Ledger::open`] は、ファイルが無ければ [`Error::Missing`]、
//!   検査に通らなければ [`Error::Damaged`] を返す。削除されたのか未作成なのかは区別できないので、作成済みで
//!   あることは呼ぶ側が別に持つ。
//! - **`Ok` は、同期まで終えた記録だけを表す。** `Err` のときに記録が残ったかどうかは不定で、残っていれば開き直した
//!   ときに [`State::Interrupted`] として現れる。
//! - **保持期間で消えるのは、決着した操作に限る。**
//! - **受け取るのは識別子と digest。** 任意のバイト列は [`Tx::put_record`] の小さな記録に限り、解釈しない。
//! - エラーと `Debug` の表示に、ID・digest・鍵・値・パスは現れない。
//!
//! # 保証しないこと
//! - 台帳の記録と、ファイルやサーバーへの効果との、分散した 1 回限りの実行。
//! - 台帳を丸ごと過去の写しに戻されたことの検出。書き込みの間の差し替えには [`Error::Missing`] を返すが、`Ok` を
//!   返した後の差し替えは防げない。
//! - 時計のずれへの耐性。端末の時計が先へ飛ぶと、決着した操作が早く消える。その間に決着した操作は、時計が戻った
//!   後も、その時刻を過ぎるまで残る。
//! - ネットワークのドライブでの動作。排他も同期の完了も当てにできないので、ローカルのディスクに置く。
//!
//! 関数はすべて同期で、書き込みはディスクを待つ。非同期の処理からは、別のスレッドに移して呼ぶ。
//!
//! 検証した範囲と未検証の項目は `docs/outpost-ledger-evidence.md`。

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
