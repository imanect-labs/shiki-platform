//! 取り込み（解析・チャンク分割）の出来を確かめる純関数群。
//!
//! 診断・層別評価・取り込み時の品質記録から使う。ここの関数は I/O を持たず、入力だけで結果が決まる。

pub mod parse;
pub mod passage;

pub use parse::{ChunkLengthStats, QualitySignal, VersionQuality};
pub use passage::{passage_found_in, PassageMatch};
