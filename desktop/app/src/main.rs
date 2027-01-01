//! Shiki Desktop の試作（docs/shiki-desktop.md・DT.0）。
//!
//! 今の Web 画面をそのまま開くだけのアプリ。窓は 2 種類ある:
//! - `setup`: アプリに同梱した小さな画面（`ui/`）。アドレスの入力と、つながらないときの案内。
//! - `web`・`web-N`: 設定した Shiki を映す窓と、そこから開いた窓。ネイティブの機能は 1 つも渡さない。
//!
//! `web` は閉じても隠れるだけで、アプリはトレイで動き続ける（`residency`）。

// 配るビルドでは、Windows で黒いコンソールを一緒に出さない。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod commands;
#[cfg(any(windows, target_os = "macos", test))]
mod context_menu;
mod disk;
#[cfg(feature = "e2e")]
mod e2e;
mod external;
mod geometry;
#[cfg(unix)]
mod instance;
mod load;
#[cfg(target_os = "macos")]
mod macos;
mod menu;
mod notice;
mod probe;
mod residency;
mod settings;
mod state;
mod tray;
mod windows;

use tauri::Manager;

fn main() {
    #[allow(unused_mut)]
    let mut context = tauri::generate_context!();
    #[cfg(feature = "e2e")]
    e2e::isolate(&mut context);
    let builder = tauri::Builder::default();
    // 2 つ目はここで終わり、動いている方に知らせる。ほかの準備より先に置く。
    #[cfg(windows)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, arguments, _| {
        residency::on_second_start(app, &arguments);
    }));
    let app = builder
        .menu(menu::build)
        .on_menu_event(|app, event| menu::handle(app, event.id().as_ref()))
        .invoke_handler(tauri::generate_handler![
            commands::setup_state,
            commands::connect,
            commands::cancel_setup
        ])
        .setup(|app| {
            #[cfg(unix)]
            instance::claim(app.handle());
            #[cfg(feature = "e2e")]
            e2e::slow_start();
            let settings = settings::Settings::load(app.handle());
            let geometry = geometry::Store::load(app.handle());
            app.manage(state::AppState::new(settings, geometry));
            if let Err(error) = tray::build(app.handle()) {
                // アイコンが無くても、もう一度起動すれば窓を開ける。
                eprintln!("トレイにアイコンを出せませんでした: {error}");
            }
            if !residency::started_hidden() {
                // 画面の無いまま常駐すると、もう一度起動しても開けない。理由を知らせて終わる。
                if let Err(error) = windows::open_setup(app.handle()) {
                    eprintln!("最初の画面を開けませんでした: {error}");
                    notice::alert(
                        "Shiki を起動できませんでした",
                        &format!("画面を開けませんでした。\n{error}"),
                    );
                    std::process::exit(1);
                }
            }
            #[cfg(feature = "e2e")]
            e2e::start(app.handle().clone());
            Ok(())
        })
        .build(context);
    match app {
        Ok(app) => app.run(|app, event| residency::on_event(app, &event)),
        Err(error) => {
            eprintln!("Shiki Desktop を起動できませんでした: {error}");
            std::process::exit(1);
        }
    }
}
