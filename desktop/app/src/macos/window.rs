//! 窓と、右クリックのメニュー。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Once;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, Imp, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{ffi, msg_send, sel, ClassType};
use objc2_app_kit::{
    NSEvent, NSMenu, NSUserInterfaceItemIdentification, NSWindow,
    NSWindowDidExitFullScreenNotification,
};
use objc2_foundation::NSNotificationCenter;
use objc2_web_kit::WKWebView;
use tauri::webview::PlatformWebview;

use crate::context_menu::{drop_on_macos, removals, Item};

fn webview_of(webview: &PlatformWebview) -> &WKWebView {
    // SAFETY: Tauri はこの窓の WKWebView を指すポインタを、窓が生きているあいだに主スレッドで渡す。
    unsafe { &*webview.inner().cast::<WKWebView>() }
}

/// 全画面を抜け終えたら、1 回だけ呼ぶ。
pub fn after_full_screen(webview: &PlatformWebview, act: impl Fn() + 'static) {
    let Some(window) = webview_of(webview).window() else {
        return;
    };
    let window: &NSWindow = &window;
    let center = NSNotificationCenter::defaultCenter();
    type Token = Retained<ProtocolObject<dyn NSObjectProtocol>>;
    let observer = Rc::new(RefCell::new(None::<Token>));
    let block = {
        let (center, observer) = (center.clone(), observer.clone());
        RcBlock::new(move |_| {
            let token = observer.borrow_mut().take();
            if let Some(token) = token {
                // SAFETY: 下で受け取った、この登録の札。
                unsafe { center.removeObserver((*token).as_ref()) };
                act();
            }
        })
    };
    // SAFETY: 窓の知らせは主スレッドで届き、この部品も主スレッドだけで使う。
    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWindowDidExitFullScreenNotification),
            Some(window),
            None,
            &block,
        )
    };
    *observer.borrow_mut() = Some(token);
}

/// 右クリックのメニューが開く直前に、中身を選ぶ。
///
/// AppKit が view に尋ねる `willOpenMenu:withEvent:` を、wry の WKWebView の派生クラスに足す（wry は持たない）。
/// クラスに 1 度足せば、すべての窓に効く。
pub fn trim_context_menu(webview: &PlatformWebview) {
    static ADDED: Once = Once::new();
    let webview = webview_of(webview);
    ADDED.call_once(|| {
        // SAFETY: 実行時のクラスを聞くだけ。
        let class: &AnyClass = unsafe { msg_send![webview, class] };
        let method: extern "C-unwind" fn(&WKWebView, Sel, &NSMenu, &NSEvent) = will_open_menu;
        // SAFETY: 引数と戻り値の形は、型の文字列（v＝なし、@＝オブジェクト、:＝セレクタ）と合っている。
        let added = unsafe {
            let method: Imp = std::mem::transmute(method);
            ffi::class_addMethod(
                std::ptr::from_ref(class).cast_mut(),
                sel!(willOpenMenu:withEvent:),
                method,
                c"v@:@@".as_ptr(),
            )
        };
        if !added.as_bool() {
            eprintln!("右クリックのメニューを変えられませんでした");
        }
    });
}

extern "C-unwind" fn will_open_menu(this: &WKWebView, _: Sel, menu: &NSMenu, event: &NSEvent) {
    // SAFETY: 足した先は WKWebView の派生クラスなので、親は WKWebView。
    unsafe {
        let _: () =
            msg_send![super(this, WKWebView::class()), willOpenMenu: menu, withEvent: event];
    }
    #[cfg(feature = "e2e")]
    crate::e2e::log("context-menu-before", &names(menu));
    let items: Vec<_> = menu
        .itemArray()
        .iter()
        .map(|item| {
            let name = item.identifier().map(|name| name.to_string());
            if item.isSeparatorItem() {
                Item::Separator
            } else if name.is_some_and(|name| drop_on_macos(&name)) {
                Item::Drop
            } else {
                Item::Keep
            }
        })
        .collect();
    for index in removals(&items) {
        if let Ok(index) = isize::try_from(index) {
            menu.removeItemAtIndex(index);
        }
    }
    #[cfg(feature = "e2e")]
    {
        crate::e2e::log("context-menu", &names(menu));
        // 出したままだと、閉じるまで主スレッドが止まり、テストを進められない。開いた後に閉じる。
        // SAFETY: 引数の無い `cancelTracking` を、同じ主スレッドで後から呼ぶ。
        unsafe {
            let modes = objc2_foundation::NSArray::from_slice(&[
                objc2_foundation::NSRunLoopCommonModes,
                objc2_app_kit::NSEventTrackingRunLoopMode,
            ]);
            let _: () = msg_send![
                menu,
                performSelector: sel!(cancelTracking),
                withObject: None::<&objc2::runtime::AnyObject>,
                afterDelay: 0.3_f64,
                inModes: &*modes,
            ];
        }
    }
}

#[cfg(feature = "e2e")]
fn names(menu: &NSMenu) -> String {
    let names: Vec<_> = menu
        .itemArray()
        .iter()
        .map(|item| match item.identifier() {
            Some(name) => name.to_string(),
            None => item.title().to_string(),
        })
        .collect();
    names.join(",")
}

/// 窓の中の点（左上から）を、人の右クリックと同じ経路で押す。
#[cfg(feature = "e2e")]
pub fn right_click(webview: &PlatformWebview, x: f64, y: f64) {
    use objc2_app_kit::{NSEventModifierFlags, NSEventType};
    use objc2_foundation::NSPoint;

    let webview = webview_of(webview);
    let Some(window) = webview.window() else {
        return;
    };
    let height = webview.bounds().size.height;
    // WKWebView は上下が逆の座標を使う。
    let inside = NSPoint::new(x, if webview.isFlipped() { y } else { height - y });
    for kind in [NSEventType::RightMouseDown, NSEventType::RightMouseUp] {
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind,
            webview.convertPoint_toView(inside, None),
            NSEventModifierFlags::empty(),
            0.0,
            window.windowNumber(),
            None,
            0,
            1,
            1.0,
        );
        match event {
            Some(event) if kind == NSEventType::RightMouseDown => webview.rightMouseDown(&event),
            Some(event) => webview.rightMouseUp(&event),
            None => {}
        }
    }
}

/// この WebView が使う子プロセス。ほかのアプリの分と混ざらないよう、WebKit に直接聞く（テストだけで使う非公開の口）。
/// 口が無くなっていたり、まだ動いていなかったりすれば 0。
#[cfg(feature = "e2e")]
pub fn processes(webview: &PlatformWebview) -> serde_json::Value {
    let webview = webview_of(webview);
    // SAFETY: 主スレッドで、生きている WebView の設定を読む。
    let store = unsafe { webview.configuration().websiteDataStore() };
    serde_json::json!({
        "web": process_of(webview, sel!(_webProcessIdentifier)),
        "gpu": process_of(webview, sel!(_gpuProcessIdentifier)),
        "network": process_of(&store, sel!(_networkProcessIdentifier)),
    })
}

#[cfg(feature = "e2e")]
fn process_of(object: &objc2::runtime::NSObject, selector: Sel) -> i32 {
    if !object.respondsToSelector(selector) {
        return 0;
    }
    // SAFETY: あることを確かめた。引数は無く、pid_t（i32）を返す。
    unsafe { objc2::runtime::MessageReceiver::send_message(object, selector, ()) }
}
