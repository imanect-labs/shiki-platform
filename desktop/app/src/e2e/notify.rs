//! Windows の通知を試す口。製品の通知の機能ではない（docs/desktop/webview-poc.md）。

use std::sync::{Mutex, PoisonError};

use tauri::{AppHandle, Manager};
use windows::core::HSTRING;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    ToastDismissedEventArgs, ToastFailedEventArgs, ToastNotification, ToastNotificationManager,
};

use super::log;
use crate::state::AppState;

/// 押した結果を受け取るまで手放さない。
static SHOWN: Mutex<Vec<ToastNotification>> = Mutex::new(Vec::new());

/// 通知を OS に渡し、通知の一覧に残っている数を返す。
///
/// 送り主は、インストーラーがスタートメニューに作るショートカットの名前（identifier）で OS に伝わる。
pub fn show(app: &AppHandle, text: &str, path: String) -> windows::core::Result<u32> {
    let sender = HSTRING::from(app.config().identifier.as_str());
    let content = XmlDocument::new()?;
    content.LoadXml(&HSTRING::from(
        "<toast><visual><binding template='ToastGeneric'><text>Shiki</text><text/></binding></visual></toast>",
    ))?;
    let line = content
        .GetElementsByTagName(&HSTRING::from("text"))?
        .Item(1)?;
    line.AppendChild(&content.CreateTextNode(&HSTRING::from(text))?)?;

    let toast = ToastNotification::CreateToastNotification(&content)?;
    let clicked = app.clone();
    toast.Activated(&TypedEventHandler::new(move |_, _| {
        log("notification", "activated");
        let (app, path) = (clicked.clone(), path.clone());
        if let Err(error) = clicked.run_on_main_thread(move || open(&app, &path)) {
            eprintln!("e2e: 主スレッドに渡せない: {error}");
        }
        Ok(())
    }))?;
    toast.Dismissed(&TypedEventHandler::new(
        |_, args: windows::core::Ref<ToastDismissedEventArgs>| {
            log(
                "notification",
                &format!("dismissed {}", args.ok()?.Reason()?.0),
            );
            Ok(())
        },
    ))?;
    toast.Failed(&TypedEventHandler::new(
        |_, args: windows::core::Ref<ToastFailedEventArgs>| {
            log(
                "notification",
                &format!("failed {}", args.ok()?.ErrorCode()?),
            );
            Ok(())
        },
    ))?;
    ToastNotificationManager::CreateToastNotifierWithId(&sender)?.Show(&toast)?;
    log("notification", "submitted");
    SHOWN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(toast);
    ToastNotificationManager::History()?
        .GetHistoryWithId(&sender)?
        .Size()
}

fn open(app: &AppHandle, path: &str) {
    let server = app.state::<AppState>().server();
    let Some((window, server)) = app.get_webview_window("web").zip(server) else {
        return;
    };
    let opened = window
        .unminimize()
        .and_then(|()| window.set_focus())
        .map_err(|error| error.to_string())
        .and_then(|()| server.url().join(path).map_err(|error| error.to_string()))
        .and_then(|url| window.navigate(url).map_err(|error| error.to_string()));
    if let Err(error) = opened {
        eprintln!("e2e: 通知から開けない: {error}");
    }
}
