//! Shiki Desktop の試作（docs/shiki-desktop.md・DT.0）。
//!
//! 今の Web 画面をそのまま開くだけのアプリ。窓は 2 種類ある:
//! - `setup`: アプリに同梱した小さな画面（`ui/`）。アドレスの入力と、つながらないときの案内。
//! - `web`・`web-N`: 設定した Shiki を映す窓と、そこから開いた窓。ネイティブの機能は 1 つも渡さない。

// 配るビルドでは、Windows で黒いコンソールを一緒に出さない。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
#[cfg(feature = "e2e")]
mod e2e;
mod external;
#[cfg(target_os = "macos")]
mod macos;
mod menu;
mod probe;
mod settings;
mod state;
mod windows;

use tauri::Manager;

fn main() {
    let result = tauri::Builder::default()
        .menu(menu::build)
        .on_menu_event(|app, event| menu::handle(app, event.id().as_ref()))
        .invoke_handler(tauri::generate_handler![
            commands::setup_state,
            commands::connect,
            commands::cancel_setup
        ])
        .setup(|app| {
            let settings = settings::Settings::load(app.handle());
            app.manage(state::AppState::new(settings));
            #[cfg(feature = "e2e")]
            e2e::start(app.handle().clone());
            windows::show_setup(app.handle())?;
            Ok(())
        })
        .run(tauri::generate_context!());
    if let Err(error) = result {
        eprintln!("Shiki Desktop を起動できませんでした: {error}");
        std::process::exit(1);
    }
}
