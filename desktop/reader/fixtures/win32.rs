//! 試験用の小さな Win32 の画面。`…-MARK` は、出てはいけない（か、深さによって出てよい）目印。
#![allow(dead_code)]

use std::time::Duration;

use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{TCIF_TEXT, TCITEMW, TCM_INSERTITEMW};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "ReaderFixture";
/// 送ると、ボタンの名前を変え、1 つ消し、1 つ足す。
pub const CHANGE: u32 = WM_APP + 1;
/// 送ると、画面の処理を長く止める。
pub const HANG: u32 = WM_APP + 2;

pub const SAVE: i32 = 101;
pub const LOCKED: i32 = 102;
pub const AUTO: i32 = 103;
pub const NAME: i32 = 104;
pub const SECRET: i32 = 105;
const TABS: i32 = 106;
const LIST: i32 = 107;
const NEW: i32 = 108;

unsafe extern "system" fn handle(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match message {
            CHANGE => {
                SetWindowTextW(GetDlgItem(Some(hwnd), SAVE).unwrap(), w!("Store")).unwrap();
                if let Ok(locked) = GetDlgItem(Some(hwnd), LOCKED) {
                    DestroyWindow(locked).unwrap();
                    child(hwnd, "BUTTON", "New", NEW, 0, (300, 10, 100, 28));
                }
            }
            HANG => std::thread::sleep(Duration::from_secs(30)),
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(hwnd, message, w, l),
        }
    }
    LRESULT(0)
}

unsafe fn child(
    parent: HWND,
    class: &str,
    text: &str,
    id: i32,
    style: i32,
    (x, y, width, height): (i32, i32, i32, i32),
) -> HWND {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            &HSTRING::from(class),
            &HSTRING::from(text),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style.cast_unsigned()),
            x,
            y,
            width,
            height,
            Some(parent),
            Some(HMENU(id as isize as *mut _)),
            None,
            None,
        )
        .unwrap()
    }
}

/// 画面を作って、閉じられるまで動かす。
pub fn run() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).ok();
        let class = HSTRING::from(CLASS);
        let instance = GetModuleHandleW(None).unwrap().into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(handle),
            hInstance: instance,
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        });
        let menu = CreateMenu().unwrap();
        let file = CreatePopupMenu().unwrap();
        AppendMenuW(file, MF_STRING, 1, w!("Open")).unwrap();
        AppendMenuW(menu, MF_POPUP, file.0 as usize, w!("File")).unwrap();
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 2, w!("Edit")).unwrap();
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            &class,
            w!("TITLE-MARK - Fixture"),
            WS_OVERLAPPEDWINDOW,
            60,
            60,
            520,
            460,
            None,
            Some(menu),
            Some(instance),
            None,
        )
        .unwrap();

        child(
            hwnd,
            "BUTTON",
            "Save",
            SAVE,
            WS_TABSTOP.0 as i32,
            (10, 10, 120, 28),
        );
        child(
            hwnd,
            "BUTTON",
            "Locked",
            LOCKED,
            WS_DISABLED.0 as i32,
            (140, 10, 120, 28),
        );
        let auto = child(
            hwnd,
            "BUTTON",
            "Auto save",
            AUTO,
            BS_AUTOCHECKBOX,
            (10, 50, 200, 24),
        );
        // BM_SETCHECK で「入」にする。
        SendMessageW(auto, 0x00F1, Some(WPARAM(1)), None);
        child(hwnd, "STATIC", "Your name", 0, 0, (10, 84, 100, 20));
        child(
            hwnd,
            "EDIT",
            "VALUE-MARK",
            NAME,
            WS_BORDER.0 as i32,
            (120, 82, 200, 24),
        );
        child(hwnd, "STATIC", "Secret code", 0, 0, (10, 116, 100, 20));
        let masked = WS_BORDER.0 as i32 | ES_PASSWORD;
        child(
            hwnd,
            "EDIT",
            "HIDDEN-MARK",
            SECRET,
            masked,
            (120, 114, 200, 24),
        );
        let tabs = child(hwnd, "SysTabControl32", "", TABS, 0, (10, 150, 300, 60));
        for (n, name) in ["General", "Detail"].into_iter().enumerate() {
            let mut name: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: PWSTR(name.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                tabs,
                TCM_INSERTITEMW,
                Some(WPARAM(n)),
                Some(LPARAM(&raw const item as isize)),
            );
        }
        let list = child(
            hwnd,
            "LISTBOX",
            "",
            LIST,
            WS_BORDER.0 as i32,
            (10, 220, 200, 60),
        );
        let item = HSTRING::from("ITEM-MARK");
        SendMessageW(
            list,
            LB_ADDSTRING,
            None,
            Some(LPARAM(item.as_ptr() as isize)),
        );
        child(hwnd, "STATIC", "BODY-MARK", 0, 0, (10, 290, 200, 20));

        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        let mut message = MSG::default();
        while GetMessageW(&raw mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }
}
