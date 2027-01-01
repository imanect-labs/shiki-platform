//! ゲスト（QuickJS の wasm）を作り直しても、保存済みのスクリプトの動きが変わらないことを固定する。
//!
//! 期待値は javy 8.0.0（rquickjs 0.12.1）で作っていたゲストの実際の結果。エンジンやゲストを替えて落ちたら、
//! 期待値を書き換える前に、保存済みのスクリプトに影響しないかを確かめること。
//! スタックの行と桁・fuel の消費量は、QuickJS の版で変わるので見ない。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use script_runtime::compile::compile;
use script_runtime::engine::{ExecOutcome, Limits, ScriptEngine, Termination};
use script_runtime::host::HostResponse;
use serde_json::{json, Value};

/// 1 回実行する。
fn run(body: &str, limits: Limits) -> ExecOutcome {
    let engine = ScriptEngine::shared().expect("engine");
    let src = format!("function main(input) {{ {body} }}");
    let compiled = compile(&src).unwrap_or_else(|e| panic!("{src}: {e:?}"));
    engine.run(
        "compat",
        &compiled.compiled_js,
        r#"{"s":"あ😀"}"#,
        limits,
        Box::new(|_| HostResponse::Ok(Value::Null)),
    )
}

/// 1 回実行して、成功なら戻り値、失敗なら文の 1 行目（以降はスタック）を返す。
fn eval(body: &str) -> Result<Value, String> {
    let out = run(body, Limits::default());
    assert_eq!(out.termination, Termination::Completed, "{body}");
    if out.ok {
        return Ok(out.value.unwrap_or(Value::Null));
    }
    let (message, code, retryable) = out.error.expect("失敗なら error がある");
    assert_eq!(
        (code.as_str(), retryable),
        ("script_error", false),
        "{body}"
    );
    Err(message.lines().next().unwrap_or_default().to_string())
}

fn assert_values(cases: &[(&str, Value)]) {
    for (body, expected) in cases {
        assert_eq!(eval(body).as_ref(), Ok(expected), "{body}");
    }
}

fn assert_errors(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        assert_eq!(eval(body), Err((*expected).to_string()), "{body}");
    }
}

/// 1 本のテストにまとめる。nextest はテストごとに別プロセスで走らせ、そのたびにゲスト wasm のコンパイル
/// （最適化なしの CI で 30〜50 秒）が要るため。
#[test]
fn guest_behaves_the_same_after_rebuild() {
    error_stack_is_readable_and_assignable();
    default_stack_ignores_tampered_call_sites();
    exhausted_stack_always_stops_the_run();
    caught_errors_cost_no_more_fuel_than_before();
    globals_are_unchanged();
    console_keeps_its_shape_and_stringifies_arguments();
    thrown_values_keep_their_messages();
    engine_errors_keep_their_messages();
    dynamic_code_evaluation_stays_disabled();
    builtins_return_the_same_values();
    clearing_collections_while_iterating_is_safe();
}

/// スクリプトから見えるグローバルの一覧。増えても減っても落とす（`typeof x` で分岐するスクリプトの動きが変わる。
/// 増えるほうは、サンドボックスの中で使える機能が黙って広がることでもある）。
fn globals_are_unchanged() {
    let names = eval("return Object.getOwnPropertyNames(globalThis).sort().join(' ');").unwrap();
    assert_eq!(
        names.as_str().unwrap().split(' ').collect::<Vec<_>>(),
        [
            "AggregateError",
            "Array",
            "ArrayBuffer",
            "AsyncDisposableStack",
            "BigInt",
            "BigInt64Array",
            "BigUint64Array",
            "Boolean",
            "DataView",
            "Date",
            "DisposableStack",
            "Error",
            "EvalError",
            "Float16Array",
            "Float32Array",
            "Float64Array",
            "Function",
            "Infinity",
            "Int16Array",
            "Int32Array",
            "Int8Array",
            "InternalError",
            "Iterator",
            "JSON",
            "Map",
            "Math",
            "NaN",
            "Number",
            "Object",
            "Promise",
            "Proxy",
            "RangeError",
            "ReferenceError",
            "Reflect",
            "RegExp",
            "Set",
            "SharedArrayBuffer",
            "Shiki",
            "String",
            "SuppressedError",
            "Symbol",
            "SyntaxError",
            "TypeError",
            "URIError",
            "Uint16Array",
            "Uint32Array",
            "Uint8Array",
            "Uint8ClampedArray",
            "WeakMap",
            "WeakSet",
            "__shiki_hostcall",
            "console",
            "decodeURI",
            "decodeURIComponent",
            "encodeURI",
            "encodeURIComponent",
            "escape",
            "eval",
            "globalThis",
            "isFinite",
            "isNaN",
            "main",
            "parseFloat",
            "parseInt",
            "queueMicrotask",
            "undefined",
            "unescape",
        ]
    );
}

/// `console` は `log` と `error` だけ。出力は捨てられるが、引数の文字列化（副作用と例外）は起きる。
fn console_keeps_its_shape_and_stringifies_arguments() {
    assert_values(&[
        ("return Object.keys(console);", json!(["log", "error"])),
        (
            "return [console.log('a', 1, null, undefined, {}, [1, 2]), console.error('x'), console.log(Symbol('s')), \
             console.log('\\uD800'), console.log()].every(function (r) { return r === undefined; });",
            json!(true),
        ),
        (
            "var n = 0; var o = { toString: function () { n++; return 'x'; } }; console.log(o); console.error(o, o); return n;",
            json!(3),
        ),
        // 大きな出力でも既定の fuel に収まる。絵文字の途中で切れた文字（孤立サロゲート）が混じっても同じ。
        (
            "var s = 'x'.repeat(999999) + '😀'.slice(0, 1); for (var i = 0; i < 20; i++) { console.log(s); } return 1;",
            json!(1),
        ),
        (
            "for (var i = 0; i < 20; i++) { console.log('x'.repeat(1000000)); } return 1;",
            json!(1),
        ),
    ]);
    assert_errors(&[
        ("console.warn('x');", "Error: not a function"),
        (
            "console.log({ toString: function () { throw new Error('in toString'); } });",
            "Error: in toString",
        ),
        ("console.log(Object.create(null));", "Error: toPrimitive"),
    ]);
}

/// 投げた値がそのまま失敗の文になる（`Error` 以外も）。
fn thrown_values_keep_their_messages() {
    assert_errors(&[
        ("throw 'str';", "str"),
        ("throw 42;", "42"),
        ("throw null;", "null"),
        ("throw undefined;", "undefined"),
        ("throw Symbol('sym');", "Symbol(sym)"),
        ("throw Symbol();", "Symbol()"),
        ("throw { code: 'x', message: 'm' };", "[object Object]"),
        ("throw Object.create(null);", "Internal error"),
        // 対になっていないサロゲートは 1 文字の U+FFFD になる。
        ("throw 'a\\uD800b';", "a\u{FFFD}b"),
        ("throw new Error('a\\uD800b');", "Error:"),
        ("throw new Error('金額が負です');", "Error: 金額が負です"),
        ("throw new TypeError('t');", "Error: t"),
        ("throw new Error();", "Error: "),
    ]);
}

/// `stack` は書き換えられる自身のプロパティ。明示的に作った例外でも、組み込みが投げた例外でも同じ。
fn error_stack_is_readable_and_assignable() {
    assert_values(&[
        (
            "try { null.x; } catch (e) { return [typeof e.stack, e.stack.length > 0, JSON.stringify(e), Object.keys(e)]; }",
            json!(["string", true, "{}", []]),
        ),
        (
            "var e = new Error('m'); e.stack = undefined; return [e.stack === undefined, e.hasOwnProperty('stack'), Object.keys(e)];",
            json!([true, true, []]),
        ),
        (
            "try { null.x; } catch (e) { e.stack = 1; var a = e.stack; e.stack = 's'; return [a, e.stack, typeof new Error('n').stack]; }",
            json!([1, "s", "string"]),
        ),
        (
            "function probe(e) { var d = Object.getOwnPropertyDescriptor(e, 'stack'); \
               var r = [Object.getOwnPropertyNames(e), typeof d.value, d.writable, d.enumerable, d.configurable, typeof new Proxy(e, {}).stack, \
                 typeof JSON.parse(JSON.stringify(e, Object.getOwnPropertyNames(e))).stack]; \
               Object.seal(e); e.stack = 's'; r.push(e.stack); Object.freeze(e); r.push(Reflect.set(e, 'stack', 't'), e.stack); return r; } \
             var made = new Error('m'), thrown; try { null.x; } catch (e) { thrown = e; } return [probe(made), probe(thrown)];",
            json!([
                [["message", "stack"], "string", true, false, true, "string", "string", "s", false, "s"],
                [["message", "stack"], "string", true, false, true, "string", "string", "s", false, "s"]
            ]),
        ),
        (
            "var e = new Error('m'), p = new Error('p'); Object.setPrototypeOf(p, null); \
             return [delete e.stack, typeof e.stack, 'stack' in Error.prototype, typeof p.stack];",
            json!([true, "undefined", false, "string"]),
        ),
        (
            "class E extends Error { get stack() { return 'mine'; } } return new E('a').stack === 'mine';",
            json!(false),
        ),
        // 行と桁を除いたスタックの形（スクリプトの関数・組み込みの関数・構文の誤りの位置）。
        (
            "function f() { [1].map(function () { JSON.parse('{bad'); }); } \
             try { f(); } catch (e) { return e.stack.replace(/:\\d+/g, '').split('\\n'); }",
            json!([
                "    at <input>",
                "    at parse (native)",
                "    at <anonymous> (eval_script)",
                "    at map (native)",
                "    at f (eval_script)",
                "    at main (eval_script)",
                "    at <anonymous> (eval_script)",
                "    at <eval> (eval_script)",
                ""
            ]),
        ),
        (
            "var before = typeof Error.prepareStackTrace; \
             Error.prepareStackTrace = function (e, sites) { return [e.message, sites[0].getFunctionName()]; }; \
             var custom = new Error('m').stack; Error.prepareStackTrace = undefined; \
             var o = {}; Error.captureStackTrace(o); return [before, custom, typeof new Error('m').stack, typeof o.stack];",
            json!(["undefined", ["m", "main"], "string", "string"]),
        ),
        (
            "class E extends Error { constructor(m) { super(m); this.stack = null; } } return [new E('a').stack, new E('a').message];",
            json!([null, "a"]),
        ),
    ]);
    assert_errors(&[(
        "var e = new Error('m'); e.stack = undefined; throw e;",
        "Error: m",
    )]);
}

/// スクリプトがコールサイトのメソッドを消したり差し替えたりしても、既定の整形に戻せば `stack` は元どおり作られる。
fn default_stack_ignores_tampered_call_sites() {
    for method in [
        "getFunctionName",
        "getFileName",
        "getLineNumber",
        "getColumnNumber",
        "getFunction",
        "isNative",
    ] {
        for tamper in [
            format!("delete proto.{method};"),
            format!("proto.{method} = function () {{ throw new Error('tampered'); }};"),
        ] {
            let body = format!(
                "var proto; Error.prepareStackTrace = function (e, sites) {{ proto = Object.getPrototypeOf(sites[0]); }}; \
                 new Error('a'); {tamper} Error.prepareStackTrace = undefined; \
                 var target = {{}}, thrown; Error.captureStackTrace(target); \
                 try {{ JSON.parse('{{'); }} catch (e) {{ thrown = e; }} \
                 return [new Error('b').stack, target.stack, thrown.stack].map(function (s) {{ return s.split(/[:\\n]/)[0]; }});"
            );
            let at_main = "    at main (eval_script";
            assert_eq!(
                eval(&body),
                Ok(json!([at_main, at_main, "    at <input>"])),
                "{tamper}"
            );
        }
    }
}

/// スタックが尽きたら実行ごと止まる。スクリプトが `try` で捕まえて続けることはできない（以前の QuickJS も同じ）。
fn exhausted_stack_always_stops_the_run() {
    let wide = (0..200)
        .map(|i| format!("v{i} = n"))
        .collect::<Vec<_>>()
        .join(", ");
    for body in [
        "function f() { f(); } try { f(); } catch (e) { return [e.name, e.message, typeof e.stack]; }".to_string(),
        "function f() { return f() + 1; } return f();".to_string(),
        "function f(n) { return [n].map(f); } try { f(0); } catch (e) { return e.name; }".to_string(),
        "var o = { toString: function () { return '' + o; } }; try { return String(o); } catch (e) { return e.name; }".to_string(),
        // 1 段が大きい関数（線形メモリのスタックが先に尽きる）。
        format!("function f(n) {{ var {wide}; return f(n + 1) + v199; }} try {{ f(0); }} catch (e) {{ return e.name; }}"),
    ] {
        let out = run(&body, Limits::default());
        assert!(!out.ok, "{body}: {:?}", out.value);
        assert!(
            matches!(out.termination, Termination::Trap(_)),
            "{body}: {:?}",
            out.termination
        );
    }
}

/// 例外を 1 件ずつ捕まえて数える検証の費用（fuel）が、以前のゲストより増えない。
///
/// ミニアプリの関数の上限は 5 億で、以前のゲストで上限近くまで使っていた処理は、例外 1 回の費用が増えると止まる。
/// 上限は以前のゲストの実測（4.331 億）のすぐ上に置く。例外の費用が約 15% 増えていた版は 4.973 億で、ここで落ちる。
fn caught_errors_cost_no_more_fuel_than_before() {
    let limits = Limits {
        fuel: 440_000_000,
        ..Limits::default()
    };
    let out = run(
        "var rows = [], bad = 0; for (var i = 0; i < 8500; i++) { rows.push('{' + i); } \
         for (var j = 0; j < rows.length; j++) { try { JSON.parse(rows[j]); } catch (e) { bad++; } } return bad;",
        limits,
    );
    assert_eq!(out.termination, Termination::Completed);
    assert_eq!(out.value, Some(json!(8500)));
}

/// 組み込みが投げる例外の文（作成者に見せる・AI が直すときの手がかりになる）。
fn engine_errors_keep_their_messages() {
    assert_errors(&[
        (
            "var a = null; return a.b;",
            "Error: cannot read property 'b' of null",
        ),
        (
            "var a = {}; a.b.c = 1;",
            "Error: cannot set property 'c' of undefined",
        ),
        ("return a.b;", "Error: a is not defined"),
        ("var a = {}; a.f();", "Error: not a function"),
        ("const a = 1; a = 2;", "Error: 'a' is read-only"),
        ("undeclared = 1;", "Error: undeclared is not defined"),
        (
            "JSON.parse('{bad');",
            "Error: Expected property name or '}' in JSON at position 1 (line 1 column 2)",
        ),
        ("JSON.parse('');", "Error: Unexpected end of JSON input"),
        (
            "var a = {}; a.a = a; return a;",
            "Error: circular reference",
        ),
        (
            "return { b: 10n };",
            "Error: BigInt are forbidden in JSON.stringify",
        ),
        ("return new RegExp('(');", "Error: expecting ')'"),
        (
            "return decodeURIComponent('%');",
            "Error: expecting hex digit",
        ),
    ]);
}

fn dynamic_code_evaluation_stays_disabled() {
    let disabled = "Error: dynamic code evaluation is disabled";
    assert_errors(&[
        ("return eval('1');", disabled),
        ("return new Function('return 1')();", disabled),
        (
            "return (function () {}).constructor('return 1')();",
            disabled,
        ),
    ]);
}

fn builtins_return_the_same_values() {
    assert_values(&[
        ("return [input.s, input.s.length, Array.from(input.s).length];", json!(["あ😀", 3, 2])),
        ("return [undefined, NaN, -0, function () {}];", json!([null, null, 0, null])),
        ("return undefined;", Value::Null),
        ("return this === undefined;", json!(true)),
        (
            "return Object.getOwnPropertyNames(Iterator.prototype).sort();",
            json!([
                "constructor", "drop", "every", "filter", "find", "flatMap", "forEach", "map", "reduce", "some",
                "take", "toArray"
            ]),
        ),
        // ホストの時計は読むたびに 1ms 進む擬似時計で、乱数の種にもなる。どちらも毎回同じ値になる。
        (
            "return [Math.random(), Math.random(), Date.now(), new Date().getTime()];",
            json!([0.431_145_678_815_886_6, 0.141_342_045_790_990_02, 3, 4]),
        ),
        (
            "return [Date.now(), Math.random(), Date.now()];",
            json!([2, 0.025_827_876_239_916_9, 4]),
        ),
        (
            "var a = Math.random(), b = Math.random(); return a !== b && a >= 0 && a < 1 && b >= 0 && b < 1;",
            json!(true),
        ),
        (
            "return [new Date(0).toISOString(), new Date(2026, 0, 2, 3, 4, 5).getTime(), new Date(0).toString(), \
             new Date(0).toLocaleDateString(), new Date(0).toLocaleString(), new Date('x').getTime()];",
            json!([
                "1970-01-01T00:00:00.000Z",
                1_767_323_045_000_i64,
                "Thu Jan 01 1970 00:00:00 GMT+0000",
                "01/01/1970",
                "01/01/1970, 12:00:00 AM",
                null
            ]),
        ),
        (
            "return JSON.stringify({ a: [1, undefined, null], b: undefined, c: '\\uD800', d: new Date(0) });",
            json!(r#"{"a":[1,null,null],"c":"\ud800","d":"1970-01-01T00:00:00.000Z"}"#),
        ),
        ("return JSON.parse('{\"a\":1e400}').a === Infinity;", json!(true)),
        (
            "return ['2026-01'.match(/(?<y>\\d+)-/).groups.y, 'xあ'.match(/\\p{Script=Hiragana}/u)[0], \
             'ab'.match(/(?<=a)b/)[0], 'a,b;c'.split(/[,;]/), 'aXbX'.replaceAll('X', '-')];",
            json!(["2026", "あ", "b", ["a", "b", "c"], "a-b-"]),
        ),
        (
            "return [0.1 + 0.2, (1.005).toFixed(2), (1234567.891).toLocaleString(), String(1e21), (25).toPrecision(1)];",
            json!([0.1 + 0.2, "1.00", "1234567.891", "1e+21", "3e+1"]),
        ),
        (
            "return [[10, 9, 1].sort(), [3, 1].toSorted(), ['b', 'a', 'あ', 'ア'].sort(function (a, b) { return a.localeCompare(b); }), \
             Object.groupBy([1, 2, 3], function (x) { return x % 2 ? 'o' : 'e'; })];",
            json!([[1, 10, 9], [1, 3], ["a", "b", "あ", "ア"], { "o": [1, 3], "e": [2] }]),
        ),
        (
            "return [new Uint8Array([1, 300]).join(), (2n ** 64n).toString(), \
             new Proxy({}, { get: function (_, k) { return k; } }).z, escape('あ'), encodeURIComponent('あ/')];",
            json!(["1,44", "18446744073709551616", "z", "%u3042", "%E3%81%82%2F"]),
        ),
        ("function f(x, y) { return x + y; } return [f.name, f.length, f.toString().slice(0, 16)];", json!(["f", 2, "function f(x, y)"])),
        // 溜まったジョブ（Promise・microtask）は回さない。
        (
            "var log = []; Promise.resolve(1).then(function () { log.push('then'); }); \
             queueMicrotask(function () { log.push('micro'); }); return log;",
            json!([]),
        ),
        ("Promise.reject(new Error('r')); return Promise.resolve(1);", json!({})),
        // 以前のゲストで通っていた深さの再帰（上限は順に 955・955・334 段）。
        ("function f(n) { return n === 0 ? 0 : 1 + f(n - 1); } return f(950);", json!(950)),
        (
            "var o = { f: function (n, a, b, c) { var x = n, y = a; return n === 0 ? 0 : 1 + this.f(n - 1, x, y, c); } }; \
             return o.f(950, 1, 2, 3);",
            json!(950),
        ),
        (
            "function f(n) { return n === 0 ? 0 : 1 + [n - 1].map(f)[0]; } return f(330);",
            json!(330),
        ),
    ]);
}

/// RUSTSEC-2026-0709 で直った経路（反復中の `Map` / `Set` の `clear`）を通っても壊れない。
fn clearing_collections_while_iterating_is_safe() {
    assert_values(&[
        (
            "var m = new Map([[1, 1], [2, 2]]), o = []; \
             m.forEach(function (v, k) { o.push(k); if (k === 1) { m.clear(); m.set(3, 3); } }); return o;",
            json!([1, 3]),
        ),
        (
            "var s = new Set([1, 2]), o = []; \
             for (var x of s) { o.push(x); if (x === 1) { s.clear(); s.add(3); } } return [o, s.size];",
            json!([[1, 3], 1]),
        ),
    ]);
}
