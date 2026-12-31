//! トレイ（Windows）とメニューバー（macOS）のアイコン。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{CheckMenuItemBuilder, Menu, MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::{autostart, menu, notice, residency};

const ID: &str = "shiki";
/// OS の返事を待つ長さ。過ぎたら、起動の項目を選べなくしてメニューを開く。
const ANSWER: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Tray {
    /// メニューを開いている（開く準備をしている）か。続けて押されても、開くのは 1 つ。
    opening: AtomicBool,
    /// 終わっていない、ログイン時の起動の切り替えの数。
    changing: AtomicUsize,
    /// 切り替えを 1 つずつ行うための錠。メニューを開く側は取らない。
    changes: Mutex<()>,
}

/// macOS は明るさに合わせて OS が塗る、1 色の画像。
#[cfg(target_os = "macos")]
const ICON: Image<'_> = tauri::include_image!("./icons/tray-template.png");
#[cfg(not(target_os = "macos"))]
const ICON: Image<'_> = tauri::include_image!("./icons/tray.png");

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    app.manage(Tray::default());
    TrayIconBuilder::with_id(ID)
        .icon_templated(ICON)
        .tooltip("Shiki")
        .menu(&items(app, menu::AUTOSTART_UNKNOWN)?)
        // 部品に任せると、起動の印を OS に合わせる前にメニューが開く。確かめてから自分で開く。
        .show_menu_on_left_click(false)
        .show_menu_on_right_click(false)
        .on_tray_icon_event(|icon, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } if cfg!(windows) => residency::open_or_tell(icon.app_handle()),
            // macOS ではメニューバーのアイコンを押すとメニューが出るのがふつう。
            TrayIconEvent::Click {
                button: MouseButton::Left | MouseButton::Right,
                button_state: MouseButtonState::Up,
                ..
            } => open_menu(icon.app_handle()),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

/// メニューの中身。
///
/// ログイン時の起動の項目は、今の状態に合わせて「入れる」用か「外す」用のどちらかを置く。選んだときの動きを項目の
/// id が持つので、選んだ知らせが遅れて届いても、見えていた印のとおりに動く。
fn items(app: &AppHandle, autostart: &str) -> tauri::Result<Menu<Wry>> {
    let autostart = CheckMenuItemBuilder::with_id(autostart, "PC にログインしたら起動する")
        .enabled(autostart != menu::AUTOSTART_UNKNOWN)
        .checked(autostart == menu::AUTOSTART_OFF)
        .build(app)?;
    MenuBuilder::new(app)
        .item(&MenuItemBuilder::with_id(menu::OPEN, "Shiki を開く").build(app)?)
        .item(&MenuItemBuilder::with_id(menu::CHANGE_ADDRESS, "接続先を変える…").build(app)?)
        .item(&autostart)
        .separator()
        .item(&MenuItemBuilder::with_id(menu::QUIT, "終了").build(app)?)
        .build()
}

/// 起動の印を OS の今の設定に合わせてから、メニューを開く。
///
/// macOS では OS の別のプロセスに聞くので、返事が遅れることがある。窓が固まらないよう、主スレッドでは待たない。
pub fn open_menu(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(tray) = app.try_state::<Tray>() else {
            return;
        };
        if tray.opening.swap(true, Ordering::AcqRel) {
            return;
        }
        // 切り替えの途中は、どちらとも言えない。待たずに開き、「終了」などを使えるようにする。
        let changing = tray.changing.load(Ordering::Acquire) > 0;
        let on = if changing { None } else { ask(&app) };
        let autostart = match on {
            Some(true) => menu::AUTOSTART_OFF,
            Some(false) => menu::AUTOSTART_ON,
            None => menu::AUTOSTART_UNKNOWN,
        };
        // メニューが閉じるまで返らない。
        if let Err(error) = show(&app, autostart) {
            eprintln!("トレイのメニューを開けませんでした: {error}");
        }
        tray.opening.store(false, Ordering::Release);
    });
}

/// 今の設定を OS に聞く。使えないか、返事が間に合わなければ `None`。
fn ask(app: &AppHandle) -> Option<bool> {
    if !autostart::available() {
        return None;
    }
    let (sender, receiver) = channel();
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        // 待ちきれずに去っていたら、捨ててよい。
        sender.send(autostart::is_on(&app)).ok();
    });
    receiver.recv_timeout(ANSWER).ok()
}

fn show(app: &AppHandle, autostart: &str) -> tauri::Result<()> {
    let Some(icon) = app.tray_by_id(ID) else {
        return Ok(());
    };
    icon.set_menu(Some(items(app, autostart)?))?;
    // 本物のメニューは、人が閉じるまで主スレッドを止める。テストでは、開いたことを記録し、閉じる合図を待つ。
    #[cfg(feature = "e2e")]
    crate::e2e::menu_opened(autostart);
    #[cfg(not(feature = "e2e"))]
    icon.show_menu()?;
    Ok(())
}

/// ログイン時の起動を入れる・外す。主スレッドで呼ばれるので、OS を待たずに返る。
pub fn change_autostart(app: &AppHandle, on: bool) {
    let Some(tray) = app.try_state::<Tray>() else {
        return;
    };
    // この後に開くメニューから、切り替えの途中として扱う。
    tray.changing.fetch_add(1, Ordering::AcqRel);
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(tray) = app.try_state::<Tray>() else {
            return;
        };
        let changed = {
            let _one = tray.changes.lock().unwrap_or_else(PoisonError::into_inner);
            autostart::set(&app, on)
        };
        tray.changing.fetch_sub(1, Ordering::AcqRel);
        if let Err(error) = changed {
            eprintln!("ログイン時の起動を変えられませんでした: {error}");
            notice::show(
                &app,
                "ログイン時の起動を変えられませんでした",
                "OS の設定で止められていることがあります。",
            );
        }
    });
}
