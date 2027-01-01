//! WebView2 の、一番外側の画面の読み込みの結果を受け取る。
//!
//! `unsafe` は、COM の口を呼ぶのに要る。Tauri が渡す生きている窓の WebView2 を、主スレッドだけで使う。
//! 受け手は WebView2 が持ち、窓を閉じると一緒に手放す。受け手は WebView2 を握らない。
//!
//! `NavigationStarting`・`NavigationCompleted` は一番外側の画面だけで呼ばれる（枠には別の口がある）。
#![allow(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Controller, ICoreWebView2NavigationCompletedEventArgs,
    ICoreWebView2NavigationCompletedEventArgs2, ICoreWebView2NavigationStartingEventArgs,
    COREWEBVIEW2_WEB_ERROR_STATUS, COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID,
    COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED,
    COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED,
    COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED, COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT,
};
use webview2_com::{take_pwstr, NavigationCompletedEventHandler, NavigationStartingEventHandler};
use windows::core::{Interface, BOOL, PWSTR};

use super::{webview2_cause, Navigations, Report};

// `webview2_cause` が数で分けている値。
const _: () = {
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID.0 == 5);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT.0 == 7);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED.0 == 9);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED.0 == 13);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED.0 == 14);
};

type Pending = Rc<RefCell<Navigations>>;

/// 窓を作った直後、最初の移動の前に 1 回だけ呼ぶ。wry の受け手の後に足すので、断ったかどうかが分かる。
pub fn observe(
    controller: &ICoreWebView2Controller,
    report: impl Fn(Report) + 'static,
) -> windows::core::Result<()> {
    let pending = Pending::default();
    // SAFETY: 上の説明のとおり。渡す受け手は、COM の参照カウントで WebView2 が生かす。
    unsafe {
        let core = controller.CoreWebView2()?;
        let mut token = 0;
        let starting = Rc::clone(&pending);
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    started(&starting, &args)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    if let Some(done) = completed(&pending, &args)? {
                        report(done);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

/// 移動の始まりと、転送のたび（番号は同じ）に呼ばれる。
unsafe fn started(
    pending: &Pending,
    args: &ICoreWebView2NavigationStartingEventArgs,
) -> windows::core::Result<()> {
    let mut id = 0;
    let mut cancel = BOOL::default();
    let mut uri = PWSTR::null();
    // SAFETY: 書き込み先を渡す。返る文字列は `take_pwstr` が解放する。
    unsafe {
        args.NavigationId(&mut id)?;
        args.Cancel(&mut cancel)?;
        args.Uri(&mut uri)?;
    }
    let url = Url::parse(&take_pwstr(uri)).ok();
    pending
        .borrow_mut()
        .started(id, url.filter(|_| !cancel.as_bool()));
    Ok(())
}

unsafe fn completed(
    pending: &Pending,
    args: &ICoreWebView2NavigationCompletedEventArgs,
) -> windows::core::Result<Option<Report>> {
    let mut id = 0;
    let mut success = BOOL::default();
    let mut error = COREWEBVIEW2_WEB_ERROR_STATUS::default();
    // SAFETY: 書き込み先を渡す。
    unsafe {
        args.NavigationId(&mut id)?;
        args.IsSuccess(&mut success)?;
        args.WebErrorStatus(&mut error)?;
    }
    let Some(url) = pending.borrow_mut().completed(id) else {
        return Ok(None);
    };
    // 状態の取れない古いランタイムでは、失敗の種類だけで見る。
    let status = args
        .cast::<ICoreWebView2NavigationCompletedEventArgs2>()
        .ok()
        .and_then(|args| {
            let mut status = 0;
            // SAFETY: 書き込み先を渡す。
            unsafe { args.HttpStatusCode(&mut status) }.ok()?;
            u16::try_from(status).ok().filter(|status| *status != 0)
        });
    let cause = (!success.as_bool()).then(|| webview2_cause(error.0));
    Ok(Some(Report { url, status, cause }))
}
