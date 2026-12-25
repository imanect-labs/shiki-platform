//! macOS だけの中継。
//!
//! Tauri（wry）の `on_navigation` は、macOS では画面の中の枠（iframe）の読み込みでも呼ばれるが、枠かどうかを
//! 教えてくれない（Windows では枠では呼ばれない）。そのままだと、Shiki の画面に埋め込まれた Office やミニアプリの
//! 枠が「ほかのサイトへの移動」として止まる。枠の読み込みだけをここで通し、残りはすべて wry に渡す。
#![allow(unsafe_code)]

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_web_kit::{
    WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKWebView,
};
use tauri::webview::PlatformWebview;

struct Ivars {
    /// wry の受け手。WKWebView は受け手を弱く持つので、ここで生かしておく。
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

/// 窓の受け手を、枠の読み込みを通すものに差し替える。
pub fn let_frames_load(webview: &PlatformWebview) {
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
    unsafe {
        webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // 受け手を窓と同じだけ生かす。
        objc2::ffi::objc_setAssociatedObject(
            std::ptr::from_ref(webview).cast_mut().cast(),
            std::ptr::from_ref(&KEY).cast::<c_void>(),
            Retained::as_ptr(&delegate).cast_mut().cast(),
            objc2::ffi::OBJC_ASSOCIATION_RETAIN_NONATOMIC,
        );
    }
}

static KEY: u8 = 0;
