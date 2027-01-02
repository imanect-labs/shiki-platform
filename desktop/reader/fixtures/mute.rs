//! 試験用の、パスワードかどうかに答えない入力欄。値を尋ねられたら、窓の題名を `ASKED` に変えて知らせる。
//! 入れた文字を、欄の中の文の部品としても出す。欄の種類は、入力欄か文書のどちらか。
#![allow(dead_code)]
// UI Automation の定数の名前は、Microsoft のまま使う。
#![allow(non_upper_case_globals)]

use std::sync::atomic::{AtomicI32, Ordering};

use windows::core::{implement, w, IUnknown, IUnknownImpl, Interface, BOOL, BSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const TITLE: &str = "Quiet";
pub const FIELD: &str = "Mute field";

static CONTROL: AtomicI32 = AtomicI32::new(0);

#[implement(IRawElementProviderSimple, IValueProvider)]
struct Field(HWND);

impl IRawElementProviderSimple_Impl for Field_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        if id == UIA_ValuePatternId {
            self.to_interface::<IValueProvider>().cast()
        } else {
            Err(windows::core::Error::empty())
        }
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        Ok(match id {
            UIA_ControlTypePropertyId => VARIANT::from(CONTROL.load(Ordering::Relaxed)),
            UIA_NamePropertyId => VARIANT::from(FIELD),
            UIA_IsEnabledPropertyId | UIA_IsControlElementPropertyId => VARIANT::from(true),
            // 「対応していない」と答える。UI Automation は、ほかの答えで補わない。
            UIA_IsPasswordPropertyId => {
                VARIANT::from(unsafe { UiaGetReservedNotSupportedValue() }?)
            }
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(self.0) }
    }
}

impl IValueProvider_Impl for Field_Impl {
    fn SetValue(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn Value(&self) -> windows::core::Result<BSTR> {
        unsafe { SetWindowTextW(GetParent(self.0)?, w!("ASKED")) }?;
        Ok(BSTR::from("ASKED-MARK"))
    }

    fn IsReadOnly(&self) -> windows::core::Result<BOOL> {
        Ok(false.into())
    }
}

unsafe extern "system" fn field(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if message == WM_GETOBJECT && l.0 as i32 == UiaRootObjectId {
            let provider: IRawElementProviderSimple = Field(hwnd).into();
            return UiaReturnRawElementProvider(hwnd, w, l, &provider);
        }
        DefWindowProcW(hwnd, message, w, l)
    }
}

unsafe extern "system" fn frame(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if message == WM_DESTROY {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, message, w, l)
    }
}

/// 画面を作って、閉じられるまで動かす。`document` なら、欄を文書の種類で出す。
pub fn run(document: bool) {
    let control = if document {
        UIA_DocumentControlTypeId
    } else {
        UIA_EditControlTypeId
    };
    CONTROL.store(control.0, Ordering::Relaxed);
    unsafe {
        let instance = GetModuleHandleW(None).unwrap().into();
        for (name, handle) in [
            (
                w!("ReaderMuteFrame"),
                frame as unsafe extern "system" fn(_, _, _, _) -> _,
            ),
            (w!("ReaderMuteField"), field),
        ] {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(handle),
                hInstance: instance,
                lpszClassName: name,
                ..Default::default()
            });
        }
        let none = WINDOW_EX_STYLE(0);
        let title = windows::core::HSTRING::from(TITLE);
        let parent = CreateWindowExW(
            none,
            w!("ReaderMuteFrame"),
            &title,
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            80,
            80,
            400,
            200,
            None,
            None,
            Some(instance),
            None,
        )
        .unwrap();
        let style = WS_CHILD | WS_VISIBLE;
        let (class, text) = (w!("ReaderMuteField"), w!(""));
        let field = CreateWindowExW(
            none,
            class,
            text,
            style,
            20,
            20,
            200,
            30,
            Some(parent),
            None,
            Some(instance),
            None,
        )
        .unwrap();
        CreateWindowExW(
            none,
            w!("STATIC"),
            w!("TYPED-MARK"),
            style,
            0,
            0,
            150,
            20,
            Some(field),
            None,
            Some(instance),
            None,
        )
        .unwrap();
        let mut message = MSG::default();
        while GetMessageW(&raw mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }
}
