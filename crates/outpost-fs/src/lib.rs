//! 許可したフォルダの外に出ない、読み取り専用のファイル操作（Outpost の `outpost-fs`）。
//!
//! # 守ること
//! - 受け取るのは、許可したフォルダ（[`Root`]）からの相対パス（[`RelPath`]）だけ。構文が外を指すものは開く前に断る。
//! - 許可したフォルダのハンドルから 1 段ずつ、リンクをたどらずに開く。中身を読むときの判定は、読むのと同じハンドルで行う。
//! - 内容・一覧・情報を得る前と後に、許可したフォルダからたどり、その間ずっと中にあったと確かめられたときだけ
//!   返す（`trail`）。外へ移されて戻された場合も、結果を捨てる。
//! - 何を断るかは `policy` だけが決める。
//!
//! # 守らないこと
//! 利用者の認可・承認・同期の判断はしない。呼ぶ側の製品が持つ。
//! 名前で除外する機能を上に作るときは、大文字・小文字や Windows の短い名前（`PROGRA~1`）でも同じファイルを
//! 開けることに注意する。比べるなら [`Meta::id`] を使う。
//!
//! 確かめた範囲は `docs/outpost-fs-evidence.md`。

mod error;
mod path;
mod policy;
mod root;
mod sys;
mod trail;

pub use error::{Error, InvalidPath, Limit, OutsideReason, Result};
pub use path::RelPath;
pub use policy::{EntryKind, FileId, Limits};
pub use root::{Entry, Listing, Meta, OpenFile, Page, Root};
