//! QuickJS（rquickjs）のコンテキストの組み立てと、JS の値・例外の文字列化。
//!
//! 以前は javy の `Runtime` を使っていた。javy の公開版が rquickjs 0.12 に留まり、QuickJS の修正
//! （RUSTSEC-2026-0709）を取り込めないので、使っていた分だけをここに持つ。**スクリプトから見える面
//! （グローバル・`console`・`Math.random`・例外の文言）は javy の既定の構成と同じにする**。変えると保存済みの
//! スクリプトの動きが変わる（`crates/script-runtime/tests/guest_compat_it.rs` が固定している）。
//!
//! ランタイムの初期化・`Math.random` の登録・`console`・例外と値の文字列化は、javy 8.0.0
//! （<https://github.com/bytecodealliance/javy>・Apache-2.0 WITH LLVM-exception）の実装を移して書き換えたもの。
//! ライセンスの本文は `../LICENSE-javy` にある。

use std::io::Write;
use std::mem::ManuallyDrop;

use rquickjs::context::intrinsic;
use rquickjs::convert::Coerced;
use rquickjs::function::{Func, MutFn, Rest};
use rquickjs::{Context, Ctx, Error, FromJs, Function, Object, Runtime, String as JsString, Value};

/// スクリプトに見せる組み込み。`WeakRef`（`FinalizationRegistry` を含む）・`Performance`・`DOMException`
/// （`atob` / `btoa` を含む）は入れない。
type Intrinsics = (
    intrinsic::Date,
    intrinsic::Eval,
    intrinsic::RegExpCompiler,
    intrinsic::RegExp,
    intrinsic::Json,
    intrinsic::Proxy,
    intrinsic::MapSet,
    intrinsic::TypedArrays,
    intrinsic::Promise,
);

/// QuickJS 0.15 で増えた組み込みのメソッドを外す（有無で分岐するスクリプトの動きを変えない）。
const REMOVE_NEW_BUILTINS: &str = r#"
(function (proto) {
  delete proto.chunks;
  delete proto.windows;
  delete proto.includes;
  delete proto.join;
})(Iterator.prototype);
"#;

/// 1 つのコンテキストを持つ JS ランタイム。
pub struct JsRuntime {
    // wasm のインスタンスは 1 実行で捨てるので、後片付け（JS のヒープの解放）はしない。
    context: ManuallyDrop<Context>,
    _runtime: ManuallyDrop<Runtime>,
}

impl JsRuntime {
    pub fn new() -> anyhow::Result<Self> {
        let runtime = ManuallyDrop::new(Runtime::new()?);
        // メモリは wasm の線形メモリの上限で、寿命は 1 実行で区切るので、GC は回さない。
        runtime.set_gc_threshold(usize::MAX);
        // QuickJS の側ではスタックの深さを調べない。以前の QuickJS は wasi 向けでは調べておらず、尽きたら必ず wasm の
        // トラップで実行が止まった（捕まえられる `RangeError` にはならなかった）。上限は wasmtime と線形メモリの端が守る。
        runtime.set_max_stack_size(0);
        let context = ManuallyDrop::new(Context::custom::<Intrinsics>(&runtime)?);
        context.with(|cx| -> rquickjs::Result<()> {
            // javy と同じ実装（fastrand）にする。種は WASI の時計とスレッド ID から作られる。
            let math: Object<'_> = cx.globals().get("Math")?;
            math.set("random", Func::from(fastrand::f64))?;
            // 以前の QuickJS は初期化で時計を 1 回読んでいた。ホストの時計は読むたびに進むだけの擬似時計なので、
            // 同じ回数だけ進めて、`Date.now()` の値と `Math.random()` の列（時計が種）を以前と同じにする。
            std::hint::black_box(std::time::SystemTime::now());
            install_console(&cx)?;
            cx.eval::<(), _>(REMOVE_NEW_BUILTINS)?;
            crate::error_stack::install(&cx)
        })?;
        Ok(Self {
            context,
            _runtime: runtime,
        })
    }

    pub fn context(&self) -> &Context {
        &self.context
    }
}

/// `console.log` / `console.error` を入れる。
///
/// ホストは stdout / stderr を捨てる（残すログは `Shiki.log`）。それでも引数の文字列化は行う:
/// `toString` の副作用と、そこで投げた例外がスクリプトへ届くのを保つ。
fn install_console(cx: &Ctx<'_>) -> rquickjs::Result<()> {
    let console = Object::new(cx.clone())?;
    console.set("log", console_fn(cx, std::io::stdout())?)?;
    console.set("error", console_fn(cx, std::io::stderr())?)?;
    cx.globals().set("console", console)
}

fn console_fn<'js>(
    cx: &Ctx<'js>,
    mut stream: impl Write + 'static,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        cx.clone(),
        MutFn::new(move |args: Rest<Value<'_>>| -> rquickjs::Result<()> {
            for (i, arg) in args.into_inner().into_iter().enumerate() {
                if i != 0 {
                    write!(stream, " ")?;
                }
                write!(stream, "{}", value_to_string(arg)?)?;
            }
            writeln!(stream)?;
            Ok(())
        }),
    )
}

/// rquickjs の誤りを文にする。JS の例外なら、投げられた値を取り出す（`Error` ならスタックつき）。
pub fn from_js_error(cx: &Ctx<'_>, e: Error) -> anyhow::Error {
    if !e.is_exception() {
        return e.into();
    }
    let thrown = cx.catch();
    match thrown.clone().into_exception() {
        Some(exception) => anyhow::anyhow!("{exception}"),
        None => {
            anyhow::anyhow!(value_to_string(thrown).unwrap_or_else(|_| "Internal error".to_string()))
        }
    }
}

/// `String(value)` と同じ文字列にする（Symbol は `Symbol(説明)`）。
fn value_to_string(value: Value<'_>) -> rquickjs::Result<String> {
    if let Some(symbol) = value.as_symbol() {
        return Ok(match symbol.description()?.into_string() {
            Some(description) => format!("Symbol({})", to_string_lossy(description)?),
            None => "Symbol()".to_string(),
        });
    }
    let cx = value.ctx().clone();
    to_string_lossy(Coerced::<JsString>::from_js(&cx, value)?.0)
}

/// 不正な UTF-8（対になっていないサロゲート）を U+FFFD に置き換えて読む。
fn to_string_lossy(s: JsString<'_>) -> rquickjs::Result<String> {
    let cstring = s.to_cstring()?;
    Ok(decode_wtf8_lossy(cstring.as_bytes()))
}

/// QuickJS はサロゲートを 3 バイト（`ED A0..BF 80..BF`）で返す。Rust の lossy は 1 バイトずつ 3 文字に
/// 置き換えるので、1 文字にまとめる。正しい区間はまとめて写す（1 バイトずつ写すと、大きな `console.log` が
/// fuel を使い切る）。
fn decode_wtf8_lossy(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut rest = bytes;
    loop {
        let error = match std::str::from_utf8(rest) {
            Ok(valid) if out.is_empty() => return valid.to_owned(),
            Ok(valid) => {
                out.push_str(valid);
                return out;
            }
            Err(error) => error,
        };
        let (valid, invalid) = rest.split_at(error.valid_up_to());
        out.reserve(rest.len());
        // SAFETY: `valid_up_to` までは正しい UTF-8 だと `from_utf8` が確かめている。
        out.push_str(unsafe { std::str::from_utf8_unchecked(valid) });
        out.push(char::REPLACEMENT_CHARACTER);
        let skip = match invalid {
            [0xED, 0xA0..=0xBF, 0x80..=0xBF, ..] => 3,
            _ => error.error_len().unwrap_or(invalid.len()),
        };
        rest = &invalid[skip..];
    }
}
