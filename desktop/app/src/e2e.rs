//! 結合テスト（tests/）が実物のアプリを動かすための口。`e2e` フィーチャのときだけ入る。
//!
//! 置き場所は環境変数 `SHIKI_DESKTOP_E2E_DIR`。
//! - `command-N.json` を置くと実行し、結果を `result-N.json` に書く。
//! - `events.log` に、ブラウザへ渡した URL（external）・断った移動（refused）・通知の行方（notification）を書く。

#[cfg(windows)]
mod notify;

use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use std::{env, fs, thread};

use serde::Deserialize;
use serde_json::{json, Value};
use tauri::webview::WebviewWindowBuilder;
use tauri::{AppHandle, Manager, Wry};

use crate::menu;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Command {
    /// 窓で JavaScript を動かし、値を返す。
    Eval {
        window: String,
        js: String,
    },
    /// メニューを選ぶ。
    Menu {
        id: String,
    },
    /// 窓を閉じる。
    Close {
        window: String,
    },
    /// まだ解放されていない Web の窓の数。
    #[cfg(target_os = "macos")]
    LiveWebviews,
    /// OS の通知を、名札 `tag` を付けて出す。押すとアプリが前に出て、Shiki の `path` を開く。
    #[cfg(windows)]
    Notify {
        tag: String,
        text: String,
        path: String,
    },
    /// 通知の一覧に残っている、`Notify` で出した通知の名札。
    #[cfg(windows)]
    Notifications,
    /// `Notify` で出した通知を、一覧から消す。
    #[cfg(windows)]
    ClearNotifications,
    /// 開いている窓と URL。
    Windows,
    /// 窓が見えているか・前にあるか・大きさ・場所・最大化。
    Look {
        window: String,
    },
    /// 窓を動かし、大きさを変える（画面の拡大率に依らない値）。
    Place {
        window: String,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
    Maximize {
        window: String,
    },
    Fullscreen {
        window: String,
    },
    /// 窓の中の点（左上から）を右クリックする。
    #[cfg(any(windows, target_os = "macos"))]
    RightClick {
        window: String,
        x: f64,
        y: f64,
    },
    /// トレイのアイコンを押す。開いたメニューは `CloseTrayMenu` まで閉じない。
    ClickTray,
    CloseTrayMenu,
    /// ログイン時の起動の、次の返事を決める（本物の OS に聞く代わり）。
    AnswerAutostart {
        after_ms: u64,
        on: bool,
    },
    /// ログイン時の起動の次の切り替えに、これだけかかることにする。
    SlowAutostart {
        ms: u64,
    },
    /// 進んでいる接続の確認の数。
    Checks,
    /// 同梱画面を閉じるのと開き直すのを、別々のスレッドから同時に頼む。
    RaceSetup,
    /// WebView の子プロセスの番号（macOS）。
    #[cfg(target_os = "macos")]
    WebviewProcesses,
    Exit,
}

/// `isolate` で変える前の識別子。インストーラーは、この名前で OS に登録する。
#[cfg(windows)]
static INSTALLED_IDENTIFIER: OnceLock<String> = OnceLock::new();

/// 同じ PC で動いている、ふだんのアプリやほかのテストと「1 つだけ」を取り合わないようにする。
pub fn isolate(context: &mut tauri::Context) {
    #[cfg(windows)]
    INSTALLED_IDENTIFIER.get_or_init(|| context.config().identifier.clone());
    let name = dir().and_then(|dir| Some(dir.file_name()?.to_string_lossy().into_owned()));
    if let Some(name) = name {
        let identifier = &mut context.config_mut().identifier;
        *identifier = format!("{identifier}.{name}");
    }
}

pub fn dir() -> Option<PathBuf> {
    env::var_os("SHIKI_DESKTOP_E2E_DIR").map(PathBuf::from)
}

/// 利用者の Cookie やキャッシュと混ざらないようにする。
pub fn configure<'a>(
    builder: WebviewWindowBuilder<'a, Wry, AppHandle>,
) -> WebviewWindowBuilder<'a, Wry, AppHandle> {
    match dir() {
        Some(dir) => builder.data_directory(dir.join("webview")),
        None => builder,
    }
}

/// 保存先を使い捨てのフォルダに変える。
#[cfg(not(windows))]
pub fn redirect_download(destination: &mut PathBuf) {
    let Some((dir, name)) = dir().zip(destination.file_name().map(ToOwned::to_owned)) else {
        return;
    };
    let dir = dir.join("downloads");
    if let Err(error) = fs::create_dir_all(&dir) {
        eprintln!("e2e: 保存先を作れない: {error}");
    }
    *destination = dir.join(name);
}

/// テストから差し込む、OS と利用者の代わり。
#[derive(Default)]
struct Hooks {
    answers: VecDeque<(Duration, bool)>,
    change: Option<Duration>,
    menu_open: bool,
}

fn hooks() -> MutexGuard<'static, Hooks> {
    static HOOKS: OnceLock<Mutex<Hooks>> = OnceLock::new();
    let hooks = HOOKS.get_or_init(Mutex::default);
    hooks.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn autostart_answer() -> Option<bool> {
    let (after, on) = hooks().answers.pop_front()?;
    thread::sleep(after);
    Some(on)
}

pub fn autostart_changing(on: bool) {
    let wait = hooks().change.take();
    log("autostart", if on { "on" } else { "off" });
    thread::sleep(wait.unwrap_or_default());
}

/// 窓を作れない PC の代わり。環境変数 `SHIKI_DESKTOP_E2E_NO_WINDOW` があると、同梱画面を開けない。
pub fn may_open_window() -> tauri::Result<()> {
    match env::var_os("SHIKI_DESKTOP_E2E_NO_WINDOW") {
        Some(_) => Err(std::io::Error::other("窓を作れない").into()),
        None => Ok(()),
    }
}

/// トレイのメニューが、ログイン時の起動の項目に `autostart` を置いて開いた。閉じる合図まで返らない。
pub fn menu_opened(autostart: &str) {
    hooks().menu_open = true;
    log("tray-menu", autostart);
    while hooks().menu_open {
        thread::sleep(Duration::from_millis(20));
    }
}

/// 設定の読み込みが遅い PC の代わり。環境変数 `SHIKI_DESKTOP_E2E_SLOW_START`（ミリ秒）だけ、起動の準備を止める。
pub fn slow_start() {
    let wait = env::var("SHIKI_DESKTOP_E2E_SLOW_START").ok();
    if let Some(wait) = wait.and_then(|wait| wait.parse().ok()) {
        log("starting", "");
        thread::sleep(Duration::from_millis(wait));
    }
}

pub fn log(kind: &str, value: &str) {
    let Some(path) = dir().map(|dir| dir.join("events.log")) else {
        return;
    };
    let written = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| writeln!(file, "{kind} {value}"));
    if let Err(error) = written {
        eprintln!("e2e: 記録できない: {error}");
    }
}

pub fn start(app: AppHandle) {
    let Some(dir) = dir() else { return };
    thread::spawn(move || {
        for number in 1_u32.. {
            let path = dir.join(format!("command-{number}.json"));
            let command = loop {
                match fs::read(&path) {
                    Ok(bytes) => break bytes,
                    Err(_) => thread::sleep(Duration::from_millis(20)),
                }
            };
            let result = match serde_json::from_slice(&command) {
                Ok(command) => run(&app, command),
                Err(error) => json!({ "error": error.to_string() }),
            };
            // 書きかけを読まれないよう、書き終えてから名前を付ける。
            let partial = dir.join("result.partial");
            let done = fs::write(&partial, result.to_string())
                .and_then(|()| fs::rename(&partial, dir.join(format!("result-{number}.json"))));
            if let Err(error) = done {
                eprintln!("e2e: 結果を書けない: {error}");
            }
        }
    });
}

fn run(app: &AppHandle, command: Command) -> Value {
    match command {
        Command::Eval { window, js } => {
            let Some(window) = app.get_webview_window(&window) else {
                return json!({ "error": "窓が無い" });
            };
            let (sender, receiver) = std::sync::mpsc::channel();
            let sent = window.eval_with_callback(js, move |value| {
                // 受け手が待ちきれずに去っていたら、捨ててよい。
                sender.send(value).ok();
            });
            if let Err(error) = sent {
                return json!({ "error": error.to_string() });
            }
            match receiver.recv_timeout(Duration::from_secs(5)) {
                Ok(value) => json!({ "value": serde_json::from_str::<Value>(&value).ok() }),
                Err(error) => json!({ "error": error.to_string() }),
            }
        }
        Command::Menu { id } => {
            // 本物と同じく、主スレッドで受ける。
            let (sender, receiver) = std::sync::mpsc::channel();
            let handle = app.clone();
            let sent = app.run_on_main_thread(move || {
                menu::handle(&handle, &id);
                sender.send(()).ok();
            });
            let done = sent.is_ok() && receiver.recv_timeout(Duration::from_secs(10)).is_ok();
            json!({ "value": done })
        }
        Command::Close { window } => {
            let closed = app.get_webview_window(&window).map(|window| window.close());
            json!({ "value": matches!(closed, Some(Ok(()))) })
        }
        #[cfg(target_os = "macos")]
        Command::LiveWebviews => {
            let (sender, receiver) = std::sync::mpsc::channel();
            let sent = app.run_on_main_thread(move || {
                sender.send(crate::macos::live_webviews()).ok();
            });
            match sent.map(|()| receiver.recv_timeout(Duration::from_secs(5))) {
                Ok(Ok(count)) => json!({ "value": count }),
                _ => json!({ "error": "主スレッドが答えない" }),
            }
        }
        #[cfg(windows)]
        Command::Notify { tag, text, path } => match notify::show(app, &tag, &text, path) {
            Ok(()) => json!({}),
            Err(error) => json!({ "error": error.to_string() }),
        },
        #[cfg(windows)]
        Command::Notifications => match notify::listed() {
            Ok(tags) => json!({ "value": tags }),
            Err(error) => json!({ "error": error.to_string() }),
        },
        #[cfg(windows)]
        Command::ClearNotifications => match notify::clear() {
            Ok(()) => json!({}),
            Err(error) => json!({ "error": error.to_string() }),
        },
        Command::Windows => {
            let windows: serde_json::Map<_, _> = app
                .webview_windows()
                .into_iter()
                .map(|(label, window)| {
                    let url = window.url().map(|url| url.to_string());
                    (label, json!(url.unwrap_or_default()))
                })
                .collect();
            json!({ "value": windows })
        }
        Command::Look { window } => on(app, &window, |window| {
            let scale = window.scale_factor()?;
            let size = window.inner_size()?.to_logical::<f64>(scale);
            let position = window.outer_position()?.to_logical::<f64>(scale);
            Ok(json!({
                "visible": window.is_visible()?,
                "focused": window.is_focused()?,
                "maximized": window.is_maximized()?,
                "fullscreen": window.is_fullscreen()?,
                "x": position.x, "y": position.y,
                "width": size.width, "height": size.height,
            }))
        }),
        Command::Place {
            window,
            x,
            y,
            width,
            height,
        } => on(app, &window, |window| {
            window.set_position(tauri::LogicalPosition::new(x, y))?;
            window.set_size(tauri::LogicalSize::new(width, height))?;
            Ok(json!(null))
        }),
        Command::Maximize { window } => on(app, &window, |window| {
            window.maximize()?;
            Ok(json!(null))
        }),
        Command::Fullscreen { window } => on(app, &window, |window| {
            window.set_fullscreen(true)?;
            Ok(json!(null))
        }),
        #[cfg(any(windows, target_os = "macos"))]
        Command::RightClick { window, x, y } => on(app, &window, |window| {
            window.with_webview(move |webview| right_click(&webview, x, y))?;
            Ok(json!(null))
        }),
        Command::ClickTray => {
            crate::tray::open_menu(app);
            json!({})
        }
        Command::CloseTrayMenu => {
            hooks().menu_open = false;
            json!({})
        }
        Command::AnswerAutostart { after_ms, on } => {
            hooks()
                .answers
                .push_back((Duration::from_millis(after_ms), on));
            json!({})
        }
        Command::SlowAutostart { ms } => {
            hooks().change = Some(Duration::from_millis(ms));
            json!({})
        }
        Command::Checks => {
            let checks = app.state::<crate::state::AppState>().lock().checks.len();
            json!({ "value": checks })
        }
        Command::RaceSetup => {
            let (closing, opening) = (app.clone(), app.clone());
            let close = thread::spawn(move || crate::windows::close_setup(&closing));
            let open = thread::spawn(move || crate::windows::edit_address(&opening));
            let done = matches!((close.join(), open.join()), (Ok(Ok(())), Ok(Ok(()))));
            json!({ "value": done })
        }
        #[cfg(target_os = "macos")]
        Command::WebviewProcesses => on(app, "web", |window| {
            let (sender, receiver) = std::sync::mpsc::channel();
            window.with_webview(move |webview| {
                sender.send(crate::macos::processes(&webview)).ok();
            })?;
            Ok(json!(receiver
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_default()))
        }),
        Command::Exit => {
            app.exit(0);
            json!({})
        }
    }
}

fn on(
    app: &AppHandle,
    window: &str,
    act: impl FnOnce(&tauri::WebviewWindow) -> tauri::Result<Value>,
) -> Value {
    let Some(window) = app.get_webview_window(window) else {
        return json!({ "error": "窓が無い" });
    };
    match act(&window) {
        Ok(value) => json!({ "value": value }),
        Err(error) => json!({ "error": error.to_string() }),
    }
}

#[cfg(target_os = "macos")]
use crate::macos::right_click;

/// 開発者向けの口で、人の右クリックと同じ入力を起こす。
#[cfg(windows)]
#[allow(unsafe_code)]
fn right_click(webview: &tauri::webview::PlatformWebview, x: f64, y: f64) {
    use windows::core::HSTRING;
    for kind in ["mousePressed", "mouseReleased"] {
        let input = json!({ "type": kind, "x": x, "y": y, "button": "right", "clickCount": 1 });
        // SAFETY: Tauri が渡す、生きている窓の WebView2 を主スレッドで使う。
        let sent = unsafe {
            webview.controller().CoreWebView2().and_then(|core| {
                core.CallDevToolsProtocolMethod(
                    &HSTRING::from("Input.dispatchMouseEvent"),
                    &HSTRING::from(input.to_string()),
                    None,
                )
            })
        };
        if let Err(error) = sent {
            eprintln!("e2e: 右クリックできない: {error}");
        }
    }
}
