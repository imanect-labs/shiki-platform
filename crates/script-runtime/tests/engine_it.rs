//! script-runtime エンジンの結合テスト（Task 10.7 受け入れ条件）。
//!
//! 実 wasmtime＋vendored QuickJS ゲストで:
//! - 同期スタイル script が実行でき、`Shiki.*` が通常経路（host_fn）へ合流する
//! - 無限ループ/メモリ爆発が fuel/上限で強制中断される
//! - wasm 内からホスト関数以外の外界（fs/net）に到達できない（WASI 未付与）
//! - フレーム違反（未知 api）が実行破棄される（INV-4）
//! - コールドスタートが ms 級（スプレッドシート関数要件）

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use script_runtime::compile::compile;
use script_runtime::engine::{Limits, ScriptEngine, Termination};
use script_runtime::host::{HostCall, HostResponse};

/// storage.read だけ答えるテスト用 host_fn を作る。
fn echo_host() -> script_runtime::engine::HostFn {
    Box::new(|call: &HostCall| match call.api.as_str() {
        "storage.read" => {
            HostResponse::Ok(serde_json::json!({ "id": call.args["id"], "body": "hello" }))
        }
        "workflow.start" => HostResponse::Ok(serde_json::json!({ "runId": "r-1" })),
        other => HostResponse::Err {
            message: format!("unexpected api {other}"),
            code: "internal".into(),
            retryable: false,
        },
    })
}

fn run(
    src: &str,
    input: &str,
    limits: Limits,
    host: script_runtime::engine::HostFn,
) -> script_runtime::engine::ExecOutcome {
    let engine = ScriptEngine::new().expect("engine");
    let compiled = compile(src).expect("compile");
    engine.run("e1", &compiled.compiled_js, input, limits, host)
}

#[test]
fn runs_pure_script_and_returns_value() {
    let out = run(
        "function main(input) { return input.a + input.b; }",
        "{\"a\":2,\"b\":3}",
        Limits::default(),
        echo_host(),
    );
    assert!(out.ok, "{:?}", out.error);
    assert_eq!(out.value, Some(serde_json::json!(5)));
    assert_eq!(out.termination, Termination::Completed);
}

#[test]
fn shiki_hostcall_flows_through_host_fn() {
    let out = run(
        "function main(input) { var r = Shiki.storage.read(input.id); return r.body; }",
        "{\"id\":\"doc-1\"}",
        Limits::default(),
        echo_host(),
    );
    assert!(out.ok, "{:?}", out.error);
    assert_eq!(out.value, Some(serde_json::json!("hello")));
}

#[test]
fn shiki_log_is_captured() {
    let out = run(
        "function main() { Shiki.log.info('step 1'); Shiki.log.warn('careful'); return 1; }",
        "{}",
        Limits::default(),
        echo_host(),
    );
    assert!(out.ok);
    assert_eq!(out.logs, vec!["step 1".to_string(), "careful".to_string()]);
}

#[test]
fn infinite_loop_is_killed_by_fuel_or_epoch() {
    let limits = Limits {
        fuel: 50_000_000,
        epoch_deadline: Duration::from_secs(2),
        ..Limits::default()
    };
    let out = run(
        "function main() { while (true) {} }",
        "{}",
        limits,
        echo_host(),
    );
    assert!(!out.ok);
    assert!(
        matches!(out.termination, Termination::Fuel | Termination::Epoch),
        "無限ループは fuel/epoch で中断される: {:?}",
        out.termination
    );
}

#[test]
fn memory_explosion_is_bounded() {
    let limits = Limits {
        memory_bytes: 16 * 1024 * 1024,
        fuel: 5_000_000_000,
        ..Limits::default()
    };
    let out = run(
        "function main() { var a = []; for (var i = 0; i < 100000000; i++) { a.push(new Array(1000).fill(i)); } return a.length; }",
        "{}",
        limits,
        echo_host(),
    );
    // メモリ上限・fuel・epoch のいずれかで必ず中断され、成功しない。
    assert!(!out.ok, "メモリ爆発は成功してはならない: {:?}", out.value);
}

#[test]
fn no_fs_or_net_access() {
    // WASI を与えないため fetch/require/fs 等は存在しない → 参照時に例外。
    let out = run(
        "function main() { return typeof fetch + ',' + typeof require + ',' + typeof globalThis.process; }",
        "{}",
        Limits::default(),
        echo_host(),
    );
    assert!(out.ok, "{:?}", out.error);
    assert_eq!(
        out.value,
        Some(serde_json::json!("undefined,undefined,undefined")),
        "外界 API（fetch/require/process）は存在しない"
    );
}

#[test]
fn unknown_api_is_rejected_as_frame_violation() {
    // Shiki 経由ではないが、生の __shiki_hostcall で未知 api を投げてもフレーム検証で弾く。
    let out = run(
        "function main() { return __shiki_hostcall(JSON.stringify({ api: 'secrets.get', args: {} })); }",
        "{}",
        Limits::default(),
        echo_host(),
    );
    // フレーム違反は実行破棄（ok=false・termination=FrameViolation）か、
    // ゲストへ frame エラーが返り main がそれを返す（どちらでも「秘密は取れない」）。
    if out.ok {
        // ゲストが frame エラー応答をそのまま返した場合。
        let v = out.value.unwrap();
        let s = v.as_str().unwrap_or("");
        assert!(s.contains("frame") || s.contains("ok\":false"), "got {s}");
    } else {
        assert!(
            matches!(out.termination, Termination::FrameViolation(_)),
            "{:?}",
            out.termination
        );
    }
}

#[test]
fn shiki_fail_produces_error() {
    let out = run(
        "function main() { Shiki.fail('boom', { permanent: true }); }",
        "{}",
        Limits::default(),
        echo_host(),
    );
    assert!(!out.ok);
    let (msg, code, retryable) = out.error.unwrap();
    assert!(msg.contains("boom"), "{msg}");
    // 作成者が止めた失敗は設定の誤り（分類できない失敗にしない・BUG-137）。
    assert_eq!(code, script_runtime::SCRIPT_ERROR);
    assert!(!retryable, "permanent は非リトライ");
}

/// 決まった誤りだけを返す host_fn（呼ばれた api を問わない）。
fn failing_host(
    message: &'static str,
    code: &'static str,
    retryable: bool,
) -> script_runtime::engine::HostFn {
    Box::new(move |_call: &HostCall| HostResponse::Err {
        message: message.into(),
        code: code.into(),
        retryable,
    })
}

/// 前置き（`Shiki.data.*`）つきで 1 回実行する（ワークフローの script と同じ形）。
///
/// エンジンはテストのプロセス内で共有する（[`ScriptEngine::shared`]）。ゲストのコンパイルは最適化なしの
/// ビルドで 1 回 30〜50 秒かかり、ループで何度も呼ぶテストが毎回作り直すと CI の Rust ジョブの上限を超えた。
fn run_with_prelude(
    src: &str,
    host: script_runtime::engine::HostFn,
) -> script_runtime::engine::ExecOutcome {
    let engine = ScriptEngine::shared().expect("engine");
    let compiled = compile(src).expect("compile");
    let js = format!(
        "{}\n{}",
        script_runtime::prelude::workflow_prelude(),
        compiled.compiled_js
    );
    engine.run("e1", &js, "{}", Limits::default(), host)
}

/// 捕まえていないホスト呼び出しの誤りは、ホストが返した code・retryable・文のまま失敗になる（BUG-136・D-121）。
/// ゲストの `Shiki.*`（storage）と前置きの `Shiki.data.*` のどちらから投げても同じ。捕まえて同じ誤りを投げ直しても
/// ホストの誤りのまま。文にタブを含んでも（ゲストの封筒が JSON として崩れても）読める。
#[test]
fn uncaught_host_errors_keep_the_host_code() {
    let msg = "scope_ceiling 外の Shiki 呼び出し: storage.read";
    for src in [
        "function main() { return Shiki.storage.read('x'); }",
        "function main() { return Shiki.data.get('t', 'r'); }",
        "function main() { try { Shiki.storage.read('x'); } catch (e) { throw e; } }",
    ] {
        let out = run_with_prelude(src, failing_host(msg, "out_of_scope", false));
        assert!(!out.ok, "{src}");
        assert_eq!(
            out.error,
            Some((msg.to_string(), "out_of_scope".to_string(), false)),
            "{src}"
        );
    }
    let out = run_with_prelude(
        "function main() { return Shiki.storage.read('x'); }",
        failing_host("混んでいます\tしばらく待ってください", "unavailable", true),
    );
    assert_eq!(
        out.error,
        Some((
            "混んでいます\tしばらく待ってください".to_string(),
            "unavailable".to_string(),
            true
        ))
    );
}

/// 作成者が投げた誤り（throw・書き誤り・ホストの誤りの文を変えて投げ直したもの・code を名乗るもの）は
/// script_error（やり直さない）になる（BUG-137・D-121）。捕まえて続けた script は成功する。
#[test]
fn author_errors_are_script_errors() {
    for src in [
        "function main() { throw new Error('金額が負です'); }",
        "function main() { var a = null; return a.b; }",
        "function main() { throw 'str'; }",
        "function main() { try { Shiki.storage.read('x'); } catch (e) { throw new Error('読めません: ' + e.message); } }",
        "function main() { try { Shiki.storage.read('x'); } catch (e) { } throw { code: 'rate_limited', retryable: true }; }",
    ] {
        let out = run_with_prelude(src, failing_host("見つかりません", "not_found", false));
        assert!(!out.ok, "{src}");
        let (_msg, code, retryable) = out.error.clone().unwrap();
        assert_eq!(code, script_runtime::SCRIPT_ERROR, "{src}: {:?}", out.error);
        assert!(!retryable, "{src}");
    }
    let out = run_with_prelude(
        "function main() { try { Shiki.storage.read('x'); } catch (e) { return e.code; } }",
        failing_host("見つかりません", "not_found", false),
    );
    assert!(out.ok, "{:?}", out.error);
    assert_eq!(out.value, Some(serde_json::json!("not_found")));
}

#[test]
fn cold_start_is_sub_second() {
    // Module コンパイル込みでも 1 実行が十分速いこと（スプレッドシート関数要件の粗い担保）。
    let engine = ScriptEngine::new().expect("engine");
    let compiled = compile("function main(i){return i.n*2;}").expect("compile");
    let t = Instant::now();
    let out = engine.run(
        "e1",
        &compiled.compiled_js,
        "{\"n\":21}",
        Limits::default(),
        echo_host(),
    );
    let elapsed = t.elapsed();
    assert!(out.ok);
    assert_eq!(out.value, Some(serde_json::json!(42)));
    assert!(
        elapsed < Duration::from_millis(500),
        "1 実行が遅すぎる: {elapsed:?}"
    );
}

/// 上限の個別検証用: プロセス内共有のエンジンで実行する（ゲストのコンパイルは 1 テスト 1 回）。
///
/// エンジンの準備（ゲスト wasm のコンパイル）とスクリプトの変換は計測の前に済ませ、`engine.run` だけを
/// 別スレッドで `watchdog` の期限まで待つ。上限が効かなくなって実行が返らなくても、期限でテストを
/// 落とす（返らないスレッドはテストのプロセスの終了で消える）。戻り値は実行結果と、実行スレッドの中で
/// `engine.run` の直前と直後で測った所要（スレッドの起動や受信の待ちを含めない）。
fn run_shared(
    src: &str,
    limits: Limits,
    watchdog: Duration,
) -> (script_runtime::engine::ExecOutcome, Duration) {
    let engine = ScriptEngine::shared().expect("engine");
    let compiled = compile(src).expect("compile");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let started = Instant::now();
        let out = engine.run("e-limit", &compiled.compiled_js, "{}", limits, echo_host());
        let _ = tx.send((out, started.elapsed()));
    });
    rx.recv_timeout(watchdog).unwrap_or_else(|e| {
        panic!("{watchdog:?} 以内に実行が止まらなかった（上限が効いていない）: {e}")
    })
}

/// fuel・epoch のテストの期限。正常なら数秒で止まる（準備は計測に入らない）。
const LIMIT_WATCHDOG: Duration = Duration::from_secs(30);

#[test]
fn fuel_alone_stops_infinite_loop() {
    // epoch は十分長く、fuel だけが先に尽きる設定。fuel が効かなくなると期限（30 秒）で落ちる。
    let limits = Limits {
        fuel: 50_000_000,
        epoch_deadline: Duration::from_mins(10),
        ..Limits::default()
    };
    let (out, _) = run_shared(
        "function main() { while (true) {} }",
        limits,
        LIMIT_WATCHDOG,
    );
    assert!(!out.ok);
    assert_eq!(out.termination, Termination::Fuel, "{:?}", out.error);
}

#[test]
fn epoch_alone_stops_infinite_loop() {
    // fuel は事実上無限で、wall-clock（epoch）だけが中断できる設定。epoch が効かなくなると期限で落ちる。
    let limits = Limits {
        fuel: 1 << 62,
        epoch_deadline: Duration::from_secs(1),
        ..Limits::default()
    };
    let (out, elapsed) = run_shared(
        "function main() { while (true) {} }",
        limits,
        LIMIT_WATCHDOG,
    );
    assert!(!out.ok);
    assert_eq!(out.termination, Termination::Epoch, "{:?}", out.error);
    // 期限は共有ティッカの「次のティック」から数えるため、壁時計で厳密に 1 秒以上とは限らない。
    // 期限を無視してすぐ止まる回帰だけを捕まえる下限（期限の半分）にする。
    assert!(
        elapsed >= Duration::from_millis(500),
        "epoch の期限（1 秒）よりずっと前には止まらない: {elapsed:?}"
    );
}

#[test]
fn memory_limit_alone_rejects_what_a_larger_limit_allows() {
    // 約 32MB を確保する同じ処理を、十分な上限では成功させ、低い上限では拒否させる。
    // fuel・epoch は十分に取り、中断理由がそれらでないことも確かめる。
    let src = "function main() { var a = new Array(2000000).fill(1); return a.length; }";
    let roomy = Limits {
        memory_bytes: 256 * 1024 * 1024,
        fuel: 1 << 40,
        epoch_deadline: Duration::from_mins(2),
        ..Limits::default()
    };
    let (ok, _) = run_shared(src, roomy, Duration::from_mins(2));
    assert!(ok.ok, "十分な上限では成功する: {:?}", ok.error);
    assert_eq!(ok.value, Some(serde_json::json!(2_000_000)));

    let tight = Limits {
        memory_bytes: 16 * 1024 * 1024,
        ..roomy
    };
    let (out, _) = run_shared(src, tight, Duration::from_mins(2));
    assert!(!out.ok, "低い上限では成功しない: {:?}", out.value);
    // 上限で線形メモリを伸ばせないと、QuickJS の確保が失敗して JS の "out of memory" 例外になる
    // （wasm のトラップではなく、ゲストが正常に返す script_error）。トラップ・fuel・epoch・他の
    // スクリプトの誤りを合格にしないよう、この形だけを認める。
    let (message, code) = out
        .error
        .as_ref()
        .map(|e| (e.0.as_str(), e.1.as_str()))
        .unwrap_or_default();
    assert!(
        out.termination == Termination::Completed
            && code == "script_error"
            && message.starts_with("Error: out of memory"),
        "メモリ上限で止まる（JS の out of memory 例外）: {:?} {:?}",
        out.termination,
        out.error
    );
}
