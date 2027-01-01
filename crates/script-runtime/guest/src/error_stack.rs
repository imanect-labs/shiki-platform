//! 例外の `stack` を、以前の QuickJS と同じ「書き換えられる自身のプロパティ」にする。
//!
//! 0.15 の QuickJS は `stack` を `Error.prototype` の getter / setter で持つ。封印した例外や文字列以外の値の代入が
//! 失敗し、`Object.getOwnPropertyNames(e)` にも出ない。QuickJS はスタックを記録するたびに（組み込みが投げる例外でも）
//! `Error.prepareStackTrace` を呼ぶので、そこで自身のプロパティを作り、`Error.prototype` の側は消す。
//! スクリプトが設定した `Error.prepareStackTrace` は、以前と同じく、読むとその値が返り、関数なら戻り値が `stack` になる。
//!
//! 例外のたびに通り、スクリプトの fuel を使うので、rquickjs の変換を挟まず QuickJS の C API を直に使う。

use std::ffi::{c_int, c_void};

use rquickjs::atom::PredefinedAtom;
use rquickjs::{qjs, Ctx, Error, Function, Value};

/// フックの取り付け。引数は、既定のフックと、スクリプトの関数を包むフックを作る関数。
///
/// 既定の整形が使うコールサイトのメソッドは、スクリプトが動く前に取り出しておく（後から書き換えられても使わない）。
const INSTALL: &str = r#"
(function (defaultHook, customHook) {
  var ErrorCtor = Error;
  var define = Object.defineProperty;
  var call = Reflect.apply;
  var prepare = Object.getOwnPropertyDescriptor(Error, 'prepareStackTrace');
  var site;
  call(prepare.set, ErrorCtor, [function (error, sites) { site = sites[0]; }]);
  new ErrorCtor();
  var record = defaultHook(site.getFunctionName, site.getFileName, site.getLineNumber, site.getColumnNumber,
    site.getFunction);
  site = undefined;
  call(prepare.set, ErrorCtor, [record]);

  var custom;
  define(ErrorCtor, 'prepareStackTrace', {
    get: function () { return custom; },
    set: function (value) {
      custom = value;
      call(prepare.set, ErrorCtor, [typeof value === 'function' ? customHook(value, ErrorCtor) : record]);
    },
    enumerable: prepare.enumerable,
    configurable: prepare.configurable,
  });
  delete ErrorCtor.prototype.stack;
})
"#;

pub fn install(cx: &Ctx<'_>) -> rquickjs::Result<()> {
    let install: Function<'_> = cx.eval(INSTALL)?;
    install.call((
        Function::new(cx.clone(), default_hook)?,
        Function::new(cx.clone(), custom_hook)?,
    ))
}

/// コールサイトの組み込みのメソッド。
struct SiteMethods {
    function_name: qjs::JSValue,
    file_name: qjs::JSValue,
    line_number: qjs::JSValue,
    column_number: qjs::JSValue,
    function: qjs::JSValue,
}

/// スクリプトが `Error.prepareStackTrace` に設定した関数。
struct Custom {
    function: qjs::JSValue,
    error_ctor: qjs::JSValue,
}

fn default_hook<'js>(
    cx: Ctx<'js>,
    function_name: Value<'js>,
    file_name: Value<'js>,
    line_number: Value<'js>,
    column_number: Value<'js>,
    function: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    let methods = SiteMethods {
        function_name: retain(&function_name),
        file_name: retain(&file_name),
        line_number: retain(&line_number),
        column_number: retain(&column_number),
        function: retain(&function),
    };
    new_hook(cx, record_default, methods)
}

fn custom_hook<'js>(
    cx: Ctx<'js>,
    function: Value<'js>,
    error_ctor: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    let custom = Custom {
        function: retain(&function),
        error_ctor: retain(&error_ctor),
    };
    new_hook(cx, record_custom, custom)
}

/// 参照を 1 つ増やして生の値を取り出す。解放はしない（ランタイムは実行の終わりに wasm ごと捨てる）。
fn retain(value: &Value<'_>) -> qjs::JSValue {
    // SAFETY: 生きているコンテキストの値を複製する。
    unsafe { qjs::JS_DupValue(value.ctx().as_raw().as_ptr(), value.as_raw()) }
}

type Hook = unsafe extern "C" fn(
    *mut qjs::JSContext,
    qjs::JSValue,
    c_int,
    *mut qjs::JSValue,
    c_int,
    *mut c_void,
) -> qjs::JSValue;

/// `state` を持つ C の関数を JS の値にする。
fn new_hook<T>(cx: Ctx<'_>, hook: Hook, state: T) -> rquickjs::Result<Value<'_>> {
    let state = Box::into_raw(Box::new(state)).cast::<c_void>();
    // SAFETY: state は解放しないので、フックが呼ばれる間は必ず有効。戻り値の所有権は Value に渡す。
    unsafe {
        let function = qjs::JS_NewCClosure(
            cx.as_raw().as_ptr(),
            Some(hook),
            c"".as_ptr(),
            None,
            2,
            0,
            state,
        );
        if qjs::JS_IsException(function) {
            return Err(Error::Exception);
        }
        Ok(Value::from_raw(cx, function))
    }
}

/// 既定の整形。戻り値は `Error.captureStackTrace` が対象の `stack` にする。
///
/// # Safety
/// [`new_hook`] で `SiteMethods` と組にし、QuickJS が `(error, sites)` を渡して呼ぶこと。
unsafe extern "C" fn record_default(
    ctx: *mut qjs::JSContext,
    _this: qjs::JSValue,
    _argc: c_int,
    argv: *mut qjs::JSValue,
    _magic: c_int,
    state: *mut c_void,
) -> qjs::JSValue {
    let methods = &*state.cast::<SiteMethods>();
    let (error, sites) = (*argv, *argv.add(1));
    // `throw 'x'` のような、stack を持てない値。
    if !qjs::JS_IsObject(error) {
        return new_string(ctx, b"");
    }
    let stack = match format_stack(ctx, methods, sites) {
        Some(text) => new_string(ctx, &text),
        None => clear_exception(ctx),
    };
    define_own_stack(ctx, error, stack);
    stack
}

/// スクリプトの関数での整形。関数が例外を投げたら `null`。
///
/// # Safety
/// [`new_hook`] で `Custom` と組にし、QuickJS が `(error, sites)` を渡して呼ぶこと。
unsafe extern "C" fn record_custom(
    ctx: *mut qjs::JSContext,
    _this: qjs::JSValue,
    argc: c_int,
    argv: *mut qjs::JSValue,
    _magic: c_int,
    state: *mut c_void,
) -> qjs::JSValue {
    let custom = &*state.cast::<Custom>();
    let error = *argv;
    // 整形の中で `Error.prepareStackTrace` を設定し直しても、呼んでいる関数は state が参照を持つので消えない。
    let mut stack = qjs::JS_Call(ctx, custom.function, custom.error_ctor, argc, argv);
    if qjs::JS_IsException(stack) {
        stack = clear_exception(ctx);
    }
    define_own_stack(ctx, error, stack);
    stack
}

/// 例外がまだ `stack` を持たなければ、自身のプロパティとして作る。
unsafe fn define_own_stack(ctx: *mut qjs::JSContext, error: qjs::JSValue, stack: qjs::JSValue) {
    let key = PredefinedAtom::Stack as qjs::JSAtom;
    // 記述子に NULL を渡すと有無だけを返す。
    if !qjs::JS_IsError(error) || qjs::JS_GetOwnProperty(ctx, std::ptr::null_mut(), error, key) != 0
    {
        return;
    }
    let flags = (qjs::JS_PROP_WRITABLE | qjs::JS_PROP_CONFIGURABLE) as c_int;
    let value = qjs::JS_DupValue(ctx, stack);
    if qjs::JS_DefinePropertyValue(ctx, error, key, value, flags) < 0 {
        clear_exception(ctx);
    }
}

/// `quickjs.c` の `build_backtrace` と同じ形の文を作る。JS の例外が起きたら `None`（例外は残る）。
unsafe fn format_stack(
    ctx: *mut qjs::JSContext,
    methods: &SiteMethods,
    sites: qjs::JSValue,
) -> Option<Vec<u8>> {
    let mut count = 0;
    if qjs::JS_GetLength(ctx, sites, &mut count) < 0 {
        return None;
    }
    let mut text = Vec::with_capacity(256);
    for i in 0..u32::try_from(count).unwrap_or_default() {
        let site = qjs::JS_GetPropertyUint32(ctx, sites, i);
        let done = push_site(ctx, methods, site, i == 0, &mut text);
        qjs::JS_FreeValue(ctx, site);
        done?;
    }
    Some(text)
}

unsafe fn push_site(
    ctx: *mut qjs::JSContext,
    methods: &SiteMethods,
    site: qjs::JSValue,
    first: bool,
    text: &mut Vec<u8>,
) -> Option<()> {
    text.extend_from_slice(b"    at ");
    let name = call_method(ctx, methods.function_name, site)?;
    let named = push_string(ctx, name, text)?;
    // 先頭だけは、構文の誤りの位置（関数が null の行）のことがある。
    let bare = first && !named && {
        let function = call_method(ctx, methods.function, site)?;
        let is_null = qjs::JS_IsNull(function);
        qjs::JS_FreeValue(ctx, function);
        is_null
    };
    if !bare {
        text.extend_from_slice(if named { b" (" } else { b"<anonymous> (" });
    }
    let file = call_method(ctx, methods.file_name, site)?;
    if push_string(ctx, file, text)? {
        // 位置が無ければ null（整数でない）。
        let line = call_method(ctx, methods.line_number, site)?;
        if qjs::JS_VALUE_GET_TAG(line) == qjs::JS_TAG_INT {
            push_position(text, qjs::JS_VALUE_GET_INT(line));
            let column = call_method(ctx, methods.column_number, site)?;
            push_position(text, qjs::JS_VALUE_GET_INT(column));
        }
    } else {
        text.extend_from_slice(b"native");
    }
    text.extend_from_slice(if bare { b"\n" } else { b")\n" });
    Some(())
}

/// 引数なしのメソッドを呼ぶ。
unsafe fn call_method(
    ctx: *mut qjs::JSContext,
    method: qjs::JSValue,
    this: qjs::JSValue,
) -> Option<qjs::JSValue> {
    let result = qjs::JS_Call(ctx, method, this, 0, std::ptr::null_mut());
    (!qjs::JS_IsException(result)).then_some(result)
}

/// 文字列なら書き足して `true`、違えば（`null`）`false` を返す。`value` は解放する。
unsafe fn push_string(
    ctx: *mut qjs::JSContext,
    value: qjs::JSValue,
    text: &mut Vec<u8>,
) -> Option<bool> {
    if !qjs::JS_IsString(value) {
        qjs::JS_FreeValue(ctx, value);
        return Some(false);
    }
    let mut len = 0;
    let ptr = qjs::JS_ToCStringLen2(ctx, &mut len, value, false);
    qjs::JS_FreeValue(ctx, value);
    if ptr.is_null() {
        return None;
    }
    text.extend_from_slice(std::slice::from_raw_parts(ptr.cast::<u8>(), len as usize));
    qjs::JS_FreeCString(ctx, ptr);
    Some(true)
}

/// `:<数>` を書き足す（行と桁は 0 以上）。`format!` は例外のたびに使うには重い。
fn push_position(text: &mut Vec<u8>, value: c_int) {
    let mut digits = [0u8; 10];
    let mut start = digits.len();
    let mut rest = value.unsigned_abs();
    loop {
        start -= 1;
        digits[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    text.push(b':');
    text.extend_from_slice(&digits[start..]);
}

unsafe fn new_string(ctx: *mut qjs::JSContext, text: &[u8]) -> qjs::JSValue {
    let value = qjs::JS_NewStringLen(ctx, text.as_ptr().cast(), text.len() as _);
    if qjs::JS_IsException(value) {
        return clear_exception(ctx);
    }
    value
}

/// 起きている例外を捨てて `null` を返す。
unsafe fn clear_exception(ctx: *mut qjs::JSContext) -> qjs::JSValue {
    qjs::JS_FreeValue(ctx, qjs::JS_GetException(ctx));
    qjs::JS_NULL
}
