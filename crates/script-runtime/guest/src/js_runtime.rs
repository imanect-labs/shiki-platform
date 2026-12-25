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

use std::fmt::Write as _;
use std::io::Write;
use std::mem::ManuallyDrop;

use rquickjs::atom::PredefinedAtom;
use rquickjs::context::intrinsic;
use rquickjs::convert::Coerced;
use rquickjs::function::{Func, MutFn, Rest};
use rquickjs::object::Property;
use rquickjs::{
    qjs, Array, Context, Ctx, Error, FromJs, Function, Object, Runtime, String as JsString, Value,
};

/// JS のスタックの上限（バイト・線形メモリの側）。
///
/// 以前は 256KiB だったが、QuickJS 0.15 は 1 段あたりの消費が増え、以前通っていた深さの再帰がここで止まる。
/// その分だけ広げる（wasm のスタック全体は 1MiB）。ホストの側の上限は `engine.rs` の `MAX_WASM_STACK`。
const MAX_STACK_BYTES: usize = 384 * 1024;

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

/// 例外の `stack` を、以前の QuickJS と同じ「書き換えられる自身のプロパティ」にする。
///
/// 0.15 の QuickJS は `stack` を `Error.prototype` の getter / setter で持つ。封印した例外や文字列以外の値の代入が
/// 失敗し、`Object.getOwnPropertyNames(e)` にも出ない。QuickJS はスタックを記録するたびに（組み込みが投げる例外でも）
/// `Error.prepareStackTrace` を呼ぶので、そこで自身のプロパティを作り、`Error.prototype` の側は消す。
/// 例外のたびに通るので、既定の処理は Rust（[`record_stack`]）で行う。スクリプトが設定した
/// `Error.prepareStackTrace` は、以前と同じく、読むとその値が返り、関数なら戻り値が `stack` になる。
const OWN_ERROR_STACK: &str = r#"
(function (recordStack) {
  var ErrorCtor = Error;
  var isError = Error.isError;
  var hasOwn = Object.hasOwn;
  var define = Object.defineProperty;
  var call = Reflect.apply;
  var prepare = Object.getOwnPropertyDescriptor(Error, 'prepareStackTrace');
  var custom;

  function recordCustomStack(error, sites) {
    var stack;
    try { stack = call(custom, ErrorCtor, [error, sites]); } catch (e) { stack = null; }
    if (isError(error) && !hasOwn(error, 'stack')) {
      define(error, 'stack', { __proto__: null, value: stack, writable: true, enumerable: false, configurable: true });
    }
    return stack;
  }

  call(prepare.set, ErrorCtor, [recordStack]);
  define(ErrorCtor, 'prepareStackTrace', {
    __proto__: null,
    get: function () { return custom; },
    set: function (value) {
      custom = value;
      call(prepare.set, ErrorCtor, [typeof value === 'function' ? recordCustomStack : recordStack]);
    },
    enumerable: prepare.enumerable,
    configurable: prepare.configurable,
  });
  delete ErrorCtor.prototype.stack;
})
"#;

fn install_own_error_stack(cx: &Ctx<'_>) -> rquickjs::Result<()> {
    let install: Function<'_> = cx.eval(OWN_ERROR_STACK)?;
    install.call((Function::new(cx.clone(), record_stack)?,))
}

/// `Error.prepareStackTrace` の既定の処理。`quickjs.c` の `build_backtrace` と同じ形の文を作り、例外の `stack` にする。
///
/// 戻り値は `Error.captureStackTrace` が対象の `stack` にする。
fn record_stack<'js>(
    cx: Ctx<'js>,
    error: Value<'js>,
    sites: Array<'js>,
) -> rquickjs::Result<Value<'js>> {
    // `throw 'x'` のような、stack を持てない値。
    if !error.is_object() {
        return JsString::from_str(cx, "").map(JsString::into_value);
    }
    let stack = JsString::from_str(cx.clone(), &format_stack(&sites)?)?.into_value();
    if let Some(error) = error.as_object().filter(|_| error.is_error()) {
        if !has_own(error, PredefinedAtom::Stack)? {
            error.prop(
                PredefinedAtom::Stack,
                Property::from(stack.clone()).writable().configurable(),
            )?;
        }
    }
    Ok(stack)
}

fn format_stack(sites: &Array<'_>) -> rquickjs::Result<String> {
    let mut text = String::with_capacity(256);
    let Some(first) = sites.iter::<Object<'_>>().next().transpose()? else {
        return Ok(text);
    };
    let function_name: Function<'_> = first.get("getFunctionName")?;
    let file_name: Function<'_> = first.get("getFileName")?;
    let line_number: Function<'_> = first.get("getLineNumber")?;
    let column_number: Function<'_> = first.get("getColumnNumber")?;
    for (i, site) in sites.iter::<Object<'_>>().enumerate() {
        let site = site?;
        let name = call_method(&function_name, &site)?.into_string();
        let file = call_method(&file_name, &site)?.into_string();
        text.push_str("    at ");
        // 先頭だけは、構文の誤りの位置（関数の無い行）のことがある。
        let bare = i == 0
            && name.is_none()
            && file.is_some()
            && call_method(&site.get("getFunction")?, &site)?.is_null();
        if !bare {
            match name {
                Some(name) => push_js_string(&mut text, name)?,
                None => text.push_str("<anonymous>"),
            }
            text.push_str(" (");
        }
        match file {
            Some(file) => {
                push_js_string(&mut text, file)?;
                if let Some(line) = call_method(&line_number, &site)?.as_int() {
                    let column = call_method(&column_number, &site)?.as_int();
                    // String への書き込みは失敗しない。
                    let _ = write!(text, ":{line}:{}", column.unwrap_or_default());
                }
            }
            None => text.push_str("native"),
        }
        text.push_str(if bare { "\n" } else { ")\n" });
    }
    Ok(text)
}

/// 引数なしのメソッドを呼ぶ。例外のたびに何度も通るので、引数を組み立てる `Function::call` を使わない。
fn call_method<'js>(method: &Function<'js>, this: &Object<'js>) -> rquickjs::Result<Value<'js>> {
    let cx = method.ctx();
    // SAFETY: 生きているコンテキストと、その関数・オブジェクトを渡す。引数は 0 個。戻り値の所有権は Value に渡す。
    unsafe {
        let result = qjs::JS_Call(
            cx.as_raw().as_ptr(),
            method.as_raw(),
            this.as_raw(),
            0,
            std::ptr::null_mut(),
        );
        if qjs::JS_IsException(result) {
            return Err(Error::Exception);
        }
        Ok(Value::from_raw(cx.clone(), result))
    }
}

fn push_js_string(out: &mut String, s: JsString<'_>) -> rquickjs::Result<()> {
    out.push_str(&to_string_lossy(s)?);
    Ok(())
}

/// 自身のプロパティがあるか（プロトタイプは見ない）。
fn has_own<'js>(object: &Object<'js>, key: PredefinedAtom) -> rquickjs::Result<bool> {
    let cx = object.ctx();
    // SAFETY: 生きているコンテキストと、そのオブジェクトを渡す。atom は QuickJS が持つ定数。記述子に NULL を渡すと
    // 有無だけを返す。
    let found = unsafe {
        qjs::JS_GetOwnProperty(
            cx.as_raw().as_ptr(),
            std::ptr::null_mut(),
            object.as_raw(),
            key as qjs::JSAtom,
        )
    };
    if found < 0 {
        return Err(Error::Exception);
    }
    Ok(found == 1)
}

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
        runtime.set_max_stack_size(MAX_STACK_BYTES);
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
            install_own_error_stack(&cx)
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
