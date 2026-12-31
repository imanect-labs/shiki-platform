//! 通知センターへの知らせ。
#![cfg_attr(feature = "e2e", allow(dead_code))]

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread};
use objc2_foundation::{NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
    UNNotificationPresentationOptions, UNNotificationRequest, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};

define_class!(
    /// アプリが前にあるあいだも知らせを出す。窓を閉じた直後は、まだ前にある。
    #[unsafe(super(NSObject))]
    #[name = "ShikiNotificationDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            handler
                .call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List,));
        }
    }
);

/// 初めてのときは、OS が通知を許すかを尋ねる。
pub fn show(title: &str, body: &str) {
    // .app の外（cargo run）では、通知センターに触れただけで落ちる。
    if !NSBundle::mainBundle()
        .bundlePath()
        .to_string()
        .ends_with(".app")
    {
        eprintln!("{title}: {body}");
        return;
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    // SAFETY: NSObject の `init` は引数を取らず、自分自身を返す。
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // 通知センターは受け手を弱く持つ。アプリが終わるまで要るので、手放さない（多くて数回）。
    std::mem::forget(delegate);

    let (title, body) = (title.to_owned(), body.to_owned());
    let answered = RcBlock::new(move |granted: Bool, _error: *mut NSError| {
        if !granted.as_bool() {
            return;
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&title));
        content.setBody(&NSString::from_str(&body));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&title),
            &content,
            None,
        );
        UNUserNotificationCenter::currentNotificationCenter()
            .addNotificationRequest_withCompletionHandler(&request, None);
    });
    center.requestAuthorizationWithOptions_completionHandler(
        UNAuthorizationOptions::Alert,
        &answered,
    );
}

/// 閉じるまで待つ知らせ。主スレッドの外では何もしない。
pub fn alert(title: &str, body: &str) {
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(body));
    alert.runModal();
}
