//! `isolate_compiles` を呼んだプロセスは、以後のコンパイルを自分の中では行わないこと。
//!
//! 設定はプロセス全体に効くので、このファイルにはこのテストだけを置く。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use script_runtime::compile::{compile, compile_batch};

#[test]
fn compiles_leave_this_process_after_isolation() {
    let source = "function main() { return 1; }";
    assert!(compile(source).is_ok());
    script_runtime::isolate_compiles();
    // 子はこのテストの実行ファイルで、`main` で isolate_compiles を呼ばないのでコンパイルできずに終わる。
    // 成功したら、子を使わずこのプロセスの中で処理している。
    assert!(compile(source).is_err());
    let checked = compile_batch(&[source]);
    assert_eq!(checked.len(), 1);
    assert!(checked[0].is_err());
}
