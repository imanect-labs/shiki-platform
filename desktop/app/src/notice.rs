//! OS の通知で短く知らせる。
//!
//! `tauri-plugin-notification` は、Shiki を映す窓にもスクリプトを差し込むので使わない。

use tauri::AppHandle;

/// 出せなくても（利用者が通知を切っている、など）アプリは続ける。
pub fn show(app: &AppHandle, title: &str, body: &str) {
    #[cfg(feature = "e2e")]
    {
        let _ = (app, body);
        crate::e2e::log("notice", title);
    }
    #[cfg(all(windows, not(feature = "e2e")))]
    {
        let toast = tauri_winrt_notification::Toast::new(&app.config().identifier)
            .title(title)
            .text1(body)
            .sound(None);
        if let Err(error) = toast.show() {
            eprintln!("通知を出せませんでした: {error}");
        }
    }
    #[cfg(all(target_os = "macos", not(feature = "e2e")))]
    {
        let _ = app;
        crate::macos::notification::show(title, body);
    }
    #[cfg(not(any(windows, target_os = "macos", feature = "e2e")))]
    {
        let _ = app;
        eprintln!("{title}: {body}");
    }
}
