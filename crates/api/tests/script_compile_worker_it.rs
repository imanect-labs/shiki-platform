//! `shiki-server` が、shiki script のコンパイルの子プロセスになれること（script.md §3）。
//!
//! 子は `main` の最初で処理して終わる。設定も環境変数も渡さずに起動するので、設定の読み込みより後ろへ動かすと落ちる。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use script_runtime::compile::CompileError;
use script_runtime::compile_worker::{CompileWorker, Purpose};

#[test]
fn shiki_server_compiles_scripts_in_a_child_process() {
    let worker = CompileWorker::new(env!("CARGO_BIN_EXE_shiki-server"));
    let out = worker.compile(
        Purpose::Check,
        &[
            "function main(input: { n: number }) { return input.n + 1; }",
            "function helper() { return 1; }",
        ],
    );
    assert_eq!(out.len(), 2);
    let compiled = out[0].as_ref().expect("compile");
    assert!(compiled.compiled_js.contains("function main(input)"));
    assert_eq!(out[1].as_ref().unwrap_err(), &CompileError::MissingMain);
}
