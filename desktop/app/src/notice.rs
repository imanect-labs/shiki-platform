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

/// 閉じるまで待つ知らせ。窓を出せないときのように、通知では見落とされて困るときだけに使う。主スレッドで呼ぶ。
pub fn alert(title: &str, body: &str) {
    #[cfg(feature = "e2e")]
    {
        let _ = body;
        crate::e2e::log("alert", title);
    }
    #[cfg(all(windows, not(feature = "e2e")))]
    message_box(title, body);
    #[cfg(all(target_os = "macos", not(feature = "e2e")))]
    crate::macos::notification::alert(title, body);
    #[cfg(not(any(windows, target_os = "macos", feature = "e2e")))]
    eprintln!("{title}: {body}");
}

#[cfg(all(windows, not(feature = "e2e")))]
#[allow(unsafe_code)]
fn message_box(title: &str, body: &str) {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    // SAFETY: 渡した文字列は、閉じて返るまで生きている。
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(body),
            &HSTRING::from(title),
            MB_OK | MB_ICONERROR,
        );
    }
}
