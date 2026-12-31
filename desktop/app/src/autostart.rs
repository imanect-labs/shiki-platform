//! PC にログインしたときの起動。
//!
//! 入っているかは毎回 OS に聞く。OS の設定で外されることがあるので、自分では覚えない。

use tauri::AppHandle;

/// この OS で使えるか。
pub fn available() -> bool {
    // テストでは、使えない OS（Linux）でもメニューの動きを確かめる。
    cfg!(feature = "e2e") || platform::available()
}

/// OS に聞くので、主スレッドからは呼ばない。
pub fn is_on(app: &AppHandle) -> bool {
    #[cfg(feature = "e2e")]
    if let Some(on) = crate::e2e::autostart_answer() {
        return on;
    }
    platform::is_on(app)
}

pub fn set(app: &AppHandle, on: bool) -> Result<(), String> {
    #[cfg(feature = "e2e")]
    crate::e2e::autostart_changing(on);
    platform::set(app, on).map_err(|error| error.to_string())
}

/// 利用者ごとの Run キー。タスクマネージャーと「設定」で外すと、Run の値は残り、StartupApproved に印が付く。
#[cfg(windows)]
mod platform {
    use tauri::AppHandle;
    use windows_registry::{Result, CURRENT_USER};

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

    /// インストーラーがアンインストールのときに消す名前（productName）と同じにする。
    fn name(app: &AppHandle) -> &str {
        #[cfg(feature = "e2e")]
        return &app.config().identifier;
        #[cfg(not(feature = "e2e"))]
        &app.package_info().name
    }

    pub fn available() -> bool {
        true
    }

    pub fn is_on(app: &AppHandle) -> bool {
        let name = name(app);
        let registered = CURRENT_USER
            .open(RUN)
            .and_then(|key| key.get_string(name))
            .is_ok();
        let approved = CURRENT_USER
            .open(APPROVED)
            .and_then(|key| key.get_value(name));
        // 先頭が奇数なら外されている。印が無ければ、入ったまま。
        let disabled = approved.is_ok_and(|v| v.first().is_some_and(|flag| flag % 2 == 1));
        registered && !disabled
    }

    pub fn set(app: &AppHandle, on: bool) -> Result<()> {
        let name = name(app);
        let run = CURRENT_USER.create(RUN)?;
        if on {
            let exe = std::env::current_exe()?;
            run.set_string(
                name,
                format!("\"{}\" {}", exe.display(), crate::residency::HIDDEN),
            )?;
        } else if run.get_value(name).is_ok() {
            run.remove_value(name)?;
        }
        // 本人がアプリで選び直したので、前に外した印は消す。
        let approved = CURRENT_USER.create(APPROVED)?;
        if approved.get_value(name).is_ok() {
            approved.remove_value(name)?;
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    pub use crate::macos::login_item::{available, is_on, set};
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use tauri::AppHandle;

    pub fn available() -> bool {
        false
    }

    pub fn is_on(_: &AppHandle) -> bool {
        false
    }

    pub fn set(_: &AppHandle, _: bool) -> Result<(), &'static str> {
        Err("対象外の OS")
    }
}
