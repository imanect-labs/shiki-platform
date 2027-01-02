#![no_main]
//! 一太郎ファイルの読み取りを敵対的入力で fuzz する。
//! 任意のバイト列に対してパニックも abort もせず Ok/Err を返すことを担保する。時間とメモリの上限は
//! libFuzzer の引数で掛ける（値は対象ごとに ci/fuzz/README.md の一覧に置く）。
//!
//! `open_with_limits` は上流のパニックを捕まえて `Malformed` にするが、libFuzzer はパニックした時点で止まる。
//! 利用者には 1 件のエラーで済む入力も、ここでは直すべきものとして見つかる。

use jtd::{JtdFile, JtdLimits};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = JtdFile::open_with_limits(data, JtdLimits::DEFAULT);
});
