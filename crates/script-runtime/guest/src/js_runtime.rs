//! QuickJS（rquickjs）のコンテキストの組み立てと、JS の値・例外の文字列化。
//!
//! 以前は javy の `Runtime` を使っていた。javy の公開版が rquickjs 0.12 に留まり、QuickJS の修正
//! （RUSTSEC-2026-0709）を取り込めないので、使っていた分だけをここに持つ。**スクリプトから見える面
//! （グローバル・`console`・`Math.random`・例外の文言）は javy の既定の構成と同じにする**。変えると保存済みの
//! スクリプトの動きが変わる（`crates/script-runtime/tests/guest_compat_it.rs` が固定している）。

use std::io::Write;
use std::mem::ManuallyDrop;

use rquickjs::context::intrinsic;
use rquickjs::convert::Coerced;
use rquickjs::function::{Func, MutFn, Rest};
use rquickjs::{Context, Ctx, Error, FromJs, Function, Object, Runtime, String as JsString, Value};

/// JS のスタックの上限（バイト）。深い再帰が `RangeError` になる深さを決める。
const MAX_STACK_BYTES: usize = 256 * 1024;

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

/// `error.stack` への代入を、どんな値でも受け付けるようにする。
///
/// 以前の QuickJS では `stack` は書き換えられる自身のプロパティだった。0.15 の QuickJS は `Error.prototype` の
/// getter / setter で持ち、文字列以外の代入（`e.stack = undefined` など）で例外を投げるので、代入したら以前と
/// 同じ自身のプロパティになるようにする。
const ASSIGNABLE_ERROR_STACK: &str = r#"
(function () {
  var define = Object.defineProperty;
  var stack = Object.getOwnPropertyDescriptor(Error.prototype, 'stack');
  stack.set = function (value) {
    define(this, 'stack', { value: value, writable: true, enumerable: false, configurable: true });
  };
  define(Error.prototype, 'stack', stack);
})();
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
        runtime.set_max_stack_size(MAX_STACK_BYTES);
        let context = ManuallyDrop::new(Context::custom::<Intrinsics>(&runtime)?);
        context.with(|cx| -> rquickjs::Result<()> {
            // QuickJS の Math.random は時刻を種にする。ホストの時計は実行ごとに同じ値から始まるので、
            // 乱数の種（WASI の random_get）から作る。
            let math: Object<'_> = cx.globals().get("Math")?;
            math.set("random", Func::from(fastrand::f64))?;
            install_console(&cx)?;
            cx.eval::<(), _>(ASSIGNABLE_ERROR_STACK)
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
        None => anyhow::anyhow!(
            value_to_string(thrown).unwrap_or_else(|_| "Internal error".to_string())
        ),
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
/// 置き換えるので、先に 1 文字にまとめる。正しい UTF-8 に `ED A0..BF` の並びは現れない。
fn decode_wtf8_lossy(bytes: &[u8]) -> String {
    // ほとんどの文字列は正しい UTF-8。大きな `console.log` で fuel を使い切らないよう、先にまとめて写す。
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&first, tail)) = rest.split_first() {
        if let [0xED, 0xA0..=0xBF, 0x80..=0xBF, after @ ..] = rest {
            out.extend_from_slice("\u{FFFD}".as_bytes());
            rest = after;
        } else {
            out.push(first);
            rest = tail;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
