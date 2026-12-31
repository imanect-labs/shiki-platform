//! トレイ（Windows）とメニューバー（macOS）のアイコン。

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::autostart::{self, State};
use crate::{menu, notice, residency};

/// 「PC にログインしたら起動する」の項目。
struct Autostart(CheckMenuItem<Wry>);

/// macOS は明るさに合わせて OS が塗る、1 色の画像。
#[cfg(target_os = "macos")]
const ICON: Image<'_> = tauri::include_image!("./icons/tray-template.png");
#[cfg(not(target_os = "macos"))]
const ICON: Image<'_> = tauri::include_image!("./icons/tray.png");

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let state = autostart::state(app);
    let autostart = CheckMenuItemBuilder::with_id(menu::AUTOSTART, "PC にログインしたら起動する")
        .enabled(state != State::Unavailable)
        .checked(state == State::On)
        .build(app)?;
    let items = MenuBuilder::new(app)
        .item(&MenuItemBuilder::with_id(menu::OPEN, "Shiki を開く").build(app)?)
        .item(&MenuItemBuilder::with_id(menu::CHANGE_ADDRESS, "接続先を変える…").build(app)?)
        .item(&autostart)
        .separator()
        .item(&MenuItemBuilder::with_id(menu::QUIT, "終了").build(app)?)
        .build()?;
    app.manage(Autostart(autostart));
    TrayIconBuilder::with_id("shiki")
        .icon_templated(ICON)
        .tooltip("Shiki")
        .menu(&items)
        // macOS ではメニューバーのアイコンを押すとメニューが出るのがふつう。
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_tray_icon_event(|icon, event| match event {
            // メニューは必ずこの後に開くので、OS の設定で外されていても正しい印が出る。
            TrayIconEvent::Enter { .. } => refresh(icon.app_handle()),
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } if cfg!(windows) => residency::open_or_log(icon.app_handle()),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

/// 印を、OS の今の設定に合わせる。
pub fn refresh(app: &AppHandle) {
    let Some(item) = app.try_state::<Autostart>() else {
        return;
    };
    if let Err(error) = item.0.set_checked(autostart::state(app) == State::On) {
        eprintln!("ログイン時の起動の印を変えられませんでした: {error}");
    }
}

/// 項目が選ばれた。印ではなく、OS の今の設定を見て切り替える。
pub fn toggle_autostart(app: &AppHandle) {
    let on = autostart::state(app) != State::On;
    if let Err(error) = autostart::set(app, on) {
        eprintln!("ログイン時の起動を変えられませんでした: {error}");
        notice::show(
            app,
            "ログイン時の起動を変えられませんでした",
            "OS の設定で止められていることがあります。",
        );
    }
    refresh(app);
}

#[cfg(feature = "e2e")]
pub fn autostart_checked(app: &AppHandle) -> Option<bool> {
    app.try_state::<Autostart>()?.0.is_checked().ok()
}
