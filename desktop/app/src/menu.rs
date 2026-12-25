//! アプリのメニュー。

use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::{AppHandle, Wry};

use crate::windows;

pub const CHANGE_ADDRESS: &str = "change-address";
pub const RELOAD: &str = "reload";

pub fn build(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let change = MenuItemBuilder::with_id(CHANGE_ADDRESS, "接続先を変える…").build(app)?;
    let reload = MenuItemBuilder::with_id(RELOAD, "再読み込み");
    // Windows の WebView は Ctrl+R を自分で扱う。二重に読み込まないよう、macOS だけに付ける。
    #[cfg(target_os = "macos")]
    let reload = reload.accelerator("Cmd+R");
    let reload = reload.build(app)?;
    let main = SubmenuBuilder::new(app, "Shiki")
        .item(&change)
        .item(&reload)
        .separator();
    #[cfg(target_os = "macos")]
    let main = main.hide_with_text("Shiki を隠す").separator();
    let main = main.quit_with_text("終了").build()?;
    let menu = MenuBuilder::new(app).item(&main);
    // macOS ではメニューに無いと Cmd+C・Cmd+V などが WebView に届かない。
    #[cfg(target_os = "macos")]
    let menu = menu.item(
        &SubmenuBuilder::new(app, "編集")
            .undo_with_text("取り消す")
            .redo_with_text("やり直す")
            .separator()
            .cut_with_text("カット")
            .copy_with_text("コピー")
            .paste_with_text("ペースト")
            .select_all_with_text("すべてを選択")
            .build()?,
    );
    menu.build()
}

pub fn handle(app: &AppHandle, id: &str) {
    let result = match id {
        CHANGE_ADDRESS => windows::edit_address(app),
        RELOAD => windows::reload(app),
        _ => Ok(()),
    };
    if let Err(error) = result {
        eprintln!("メニューの操作に失敗しました: {error}");
    }
}
