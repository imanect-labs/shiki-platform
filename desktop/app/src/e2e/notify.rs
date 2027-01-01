//! Windows の通知を試す口。製品の通知の機能ではない（docs/desktop/webview-poc.md）。

use std::sync::{Mutex, PoisonError};

use tauri::{AppHandle, Manager};
use windows::core::{HRESULT, HSTRING};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    ToastDismissedEventArgs, ToastFailedEventArgs, ToastNotification, ToastNotificationManager,
};

use super::log;
use crate::state::AppState;

/// この口が出した通知の印。片付けるときに、これだけを消す。
const GROUP: &str = "e2e";

/// 押した結果を受け取るまで手放さない。
static SHOWN: Mutex<Vec<ToastNotification>> = Mutex::new(Vec::new());

/// 送り主は、インストーラーがスタートメニューに作るショートカットの名前（identifier）で OS に伝わる。
/// このビルドが名乗っている名前（`isolate`）では、OS が送り主を見つけられない。
fn sender() -> HSTRING {
    HSTRING::from(super::INSTALLED_IDENTIFIER.get().map_or("", String::as_str))
}

/// 通知の一覧に残っている、この口が出した通知の名札（tag）。
pub fn listed() -> windows::core::Result<Vec<String>> {
    let mut tags = Vec::new();
    for toast in &ToastNotificationManager::History()?.GetHistoryWithId(&sender())? {
        if toast.Group()? == GROUP {
            tags.push(toast.Tag()?.to_string());
        }
    }
    Ok(tags)
}

/// この口が出した通知を、一覧から消す。途中で落ちた前の回の分も消える。
pub fn clear() -> windows::core::Result<()> {
    /// 「要素が見つからない」。消すものが無いだけなので、失敗にしない。
    const NOT_FOUND: HRESULT = HRESULT(0x8007_0490_u32 as i32);
    match ToastNotificationManager::History()?.RemoveGroupWithId(&HSTRING::from(GROUP), &sender()) {
        Err(error) if error.code() == NOT_FOUND => Ok(()),
        result => result,
    }
}

/// 通知を、名札 `tag` を付けて OS に渡す。
pub fn show(app: &AppHandle, tag: &str, text: &str, path: String) -> windows::core::Result<()> {
    let content = XmlDocument::new()?;
    content.LoadXml(&HSTRING::from(
        "<toast><visual><binding template='ToastGeneric'><text>Shiki</text><text/></binding></visual></toast>",
    ))?;
    let line = content
        .GetElementsByTagName(&HSTRING::from("text"))?
        .Item(1)?;
    line.AppendChild(&content.CreateTextNode(&HSTRING::from(text))?)?;

    let toast = ToastNotification::CreateToastNotification(&content)?;
    toast.SetTag(&HSTRING::from(tag))?;
    toast.SetGroup(&HSTRING::from(GROUP))?;
    let (clicked, name) = (app.clone(), tag.to_owned());
    toast.Activated(&TypedEventHandler::new(move |_, _| {
        log("notification", &format!("activated {name}"));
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
    ToastNotificationManager::CreateToastNotifierWithId(&sender())?.Show(&toast)?;
    log("notification", &format!("submitted {tag}"));
    SHOWN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(toast);
    Ok(())
}

fn open(app: &AppHandle, path: &str) {
    let server = app.state::<AppState>().server();
    let Some((window, server)) = app.get_webview_window("web").zip(server) else {
        return;
    };
    // 閉じて隠れていても、しまってあっても、製品と同じ手順で前に出す。
    let opened = crate::residency::reveal(&window)
        .map_err(|error| error.to_string())
        .and_then(|()| server.url().join(path).map_err(|error| error.to_string()))
        .and_then(|url| window.navigate(url).map_err(|error| error.to_string()));
    if let Err(error) = opened {
        eprintln!("e2e: 通知から開けない: {error}");
    }
}
