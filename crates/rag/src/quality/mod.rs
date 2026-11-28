//! 取り込み（解析・チャンク分割）の出来を確かめる純関数群。
//!
//! 診断・層別評価から使う。ここの関数は I/O を持たず、入力だけで結果が決まる。

pub mod passage;

pub use passage::{passage_found_in, PassageMatch};
