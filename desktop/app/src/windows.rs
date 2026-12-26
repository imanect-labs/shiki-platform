//! 窓を開く・移動を見張る。

use std::time::Instant;

use shiki_desktop_policy::Decision;
use tauri::webview::{NewWindowFeatures, NewWindowResponse, WebviewWindowBuilder};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, Wry};

use crate::state::{AppState, Screen};
use crate::{external, probe};

const SETUP: &str = "setup";
const WEB: &str = "web";
/// Web の画面から開いた窓。発表者の画面・印刷・アプリの許可など、同時に使うのは数枚。
const MAX_CHILD_WINDOWS: usize = 10;

fn blank() -> WebviewUrl {
    // `about:blank` は必ず読めるが、型の上では失敗しうるので同梱画面の URL に倒す（権限は付かない）。
    Url::parse("about:blank").map_or_else(|_| WebviewUrl::default(), WebviewUrl::External)
}

/// 同梱画面を、今の状態で開き直す。
pub fn show_setup(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(SETUP) {
        window.eval("location.reload()")?;
        return window.set_focus();
    }
    let builder = WebviewWindowBuilder::new(app, SETUP, WebviewUrl::App("index.html".into()))
        .title("Shiki")
        .inner_size(520.0, 460.0)
        .min_inner_size(400.0, 420.0)
        .center()
        // 同梱画面はどこへも移動しない。
        .on_navigation(is_bundled)
        .on_new_window(|_, _| NewWindowResponse::Deny);
    #[cfg(feature = "e2e")]
    let builder = crate::e2e::configure(builder);
    let window = builder.build()?;
    #[cfg(not(target_os = "macos"))]
    window.hide_menu()?;
    window.set_focus()
}

fn is_bundled(url: &Url) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        // Windows では同梱画面がこの住所になる。
        "http" | "https" => cfg!(windows) && url.host_str() == Some("tauri.localhost"),
        _ => false,
    }
}

/// 確認の済んだ Shiki を Web の窓で開き、同梱画面を閉じる。
pub fn show_web(app: &AppHandle, changed: bool, resume: Option<Url>) -> tauri::Result<()> {
    let Some(server) = app.state::<AppState>().server() else {
        return Ok(());
    };
    if changed {
        // 前の Shiki の画面を残さない。
        for window in child_windows(app) {
            window.close()?;
        }
    }
    let target = resume.unwrap_or_else(|| server.url().clone());
    match app.get_webview_window(WEB) {
        Some(window) => {
            window.navigate(target)?;
            window.set_focus()?;
        }
        None => {
            let builder = guard(app, WebviewWindowBuilder::new(app, WEB, blank()))
                .title("Shiki")
                .inner_size(1280.0, 860.0)
                .min_inner_size(400.0, 480.0)
                .center();
            let window = builder.build()?;
            finish(&window)?;
            // 見張りをすべて付け終えてから読み込みを始める。
            window.navigate(target)?;
        }
    }
    if let Some(setup) = app.get_webview_window(SETUP) {
        setup.close()?;
    }
    Ok(())
}

pub fn edit_address(app: &AppHandle) -> tauri::Result<()> {
    app.state::<AppState>().lock().screen = Screen::Edit;
    show_setup(app)
}

pub fn reload(app: &AppHandle) -> tauri::Result<()> {
    let focused = web_windows(app)
        .into_iter()
        .find(|window| window.is_focused().unwrap_or(false));
    match focused.or_else(|| app.get_webview_window(WEB)) {
        Some(window) => window.reload(),
        None => Ok(()),
    }
}

fn web_windows(app: &AppHandle) -> Vec<WebviewWindow> {
    app.webview_windows()
        .into_values()
        .filter(|window| window.label() != SETUP)
        .collect()
}

fn child_windows(app: &AppHandle) -> Vec<WebviewWindow> {
    let mut windows = web_windows(app);
    windows.retain(|window| window.label() != WEB);
    windows
}

type Builder<'a> = WebviewWindowBuilder<'a, Wry, AppHandle>;

/// Web を映すすべての窓に、同じ見張りを付ける。
fn guard<'a>(app: &AppHandle, builder: Builder<'a>) -> Builder<'a> {
    let (for_navigation, for_new_window) = (app.clone(), app.clone());
    let builder = builder
        .on_navigation(move |url| allow_navigation(&for_navigation, url))
        .on_new_window(move |url, features| open_window(&for_new_window, &url, features))
        .on_document_title_changed(|window, title| {
            let title = if title.is_empty() { "Shiki" } else { &title };
            if let Err(error) = window.set_title(title) {
                eprintln!("窓の題を変えられませんでした: {error}");
            }
        })
        // アプリ側で受けると、Web の画面へのファイルのドラッグが Windows で届かなくなる。
        .disable_drag_drop_handler();
    // Windows の WebView は拡大・縮小を自分で扱う。ほかの OS では画面にスクリプトとコマンドの許可を
    // 渡す作りになるので使わない。
    #[cfg(windows)]
    let builder = builder.zoom_hotkeys_enabled(true);
    // Windows は WebView が持つダウンロードの表示をそのまま使う。macOS は受け手がいないと保存されない。
    #[cfg(not(windows))]
    let builder = builder.on_download(|_, _| true);
    #[cfg(feature = "e2e")]
    let builder = crate::e2e::configure(builder);
    builder
}

#[cfg_attr(
    not(target_os = "macos"),
    allow(unused_variables, clippy::unnecessary_wraps)
)]
fn finish(window: &WebviewWindow) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    window.with_webview(|webview| crate::macos::let_frames_load(&webview))?;
    Ok(())
}

fn decide(app: &AppHandle, url: &Url) -> Decision {
    let state = app.state::<AppState>();
    let mut state = state.lock();
    let decision = state
        .policy
        .as_ref()
        .map_or(Decision::Refuse, |policy| policy.decide(url));
    if decision == Decision::External && !state.external.allow(Instant::now()) {
        return Decision::Refuse;
    }
    decision
}

/// 移動とリダイレクトのたびに呼ばれる。`false` なら窓はそのまま。
fn allow_navigation(app: &AppHandle, url: &Url) -> bool {
    match decide(app, url) {
        Decision::InApp => {
            watch(app, url);
            true
        }
        Decision::External => {
            external::open(url);
            false
        }
        Decision::Refuse => {
            #[cfg(feature = "e2e")]
            crate::e2e::log("refused", url.as_str());
            false
        }
    }
}

/// `window.open`・`target="_blank"`。
fn open_window(app: &AppHandle, url: &Url, features: NewWindowFeatures) -> NewWindowResponse<Wry> {
    match decide(app, url) {
        Decision::InApp => match open_child(app, features) {
            Ok(window) => NewWindowResponse::Create { window },
            Err(error) => {
                eprintln!("新しい窓を開けませんでした: {error}");
                NewWindowResponse::Deny
            }
        },
        Decision::External => {
            external::open(url);
            NewWindowResponse::Deny
        }
        Decision::Refuse => {
            #[cfg(feature = "e2e")]
            crate::e2e::log("refused", url.as_str());
            NewWindowResponse::Deny
        }
    }
}

fn open_child(app: &AppHandle, features: NewWindowFeatures) -> tauri::Result<WebviewWindow> {
    if child_windows(app).len() >= MAX_CHILD_WINDOWS {
        return Err(std::io::Error::other("開いている窓が多すぎます").into());
    }
    let label = {
        let state = app.state::<AppState>();
        let mut state = state.lock();
        let number = state.next_window;
        state.next_window += 1;
        format!("{WEB}-{number}")
    };
    let size = features.size();
    let builder = guard(app, WebviewWindowBuilder::new(app, label, blank()))
        .title("Shiki")
        .inner_size(1000.0, 760.0)
        // 開いた側の画面とのつながり（`window.opener`）を保つ。発表者の画面とアプリの許可が使う。
        .window_features(features);
    let builder = match size {
        Some(size) => builder.inner_size(size.width.max(320.0), size.height.max(240.0)),
        None => builder,
    };
    let window = builder.build()?;
    finish(&window)?;
    Ok(window)
}

/// 使っている途中でサーバーに届かなくなったら、白い画面のままにせず同梱画面で知らせる。
///
/// WebView は読み込みの失敗を教えてくれないので、Shiki の画面を読み込むたびに裏で届くかを見る。
fn watch(app: &AppHandle, url: &Url) {
    let state = app.state::<AppState>();
    let server = {
        let mut state = state.lock();
        let Some(server) = state.policy.as_ref().map(|p| p.server().clone()) else {
            return;
        };
        if state.checking
            || !matches!(url.scheme(), "http" | "https")
            || !server.is_same_origin(url)
        {
            return;
        }
        state.checking = true;
        server
    };
    let (app, url) = (app.clone(), url.clone());
    tauri::async_runtime::spawn(async move {
        let result = probe::is_reachable(&server).await;
        let state = app.state::<AppState>();
        {
            let mut state = state.lock();
            state.checking = false;
            let Err(failure) = result else { return };
            // 確かめているあいだに接続先が変わっていたら、前の相手のことは知らせない。
            if state.policy.as_ref().map(|p| p.server()) != Some(&server) {
                return;
            }
            state.screen = Screen::Lost(failure.message);
            state.resume = Some(url);
        }
        if let Err(error) = show_setup(&app) {
            eprintln!("つながらないことを知らせる画面を開けませんでした: {error}");
        }
    });
}
