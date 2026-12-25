//! 子プロセスの起動役が、落ちる・終わらない・出し過ぎる子から呼び出し側を守ることの検証。
//!
//! 子の代わりに `sh` の 1 行を使い、終わり方だけを作る。

use super::*;

/// 子の代わりに `sh -c <body>` を起動する起動役。
fn fake(body: &str, wall_limit: Duration) -> CompileWorker {
    CompileWorker {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), body.into()],
        wall_limit,
        run_slots: Slots::new(1),
        check_slots: Slots::new(1),
    }
}

const LONG: Duration = Duration::from_secs(30);

fn is_unavailable(r: &Result<CompiledScript, CompileError>) -> bool {
    matches!(r, Err(CompileError::Unavailable(_)))
}

#[test]
fn a_killed_child_is_an_error_of_that_script() {
    // メモリの上限（SIGABRT）・CPU 時間の上限（SIGXCPU）・panic（101）での終わり方。
    for body in ["kill -ABRT $$", "kill -XCPU $$", "exit 101"] {
        let out = fake(body, LONG).compile(Purpose::Run, &["a"]);
        assert_eq!(out.len(), 1, "{body}");
        assert_eq!(
            out[0].as_ref().unwrap_err(),
            &CompileError::TooComplex,
            "{body}"
        );
    }
}

#[test]
fn results_before_the_crash_are_kept() {
    // 1 件目の結果を返してから落ちる: 2 件目の誤りで打ち切り、3 件目は返さない。
    let out = fake(
        r#"cat >/dev/null; echo '{"Ok":"js"}'; printf '{"Ok":"ha'; kill -ABRT $$"#,
        LONG,
    )
    .compile(Purpose::Run, &["a", "b", "c"]);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].as_ref().unwrap().compiled_js, "js");
    assert_eq!(out[1].as_ref().unwrap_err(), &CompileError::TooComplex);
}

#[test]
fn a_child_that_never_ends_is_killed_at_the_deadline() {
    let started = Instant::now();
    // 出力を開いたまま・閉じてからのどちらでも、期限か読み終わりで kill する。
    let out = fake("exec sleep 600", Duration::from_millis(300)).compile(Purpose::Run, &["a"]);
    assert!(is_unavailable(&out[0]), "{out:?}");
    let out = fake("exec sleep 600 >&-", LONG).compile(Purpose::Run, &["a"]);
    assert_eq!(out.len(), 1);
    assert!(out[0].is_err());
    assert!(started.elapsed() < LONG, "{:?}", started.elapsed());
}

#[test]
fn endless_output_is_cut_off() {
    let started = Instant::now();
    let out = fake("exec cat /dev/zero", LONG).compile(Purpose::Run, &["a"]);
    assert_eq!(out[0].as_ref().unwrap_err(), &CompileError::TooComplex);
    assert!(started.elapsed() < LONG, "{:?}", started.elapsed());
}

#[test]
fn failures_unrelated_to_the_source_are_unavailable() {
    // 起動できない・上限を付けられずに終わった（終了コード 1）は、script のせいにしない。
    let missing = CompileWorker::new("/nonexistent/shiki");
    assert!(is_unavailable(&missing.compile(Purpose::Run, &["a"])[0]));
    assert!(is_unavailable(
        &fake("exit 1", LONG).compile(Purpose::Run, &["a"])[0]
    ));
}

#[test]
fn the_two_purposes_have_their_own_slots() {
    let worker = fake("exit 101", Duration::from_secs(3));
    let slot = worker.check_slots.acquire(Instant::now()).unwrap();
    assert!(is_unavailable(&worker.compile(Purpose::Check, &["a"])[0]));
    // 検証の空きが無くても実行は動く（子の終わり方がそのまま返る）。
    assert_eq!(
        worker.compile(Purpose::Run, &["a"])[0]
            .as_ref()
            .unwrap_err(),
        &CompileError::TooComplex
    );
    drop(slot);
    assert_eq!(
        worker.compile(Purpose::Check, &["a"])[0]
            .as_ref()
            .unwrap_err(),
        &CompileError::TooComplex
    );
}

#[test]
fn slots_go_to_waiters_in_order_and_waiting_is_bounded() {
    let slots = Slots::new(1);
    let deadline = Instant::now() + LONG;
    let waiting = || slots.state.lock().unwrap().waiting.len();
    let order = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        let held = slots.acquire(deadline).unwrap();
        for i in 0..MAX_WAITING {
            let (slots, order) = (&slots, &order);
            scope.spawn(move || {
                let _slot = slots.acquire(deadline).unwrap();
                order.lock().unwrap().push(i);
            });
            // 並んだ順を決めるため、1 人ずつ待ち始めたのを確かめる。
            while waiting() <= i {
                std::thread::yield_now();
            }
        }
        // 待つ数の上限に達したら、期限を待たずに断る。
        assert!(slots.acquire(deadline).is_none());
        assert!(Instant::now() < deadline);
        drop(held);
    });
    assert_eq!(*order.lock().unwrap(), (0..MAX_WAITING).collect::<Vec<_>>());
    // 期限で諦めた人は列に残らない。
    let held = slots.acquire(deadline).unwrap();
    assert!(slots.acquire(Instant::now()).is_none());
    assert_eq!(waiting(), 0);
    drop(held);
    assert!(slots.acquire(Instant::now()).is_some());
}

#[test]
fn nothing_to_compile_starts_no_child() {
    assert!(CompileWorker::new("/nonexistent/shiki")
        .compile(Purpose::Run, &[])
        .is_empty());
}

#[test]
fn the_child_answers_one_line_per_source_in_order() {
    let request = serde_json::to_vec(&[
        "function main() {\n  return 1;\n}",
        "function helper() { return 1; }",
    ])
    .unwrap();
    let mut out = Vec::new();
    compile_each(&request, &mut out).unwrap();
    // 改行を含む JS も 1 行に収まる。
    let replies: Vec<Reply> = out
        .split_inclusive(|b| *b == b'\n')
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 2);
    assert!(replies[0].as_ref().unwrap().contains("function main()"));
    assert_eq!(replies[1].as_ref().unwrap_err(), &CompileError::MissingMain);
    // 読めない依頼は誤りにする（親には Unavailable として伝わる）。
    assert!(compile_each(b"{", &mut Vec::new()).is_err());
}
