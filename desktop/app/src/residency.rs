//! 窓が無くても動き続けるための、隠す・開き直す・知らせる。
//!
//! アプリが終わるのは、利用者が「終了」か ⌘Q を選んだときと、OS に求められたとき（ログアウトなど）に限る。

use tauri::{AppHandle, Manager, RunEvent, WebviewWindow};

use crate::state::{AppState, Screen, Setup};
use crate::windows::{self, SETUP, WEB};
use crate::{disk, geometry, notice};

/// ログイン時の起動に付ける印。窓を出さずに始める。
pub const HIDDEN: &str = "--hidden";

pub fn started_hidden() -> bool {
    #[cfg(target_os = "macos")]
    if crate::macos::launched_at_login() {
        return true;
    }
    std::env::args().any(|arg| arg == HIDDEN)
}

pub fn on_event(app: &AppHandle, event: &RunEvent) {
    match event {
        // 番号が付くのは、アプリが自分で終わるとき。無いのは、最後の窓が閉じただけ。
        RunEvent::ExitRequested {
            code: None, api, ..
        } => {
            api.prevent_exit();
            tell_once(app);
        }
        RunEvent::ExitRequested { .. } => geometry::remember(app),
        RunEvent::Exit => disk::finish(),
        // Dock のアイコンが押された。画面から開いた窓だけが見えているときも、本体の窓を出す。
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows,
            ..
        } => {
            let hidden = app.state::<AppState>().lock().hiding;
            if hidden || !has_visible_windows {
                open_or_tell(app);
            }
        }
        _ => {}
    }
}

/// もう一度起動された。渡された引数は、ログイン時の起動の印だけを見る。
#[cfg(windows)]
pub fn on_second_start(app: &AppHandle, arguments: &[String]) {
    if arguments.iter().any(|argument| argument == HIDDEN) {
        return;
    }
    // 相手が返事を待っているあいだに WebView を作れない。先に返す。
    let app = app.clone();
    tauri::async_runtime::spawn(async move { open_later(&app) });
}

/// ほかのスレッドから、窓を開くように頼む。
///
/// 起動の準備中に頼まれることがある。準備は主スレッドで行うので、主スレッドに回せば、必ず準備が済んでから開く。
pub fn open_later(app: &AppHandle) {
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || open_or_tell(&handle)) {
        eprintln!("窓を開けませんでした: {error}");
    }
}

pub fn open_or_tell(app: &AppHandle) {
    if let Err(error) = open(app) {
        eprintln!("窓を開けませんでした: {error}");
        // 利用者が頼んだのに何も出ないと、動いているのかも分からない。
        notice::alert("Shiki の画面を開けませんでした", &error.to_string());
    }
}

/// 閉じる前の画面のまま、窓を前に出す。主スレッドで呼ぶ。
pub fn open(app: &AppHandle) -> tauri::Result<()> {
    unhide(app)?;
    // 閉じた同梱画面が、捨てられるまで残っていることがある。
    let setup = app
        .get_webview_window(SETUP)
        .filter(|_| app.state::<AppState>().lock().setup == Setup::Kept);
    let Some(web) = app.get_webview_window(WEB) else {
        // まだつないでいない。
        if let Some(setup) = setup {
            return bring(&setup);
        }
        app.state::<AppState>().lock().screen = Screen::Start;
        return windows::open_setup(app);
    };
    let was_hidden = app.state::<AppState>().lock().hiding;
    reveal(&web)?;
    if let Some(setup) = setup {
        return bring(&setup);
    }
    let stopped = {
        let state = app.state::<AppState>();
        let mut state = state.lock();
        let stopped = !state.resume.is_empty();
        if stopped && !matches!(state.screen, Screen::Lost(_)) {
            state.screen = Screen::Lost("Shiki の画面を開けませんでした。".to_owned());
        }
        stopped
    };
    if stopped {
        // 隠れているあいだに読み込めなくなっていた。
        return windows::open_setup(app);
    }
    if was_hidden {
        windows::check_shown(app);
    }
    Ok(())
}

/// ⌘H でアプリごと隠れていたら戻す。窓だけを見せても、画面には出ない。
pub fn unhide(app: &AppHandle) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    app.show()?;
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    Ok(())
}

/// 本体の窓を見せて、前に出す。
pub fn reveal(web: &WebviewWindow) -> tauri::Result<()> {
    web.state::<AppState>().lock().hiding = false;
    #[cfg(windows)]
    AsRef::<tauri::Webview>::as_ref(web).show()?;
    bring(web)
}

/// 見えない・しまってある窓も、前に出す。
pub fn bring(window: &WebviewWindow) -> tauri::Result<()> {
    window.show()?;
    if window.is_minimized()? {
        window.unminimize()?;
    }
    window.set_focus()
}

/// 本体の窓が閉じられようとした。捨てずに隠し、画面と書きかけを残す。
pub fn hide(app: &AppHandle, web: &WebviewWindow) {
    geometry::remember(app);
    app.state::<AppState>().lock().hiding = true;
    if let Err(error) = conceal(web) {
        app.state::<AppState>().lock().hiding = false;
        eprintln!("窓を隠せませんでした: {error}");
        return;
    }
    tell_once(app);
}

#[cfg(target_os = "macos")]
fn conceal(web: &WebviewWindow) -> tauri::Result<()> {
    if web.is_fullscreen()? {
        // 全画面のまま隠すと、黒い画面だけが残る。
        let window = web.clone();
        web.with_webview(move |webview| {
            crate::macos::after_full_screen(&webview, move || {
                if !window.state::<AppState>().lock().hiding {
                    return;
                }
                if let Err(error) = window.hide() {
                    eprintln!("窓を隠せませんでした: {error}");
                }
            });
        })?;
        return web.set_fullscreen(false);
    }
    web.hide()
}

#[cfg(not(target_os = "macos"))]
fn conceal(web: &WebviewWindow) -> tauri::Result<()> {
    web.hide()?;
    // WebView2 にも見えていないと伝え、描画を止めさせる。
    #[cfg(windows)]
    AsRef::<tauri::Webview>::as_ref(web).hide()?;
    Ok(())
}

fn tell_once(app: &AppHandle) {
    let first = app
        .state::<AppState>()
        .lock()
        .settings
        .tell_residency_once();
    if first {
        let place = if cfg!(target_os = "macos") {
            "メニューバー"
        } else {
            "トレイ"
        };
        notice::show(
            app,
            &format!("Shiki は{place}で動いています"),
            "窓を閉じても動き続けます。終わらせるときは、アイコンのメニューから「終了」を選んでください。",
        );
    }
}
