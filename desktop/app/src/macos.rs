//! macOS だけの部品と、枠の読み込みの中継。
//!
//! Tauri（wry）の `on_navigation` は、macOS では画面の中の枠（iframe）の読み込みでも呼ばれるが、枠かどうかを
//! 教えてくれない（Windows では枠では呼ばれない）。そのままだと、Shiki の画面に埋め込まれた Office やミニアプリの
//! 枠が「ほかのサイトへの移動」として止まる。枠の読み込みだけをここで通し、残りはすべて wry に渡す。
#![allow(unsafe_code)]

pub mod login_item;
pub mod notification;
mod window;

pub use login_item::launched_at_login;
pub use window::{after_full_screen, trim_context_menu};
#[cfg(feature = "e2e")]
pub use window::{processes, right_click};

use std::cell::RefCell;
use std::collections::HashMap;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_web_kit::{
    WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKWebView,
};
use tauri::webview::PlatformWebview;

struct Ivars {
    /// wry の受け手。画面への通知のために WKWebView を握っているので、窓を閉じたら必ず手放す（`forget`）。
    wry: Retained<ProtocolObject<dyn WKNavigationDelegate>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShikiFrameDelegate"]
    #[ivars = Ivars]
    struct FrameDelegate;

    unsafe impl NSObjectProtocol for FrameDelegate {
        #[unsafe(method(respondsToSelector:))]
        fn responds_to_selector(&self, selector: Sel) -> bool {
            selector == sel!(webView:decidePolicyForNavigationAction:decisionHandler:)
                || self.ivars().wry.respondsToSelector(selector)
        }
    }

    impl FrameDelegate {
        /// 自分が持たないものは、すべて wry の受け手に渡す。
        #[unsafe(method(forwardingTargetForSelector:))]
        fn forwarding_target(&self, _selector: Sel) -> *const AnyObject {
            Retained::as_ptr(&self.ivars().wry).cast()
        }
    }

    unsafe impl WKNavigationDelegate for FrameDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide(
            &self,
            webview: &WKWebView,
            action: &WKNavigationAction,
            handler: &block2::Block<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            if is_frame_load(action) {
                handler.call((WKNavigationActionPolicy::Allow,));
                return;
            }
            unsafe {
                self.ivars()
                    .wry
                    .webView_decidePolicyForNavigationAction_decisionHandler(
                        webview, action, handler,
                    );
            }
        }
    }
);

/// 行き先が今の画面の中の枠で、ふつうの Web の内容か。新しい窓（行き先なし）とダウンロードは wry に任せる。
fn is_frame_load(action: &WKNavigationAction) -> bool {
    unsafe {
        if action.shouldPerformDownload() {
            return false;
        }
        let Some(frame) = action.targetFrame() else {
            return false;
        };
        let scheme = action.request().URL().and_then(|url| url.scheme());
        !frame.isMainFrame()
            && scheme.is_some_and(|scheme| {
                matches!(
                    scheme.to_string().to_ascii_lowercase().as_str(),
                    "https" | "http" | "about" | "blob" | "data"
                )
            })
    }
}

thread_local! {
    /// 窓の名前ごとの受け手（主スレッドだけで触る）。WKWebView は受け手を弱く持つので、ここで生かしておく。
    /// WKWebView 自身に持たせると、WKWebView → この受け手 → wry の受け手 → WKWebView と輪になり、閉じた窓が残る。
    static DELEGATES: RefCell<HashMap<String, Retained<FrameDelegate>>> = RefCell::default();
}

/// 窓が閉じたら呼ぶ。
pub fn forget(label: &str) {
    // 借りたまま捨てると、後片付けの中からここへ戻ってきたときに二重に借りてしまう。
    let delegate = DELEGATES.with_borrow_mut(|delegates| delegates.remove(label));
    drop(delegate);
}

/// 窓の受け手を、枠の読み込みを通すものに差し替える。
pub fn let_frames_load(label: String, webview: &PlatformWebview) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: Tauri はこの窓の WKWebView を指すポインタを、窓が生きているあいだに主スレッドで渡す。
    let webview: &WKWebView = unsafe { &*webview.inner().cast::<WKWebView>() };
    let Some(wry) = (unsafe { webview.navigationDelegate() }) else {
        return;
    };
    let delegate = mtm.alloc::<FrameDelegate>().set_ivars(Ivars { wry });
    // SAFETY: NSObject の `init` は引数を取らず、自分自身を返す。
    let delegate: Retained<FrameDelegate> = unsafe { msg_send![super(delegate), init] };
    unsafe { webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
    #[cfg(feature = "e2e")]
    LIVE.with_borrow_mut(|live| live.push(objc2::rc::Weak::new(webview)));
    DELEGATES.with_borrow_mut(|delegates| delegates.insert(label, delegate));
}

#[cfg(feature = "e2e")]
thread_local! {
    static LIVE: RefCell<Vec<objc2::rc::Weak<WKWebView>>> = RefCell::default();
}

/// まだ解放されていない Web の窓の数（主スレッドで呼ぶ）。
#[cfg(feature = "e2e")]
pub fn live_webviews() -> usize {
    LIVE.with_borrow(|live| {
        live.iter()
            .filter(|webview| webview.load().is_some())
            .count()
    })
}

/// OS がこの利用者だけのために作る、短いパスのフォルダ。一時フォルダと違い、使っているあいだに掃除されない。
pub fn user_cache_dir() -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let mut buffer = [0_u8; libc::PATH_MAX as usize];
    // SAFETY: 書き込み先と、その長さを渡す。終わりの 0 を含めた長さが返り、失敗なら 0。
    let length = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    match length {
        0 => Err(std::io::Error::last_os_error()),
        length if length > buffer.len() => Err(std::io::ErrorKind::InvalidFilename.into()),
        length => Ok(std::ffi::OsStr::from_bytes(&buffer[..length - 1]).into()),
    }
}
