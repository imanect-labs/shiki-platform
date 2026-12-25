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

/// 例外の `stack` を、以前の QuickJS と同じ「書き換えられる自身のプロパティ」にする。
///
/// 0.15 の QuickJS は `stack` を `Error.prototype` の getter / setter で持つ。封印した例外や文字列以外の値の代入が
/// 失敗し、`Object.getOwnPropertyNames(e)` にも出ない。QuickJS はスタックを記録するたびに（組み込みが投げる例外でも）
/// `Error.prepareStackTrace` を呼ぶので、そこで自身のプロパティを作り、`Error.prototype` の側は消す。
/// 文の組み立ては `quickjs.c` の `build_backtrace` と同じ形にする。スクリプトが設定した `Error.prepareStackTrace` は、
/// 以前と同じく、読むとその値が返り、関数なら戻り値が `stack` になる。
const OWN_ERROR_STACK: &str = r#"
(function () {
  var ErrorCtor = Error;
  var isError = Error.isError;
  var hasOwn = Object.hasOwn;
  var define = Object.defineProperty;
  var call = Reflect.apply;
  var prepare = Object.getOwnPropertyDescriptor(Error, 'prepareStackTrace');
  var custom;

  // 例外のたびに通るので、呼び出しとオブジェクトの生成を減らしてある（スクリプトの fuel を使う）。
  var own = { __proto__: null, value: undefined, writable: true, enumerable: false, configurable: true };

  // 深さごとに、前に組み立てた 1 行。ループの中で繰り返し投げられる例外は、同じ行がほとんどになる。
  var lines = { __proto__: null };

  function format(sites) {
    var text = '';
    for (var i = 0; i < sites.length; i++) {
      var site = sites[i];
      var name = site.getFunctionName();
      var file = site.getFileName();
      var line = file === null ? null : site.getLineNumber();
      var column = line === null ? null : site.getColumnNumber();
      // 先頭だけは、構文の誤りの位置（関数の無い行）のことがある。
      var bare = i === 0 && name === null && file !== null && site.getFunction() === null;
      var last = lines[i];
      if (last === undefined || last.name !== name || last.line !== line || last.column !== column
          || last.file !== file || last.bare !== bare) {
        var where = line === null ? file : file + ':' + line + ':' + column;
        last = {
          name: name, file: file, line: line, column: column, bare: bare,
          text: bare ? '    at ' + where + '\n'
            : '    at ' + (name === null ? '<anonymous>' : name) + ' (' + (file === null ? 'native' : where) + ')\n'
        };
        lines[i] = last;
      }
      text += last.text;
    }
    return text;
  }

  call(prepare.set, ErrorCtor, [function (error, sites) {
    var stack;
    if (typeof custom === 'function') {
      try { stack = call(custom, ErrorCtor, [error, sites]); } catch (e) { stack = null; }
    } else if (typeof error !== 'object' && typeof error !== 'function') {
      // throw 'x' のような、stack を持てない値。
      return '';
    } else {
      stack = format(sites);
    }
    if (isError(error) && !hasOwn(error, 'stack')) {
      own.value = stack;
      define(error, 'stack', own);
      own.value = undefined;
    }
    // Error.captureStackTrace は戻り値を対象の stack にする。
    return stack;
  }]);
  define(ErrorCtor, 'prepareStackTrace', {
    __proto__: null,
    get: function () { return custom; },
    set: function (value) { custom = value; },
    enumerable: prepare.enumerable,
    configurable: prepare.configurable,
  });
  delete ErrorCtor.prototype.stack;
})();
"#;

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
            cx.eval::<(), _>(OWN_ERROR_STACK)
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
