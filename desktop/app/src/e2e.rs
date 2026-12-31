//! 結合テスト（tests/）が実物のアプリを動かすための口。`e2e` フィーチャのときだけ入る。
//!
//! 置き場所は環境変数 `SHIKI_DESKTOP_E2E_DIR`。
//! - `command-N.json` を置くと実行し、結果を `result-N.json` に書く。
//! - `events.log` に、ブラウザへ渡した URL（external）・断った移動（refused）・通知の行方（notification）を書く。

#[cfg(windows)]
mod notify;

use std::io::Write;
use std::path::PathBuf;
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
    Exit,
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
            menu::handle(app, &id);
            json!({})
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
        Command::Notifications => match notify::listed(app) {
            Ok(tags) => json!({ "value": tags }),
            Err(error) => json!({ "error": error.to_string() }),
        },
        #[cfg(windows)]
        Command::ClearNotifications => match notify::clear(app) {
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
        Command::Exit => {
            app.exit(0);
            json!({})
        }
    }
}
