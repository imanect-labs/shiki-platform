//! macOS だけの部品。
#![allow(unsafe_code)]

pub mod login_item;
mod navigation;
pub mod notification;
mod window;

pub use login_item::launched_at_login;
pub use navigation::forget;
#[cfg(feature = "e2e")]
pub use navigation::live_webviews;
pub use window::{after_full_screen, trim_context_menu};
#[cfg(feature = "e2e")]
pub use window::{processes, right_click};

use objc2_web_kit::WKWebView;
use tauri::webview::PlatformWebview;

use crate::load::Report;

/// 窓の移動の受け手を差し替える（枠の読み込みを通し、読み込みの結果を伝える）。最初の移動の前に呼ぶ。
pub fn watch_navigation(
    label: String,
    webview: &PlatformWebview,
    report: impl Fn(Report) + 'static,
) {
    // SAFETY: Tauri はこの窓の WKWebView を指すポインタを、窓が生きているあいだに主スレッドで渡す。
    let webview: &WKWebView = unsafe { &*webview.inner().cast::<WKWebView>() };
    navigation::install(label, webview, report);
}

/// OS がこの利用者だけのために作る、短いパスのフォルダ。一時フォルダと違い、使っているあいだに掃除されない。
pub fn user_cache_dir() -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let mut buffer = [0_u8; libc::PATH_MAX as usize];
    // SAFETY: 書き込み先と、その長さを渡す。終わりの 0 を含めた長さが返り、失敗なら 0。
    let length = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    match length {
        0 => Err(std::io::Error::last_os_error()),
        length if length > buffer.len() => Err(std::io::ErrorKind::InvalidFilename.into()),
        length => Ok(std::ffi::OsStr::from_bytes(&buffer[..length - 1]).into()),
    }
}
