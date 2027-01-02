//! WKWebView の移動の受け手。枠の読み込みを通し、一番外側の画面の読み込みの結果を伝える。
//!
//! Tauri（wry）の `on_navigation` は、macOS では画面の中の枠（iframe）の読み込みでも呼ばれるが、枠かどうかを
//! 教えてくれない（Windows では枠では呼ばれない）。そのままだと、Shiki の画面に埋め込まれた Office やミニアプリの
//! 枠が「ほかのサイトへの移動」として止まる。枠の読み込みだけをここで通し、残りはすべて wry に渡す。
//!
//! 読み込みの結果（応答の HTTP の状態と、失敗の知らせ）も wry は伝えないので、ここで受ける。wry が持つ受け手の
//! メソッドは、受けた後で必ず同じ引数のまま wry に渡す。
//!
//! `unsafe` は、Objective-C のクラスを作って呼ぶのに要る（macOS の分は `macos` の下にまとめる）。

use std::cell::RefCell;
use std::collections::HashMap;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSError, NSHTTPURLResponse, NSURLErrorFailingURLErrorKey, NSURL};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKNavigationResponse, WKNavigationResponsePolicy, WKWebView,
};
use url::Url;

use crate::load::{webkit_cause, Report};

struct Ivars {
    /// wry の受け手。画面への通知のために WKWebView を握っているので、窓を閉じたら必ず手放す（`forget`）。
    wry: Retained<ProtocolObject<dyn WKNavigationDelegate>>,
    report: Box<dyn Fn(Report)>,
    /// いちばん後に始まった移動。前の移動の知らせが遅れて届いても、いまの応答と取り違えない。
    current: RefCell<Option<Retained<WKNavigation>>>,
    /// いまの移動に返ってきた応答の URL と HTTP の状態。
    response: RefCell<Option<(Url, u16)>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShikiNavigationDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {
        #[unsafe(method(respondsToSelector:))]
        fn responds_to_selector(&self, selector: Sel) -> bool {
            // SAFETY: NSObject の問いを、そのまま親に聞く。
            let own: bool = unsafe { msg_send![super(self), respondsToSelector: selector] };
            own || self.ivars().wry.respondsToSelector(selector)
        }
    }

    impl Delegate {
        /// 自分が持たないものは、すべて wry の受け手に渡す。
        #[unsafe(method(forwardingTargetForSelector:))]
        fn forwarding_target(&self, _selector: Sel) -> *const AnyObject {
            Retained::as_ptr(&self.ivars().wry).cast()
        }
    }

    unsafe impl WKNavigationDelegate for Delegate {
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
            // SAFETY: WebKit から受けた引数を、そのまま渡す。
            unsafe {
                self.ivars()
                    .wry
                    .webView_decidePolicyForNavigationAction_decisionHandler(
                        webview, action, handler,
                    );
            }
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_response(
            &self,
            webview: &WKWebView,
            response: &WKNavigationResponse,
            handler: &block2::Block<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            // SAFETY: 受けた応答を読み、そのまま wry に渡す。
            unsafe {
                if response.isForMainFrame() {
                    *self.ivars().response.borrow_mut() = http_response(response);
                }
                let wry = &self.ivars().wry;
                if wry.respondsToSelector(sel!(
                    webView:decidePolicyForNavigationResponse:decisionHandler:
                )) {
                    wry.webView_decidePolicyForNavigationResponse_decisionHandler(
                        webview, response, handler,
                    );
                } else {
                    handler.call((WKNavigationResponsePolicy::Allow,));
                }
            }
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn started(&self, webview: &WKWebView, navigation: Option<&WKNavigation>) {
            self.ivars().response.take();
            // SAFETY: WebKit が渡した、生きている移動を握る。
            let current = navigation.and_then(|n| unsafe {
                Retained::retain(std::ptr::from_ref(n).cast_mut())
            });
            *self.ivars().current.borrow_mut() = current;
            let wry = &self.ivars().wry;
            if wry.respondsToSelector(sel!(webView:didStartProvisionalNavigation:)) {
                // SAFETY: WebKit から受けた引数を、そのまま渡す。
                unsafe { wry.webView_didStartProvisionalNavigation(webview, navigation) };
            }
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, webview: &WKWebView, navigation: Option<&WKNavigation>) {
            if !self.superseded(navigation) {
                let (url, status) = match self.ivars().response.take() {
                    Some((url, status)) => (Some(url), Some(status)),
                    // 履歴から戻したときなど、応答の無い移動。
                    None => (current_url(webview), None),
                };
                if let Some(url) = url {
                    (self.ivars().report)(Report { url, status, cause: None });
                }
            }
            let wry = &self.ivars().wry;
            if wry.respondsToSelector(sel!(webView:didFinishNavigation:)) {
                // SAFETY: WebKit から受けた引数を、そのまま渡す。
                unsafe { wry.webView_didFinishNavigation(webview, navigation) };
            }
        }

        /// 画面が出る前の失敗。
        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed_early(
            &self,
            webview: &WKWebView,
            navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            self.failed(webview, navigation, error);
            let wry = &self.ivars().wry;
            if wry.respondsToSelector(sel!(webView:didFailProvisionalNavigation:withError:)) {
                // SAFETY: WebKit から受けた引数を、そのまま渡す。
                unsafe {
                    wry.webView_didFailProvisionalNavigation_withError(webview, navigation, error);
                }
            }
        }

        /// 画面が出始めた後の失敗。
        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn failed_late(
            &self,
            webview: &WKWebView,
            navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            self.failed(webview, navigation, error);
            let wry = &self.ivars().wry;
            if wry.respondsToSelector(sel!(webView:didFailNavigation:withError:)) {
                // SAFETY: WebKit から受けた引数を、そのまま渡す。
                unsafe { wry.webView_didFailNavigation_withError(webview, navigation, error) };
            }
        }
    }
);

impl Delegate {
    /// 後の移動がもう始まった、前の移動の知らせか。
    fn superseded(&self, navigation: Option<&WKNavigation>) -> bool {
        let current = self.ivars().current.borrow();
        matches!(
            (current.as_deref(), navigation),
            (Some(current), Some(navigation)) if !std::ptr::eq(current, navigation)
        )
    }

    fn failed(&self, webview: &WKWebView, navigation: Option<&WKNavigation>, error: &NSError) {
        if self.superseded(navigation) {
            return;
        }
        let response = self.ivars().response.take();
        let cause = webkit_cause(&error.domain().to_string(), error.code());
        // 画面の URL は次の行き先に替わっていることがあるので、失敗が持つ行き先を先に見る。
        let url = failing_url(error)
            .or_else(|| response.as_ref().map(|(url, _)| url.clone()))
            .or_else(|| current_url(webview));
        if let Some(url) = url {
            let status = response.map(|(_, status)| status);
            (self.ivars().report)(Report {
                url,
                status,
                cause: Some(cause),
            });
        }
    }
}

fn parse(url: &NSURL) -> Option<Url> {
    Url::parse(&url.absoluteString()?.to_string()).ok()
}

fn current_url(webview: &WKWebView) -> Option<Url> {
    // SAFETY: 生きている WKWebView の URL を読むだけ。
    parse(&*unsafe { webview.URL() }?)
}

fn failing_url(error: &NSError) -> Option<Url> {
    // SAFETY: Foundation の定数を読むだけ。
    let key = unsafe { NSURLErrorFailingURLErrorKey };
    parse(
        &*error
            .userInfo()
            .objectForKey(key)?
            .downcast::<NSURL>()
            .ok()?,
    )
}

/// HTTP の応答なら、その URL と状態。
fn http_response(response: &WKNavigationResponse) -> Option<(Url, u16)> {
    // SAFETY: 受けた応答を読むだけ。
    let response = unsafe { response.response() }
        .downcast::<NSHTTPURLResponse>()
        .ok()?;
    let url = parse(&*response.URL()?)?;
    Some((url, u16::try_from(response.statusCode()).ok()?))
}

/// 行き先が今の画面の中の枠で、ふつうの Web の内容か。新しい窓（行き先なし）とダウンロードは wry に任せる。
fn is_frame_load(action: &WKNavigationAction) -> bool {
    // SAFETY: 受けた操作を読むだけ。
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
    static DELEGATES: RefCell<HashMap<String, Retained<Delegate>>> = RefCell::default();
}

/// 窓が閉じたら呼ぶ。
pub fn forget(label: &str) {
    // 借りたまま捨てると、後片付けの中からここへ戻ってきたときに二重に借りてしまう。
    let delegate = DELEGATES.with_borrow_mut(|delegates| delegates.remove(label));
    drop(delegate);
}

/// 窓の受け手を、自分のものに差し替える。最初の移動の前に呼ぶ。`report` は主スレッドで呼ばれる。
pub fn install(label: String, webview: &WKWebView, report: impl Fn(Report) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: 主スレッドで、生きている WKWebView の受け手を読む。
    let Some(wry) = (unsafe { webview.navigationDelegate() }) else {
        return;
    };
    let delegate = mtm.alloc::<Delegate>().set_ivars(Ivars {
        wry,
        report: Box::new(report),
        current: RefCell::default(),
        response: RefCell::default(),
    });
    // SAFETY: NSObject の `init` は引数を取らず、自分自身を返す。
    let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
    // SAFETY: 受け手は弱く持たれるので、下で生かしておく。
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
