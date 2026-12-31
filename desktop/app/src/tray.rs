//! トレイ（Windows）とメニューバー（macOS）のアイコン。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::{autostart, menu, notice, residency};

const ID: &str = "shiki";
/// OS の返事を待つ長さ。過ぎたら、起動の項目を選べなくしてメニューを開く。
const ANSWER: Duration = Duration::from_secs(1);

/// 「PC にログインしたら起動する」の項目。
struct Autostart {
    item: CheckMenuItem<Wry>,
    /// メニューに出している状態。OS に確かめられなければ `None`。
    shown: Mutex<Option<bool>>,
    /// メニューを開いている（開く準備をしている）か。続けて押されても、開くのは 1 つ。
    opening: AtomicBool,
    /// 印を変えてよい順番。メニューを開く準備から閉じるまでと、切り替えは、重ならない。
    turn: Mutex<()>,
}

/// macOS は明るさに合わせて OS が塗る、1 色の画像。
#[cfg(target_os = "macos")]
const ICON: Image<'_> = tauri::include_image!("./icons/tray-template.png");
#[cfg(not(target_os = "macos"))]
const ICON: Image<'_> = tauri::include_image!("./icons/tray.png");

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let autostart = CheckMenuItemBuilder::with_id(menu::AUTOSTART, "PC にログインしたら起動する")
        .enabled(false)
        .build(app)?;
    let items = MenuBuilder::new(app)
        .item(&MenuItemBuilder::with_id(menu::OPEN, "Shiki を開く").build(app)?)
        .item(&MenuItemBuilder::with_id(menu::CHANGE_ADDRESS, "接続先を変える…").build(app)?)
        .item(&autostart)
        .separator()
        .item(&MenuItemBuilder::with_id(menu::QUIT, "終了").build(app)?)
        .build()?;
    app.manage(Autostart {
        item: autostart,
        shown: Mutex::default(),
        opening: AtomicBool::new(false),
        turn: Mutex::default(),
    });
    TrayIconBuilder::with_id(ID)
        .icon_templated(ICON)
        .tooltip("Shiki")
        .menu(&items)
        // 部品に任せると、起動の印を OS に合わせる前にメニューが開く。確かめてから自分で開く。
        .show_menu_on_left_click(false)
        .show_menu_on_right_click(false)
        .on_tray_icon_event(|icon, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } if cfg!(windows) => residency::open_or_log(icon.app_handle()),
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

/// 起動の印を OS の今の設定に合わせてから、メニューを開く。
///
/// macOS では OS の別のプロセスに聞くので、返事が遅れることがある。窓が固まらないよう、主スレッドでは待たない。
pub fn open_menu(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(autostart) = app.try_state::<Autostart>() else {
            return;
        };
        if autostart.opening.swap(true, Ordering::AcqRel) {
            return;
        }
        {
            let _turn = lock(&autostart.turn);
            match_autostart(&app);
            // メニューが閉じるまで返らない。
            show_menu(&app);
        }
        autostart.opening.store(false, Ordering::Release);
    });
}

#[cfg(not(feature = "e2e"))]
fn show_menu(app: &AppHandle) {
    let shown = app.tray_by_id(ID).map(|icon| icon.show_menu());
    if let Some(Err(error)) = shown {
        eprintln!("トレイのメニューを開けませんでした: {error}");
    }
}

/// 本物のメニューは、人が閉じるまで主スレッドを止める。テストでは、開いたことを記録し、閉じる合図を待つ。
#[cfg(feature = "e2e")]
fn show_menu(app: &AppHandle) {
    let mark = app
        .try_state::<Autostart>()
        .and_then(|autostart| *lock(&autostart.shown));
    crate::e2e::menu_opened(mark);
}

fn match_autostart(app: &AppHandle) {
    let (sender, receiver) = channel();
    let asking = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        // 待ちきれずに去っていたら、捨ててよい。
        sender.send(autostart::is_on(&asking)).ok();
    });
    show_autostart(app, receiver.recv_timeout(ANSWER).ok());
}

fn show_autostart(app: &AppHandle, on: Option<bool>) {
    let Some(autostart) = app.try_state::<Autostart>() else {
        return;
    };
    *lock(&autostart.shown) = on;
    let shown = autostart
        .item
        .set_enabled(on.is_some() && autostart::available())
        .and_then(|()| autostart.item.set_checked(on == Some(true)));
    if let Err(error) = shown {
        eprintln!("ログイン時の起動の印を変えられませんでした: {error}");
    }
}

/// 項目が選ばれた。利用者が見ていた印の反対にする（OS の設定が後から変わっていても、見たとおりに動く）。
///
/// 主スレッドで呼ばれる。次のメニューの準備より先に、選ばれたメニューの印をここで読む。
pub fn toggle_autostart(app: &AppHandle) {
    let shown = app.try_state::<Autostart>();
    let Some(on) = shown.and_then(|autostart| *lock(&autostart.shown)) else {
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(autostart) = app.try_state::<Autostart>() else {
            return;
        };
        let _turn = lock(&autostart.turn);
        if let Err(error) = autostart::set(&app, !on) {
            eprintln!("ログイン時の起動を変えられませんでした: {error}");
            notice::show(
                &app,
                "ログイン時の起動を変えられませんでした",
                "OS の設定で止められていることがあります。",
            );
        }
        match_autostart(&app);
    });
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 今メニューに出ている印。OS には聞かない。
#[cfg(feature = "e2e")]
pub fn shown_mark(app: &AppHandle) -> Option<bool> {
    app.try_state::<Autostart>()?.item.is_checked().ok()
}
