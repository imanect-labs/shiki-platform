//! ログイン時の起動（SMAppService。macOS 13 以降）。
//!
//! 「システム設定」→「一般」→「ログイン項目」に、このアプリとして出る。そこで外されたことも分かる。

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager};
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use tauri::AppHandle;

use crate::autostart::State;

const fn code(text: [u8; 4]) -> u32 {
    u32::from_be_bytes(text)
}

/// 「アプリを開く」の知らせに付く、起動のきっかけ（`keyAEPropData`）と、その値（`keyAELaunchedAsLogInItem`）。
const OPEN_APPLICATION: u32 = code(*b"oapp");
const REASON: u32 = code(*b"prdt");
const AS_LOGIN_ITEM: u32 = code(*b"lgit");

/// ログイン項目として起動されたか。この起動では引数を渡せないので、OS の知らせで見分ける。
/// 起動の知らせを処理しているあいだ（Tauri の `setup`）にだけ分かる。
pub fn launched_at_login() -> bool {
    let Some(event) = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent() else {
        return false;
    };
    // SAFETY: どちらも状態を読むだけ。型（4 文字の符号は u32）は NSAppleEventDescriptor.h のとおり。
    // 束縛は、CoreServices の束縛を足したときだけ使えるので直接呼ぶ。
    unsafe {
        let id: u32 = msg_send![&*event, eventID];
        if id != OPEN_APPLICATION {
            return false;
        }
        let reason: Option<Retained<NSAppleEventDescriptor>> =
            msg_send![&*event, paramDescriptorForKeyword: REASON];
        reason.is_some_and(|reason| reason.enumCodeValue() == AS_LOGIN_ITEM)
    }
}

fn available() -> bool {
    AnyClass::get(c"SMAppService").is_some()
}

pub fn state(_: &AppHandle) -> State {
    if !available() {
        return State::Unavailable;
    }
    // SAFETY: クラスがあることを確かめた。引数の無い、状態を読むだけの呼び出し。
    match unsafe { SMAppService::mainAppService().status() } {
        SMAppServiceStatus::Enabled => State::On,
        _ => State::Off,
    }
}

pub fn set(_: &AppHandle, on: bool) -> Result<(), String> {
    if !available() {
        return Err("この版の macOS では使えません".to_owned());
    }
    // SAFETY: クラスがあることを確かめた。
    unsafe {
        let service = SMAppService::mainAppService();
        let done = if on {
            service.registerAndReturnError()
        } else {
            service.unregisterAndReturnError()
        };
        if on && service.status() == SMAppServiceStatus::RequiresApproval {
            // OS の設定で外されている。アプリからは戻せないので、その画面を開く。
            SMAppService::openSystemSettingsLoginItems();
            return Ok(());
        }
        done.map_err(|error| error.localizedDescription().to_string())
    }
}
