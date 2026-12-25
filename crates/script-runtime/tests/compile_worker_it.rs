//! 実際の子プロセス（`shiki-script-runtime` を [`WORKER_ARG`] 付きで起動したもの）でのコンパイルの結合テスト。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;

use script_runtime::compile::{compile, CompileError, MAX_SOURCE_BYTES};
use script_runtime::compile_worker::{CompileWorker, Purpose, WORKER_ARG};

fn worker() -> CompileWorker {
    CompileWorker::new(env!("CARGO_BIN_EXE_shiki-script-runtime"))
}

#[test]
fn child_returns_the_same_results_as_in_process() {
    // 普通の script（型・テンプレート文字列・正規表現・アロー関数・オブジェクト・CSV の整形）と、断る script の誤り。
    let sources = [
        "function main(input: {n: number}): number { return input.n + 1; }",
        "const K = 3;\nfunction helper(x) { return x * K; }\nfunction main(input) { return helper(input.n); }",
        r#"type Row = { id: string; amount: number };
function main(input: { rows: Row[] }) {
  const total = input.rows.filter((r) => r.amount > 0).reduce((a, r) => a + r.amount, 0);
  const lines = input.rows.map((r) => `${r.id},${r.amount.toLocaleString()}`);
  return { total, csv: ["id,金額", ...lines].join("\n"), ok: /^\d+$/.test(String(total)) };
}"#,
        "function helper() { return 1; }",
        "import x from 'y'; function main() { return 1; }",
        "function main() { const f = async () => 1; return f; }",
        "function main( { return }",
    ];
    let isolated = worker().compile(Purpose::Run, &sources);
    assert_eq!(isolated.len(), sources.len());
    for (source, got) in sources.iter().zip(isolated) {
        match (got, compile(source)) {
            (Ok(got), Ok(want)) => {
                assert_eq!(got.compiled_js, want.compiled_js, "{source}");
                assert_eq!(got.swc_version, want.swc_version);
            }
            (got, want) => assert_eq!(got.unwrap_err(), want.unwrap_err(), "{source}"),
        }
    }
}

#[test]
fn a_large_ordinary_script_fits_in_the_limits() {
    // 上限ぎりぎりの大きさで、ふつうの深さの script（よくある関数と、長い文字列の連結）。
    let mut source = String::from("function main(input) { let s = ''");
    for i in 0..400 {
        write!(source, "\n  + 'line {i}: ' + input.v{i}").unwrap();
    }
    source.push_str(";\n  return s; }\n");
    let mut i = 0;
    while source.len() < MAX_SOURCE_BYTES - 200 {
        writeln!(
            source,
            "function f{i}(a: number, b?: string) {{ if (a > {i}) {{ return [a, {{ b, c: a ? b : null }}]; }} return null; }}"
        )
        .unwrap();
        i += 1;
    }
    let out = worker().compile(
        Purpose::Run,
        &[source.as_str(), "function main() { return 1; }"],
    );
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(Result::is_ok), "{:?}", out[0].as_ref().err());
}

#[test]
fn an_oversized_source_is_refused_without_stopping_the_rest() {
    let big = "x".repeat(MAX_SOURCE_BYTES + 1);
    let out = worker().compile(Purpose::Run, &[&big, "function main() { return 1; }"]);
    assert_eq!(
        out[0].as_ref().unwrap_err(),
        &CompileError::TooLarge(big.len())
    );
    assert!(out[1].is_ok());
}

/// async のハンドラの中から呼んでも、同じランタイムのほかのタスクを止めない（ワーカーが 1 本でも進む）。
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn other_tasks_run_while_compiling() {
    let (tx, rx) = std::sync::mpsc::channel();
    let compiling = tokio::spawn(async move {
        let tick = tokio::spawn(async move { tx.send(()).unwrap() });
        let out = worker().compile(Purpose::Run, &["function main() { return 1; }"]);
        assert!(out[0].is_ok());
        // compile は同期で待つ。その間に tick が走っていなければ、ここで届いていない。
        rx.try_recv()
            .expect("コンパイルを待つ間にほかのタスクが動く");
        tick.await.unwrap();
    });
    compiling.await.unwrap();
}

/// 子は入力を読む前に、CPU 時間・メモリ・core の上限を自分に付ける。
#[cfg(target_os = "linux")]
#[test]
fn the_child_limits_itself_before_reading_input() {
    use std::process::{Command, Stdio};

    let mut child = Command::new(env!("CARGO_BIN_EXE_shiki-script-runtime"))
        .arg(WORKER_ARG)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    // stdin を閉じずに待たせたまま、カーネルから見た上限を読む。
    let path = format!("/proc/{}/limits", child.id());
    let hard = |limits: &str, name: &str| {
        let line = limits.lines().find(|l| l.starts_with(name)).unwrap();
        let rest: Vec<&str> = line[name.len()..].split_whitespace().collect();
        rest[1].to_string()
    };
    let started = std::time::Instant::now();
    let limits = loop {
        let limits = std::fs::read_to_string(&path).unwrap();
        if hard(&limits, "Max address space") != "unlimited" || started.elapsed().as_secs() > 20 {
            break limits;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(hard(&limits, "Max cpu time"), "1", "{limits}");
    assert_eq!(hard(&limits, "Max core file size"), "0", "{limits}");
    assert_eq!(hard(&limits, "Max data size"), "268435456", "{limits}");
    assert_eq!(hard(&limits, "Max address space"), "1073741824", "{limits}");
}
