//! アプリのメニュー。

use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
#[cfg(target_os = "macos")]
use tauri::menu::{PredefinedMenuItem, WINDOW_SUBMENU_ID};
use tauri::{AppHandle, Wry};

use crate::{residency, tray, windows};

pub const OPEN: &str = "open";
/// ログイン時の起動の項目。選ぶと入れる・外す・（確かめられず）選べない。
pub const AUTOSTART_ON: &str = "autostart-on";
pub const AUTOSTART_OFF: &str = "autostart-off";
pub const AUTOSTART_UNKNOWN: &str = "autostart-unknown";
pub const QUIT: &str = "quit";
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
    // OS の定型の「終了」は、アプリに断らずに終わる。窓の場所を覚えてから終わるよう、自前の項目にする。
    let quit = MenuItemBuilder::with_id(QUIT, "終了");
    #[cfg(target_os = "macos")]
    let quit = quit.accelerator("Cmd+Q");
    let main = main.item(&quit.build(app)?).build()?;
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
    #[cfg(target_os = "macos")]
    let menu = {
        // この id を付けると、開いている窓の一覧を OS が足す。
        let window = SubmenuBuilder::with_id(app, WINDOW_SUBMENU_ID, "ウィンドウ")
            .minimize_with_text("しまう")
            .item(&PredefinedMenuItem::fullscreen(
                app,
                Some("フルスクリーンにする"),
            )?)
            .separator()
            .close_window_with_text("閉じる")
            .build()?;
        menu.item(&window)
    };
    menu.build()
}

pub fn handle(app: &AppHandle, id: &str) {
    let result = match id {
        CHANGE_ADDRESS => windows::edit_address(app),
        RELOAD => windows::reload(app),
        OPEN => {
            residency::open_or_tell(app);
            Ok(())
        }
        AUTOSTART_ON | AUTOSTART_OFF => {
            tray::change_autostart(app, id == AUTOSTART_ON);
            Ok(())
        }
        QUIT => {
            app.exit(0);
            Ok(())
        }
        _ => Ok(()),
    };
    if let Err(error) = result {
        eprintln!("メニューの操作に失敗しました: {error}");
    }
}
