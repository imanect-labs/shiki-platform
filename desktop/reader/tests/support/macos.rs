//! 試験と測定のために、窓の番号を探す。

use std::ptr::NonNull;

use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_graphics::{
    kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
    CGWindowListCopyWindowInfo, CGWindowListOption,
};

/// `owner` のアプリの、いちばん手前のふつうの窓。
#[allow(dead_code)]
pub fn window_of(owner: &str) -> Option<u32> {
    let found = windows_of(owner)?;
    found
        .iter()
        .find(|(_, layer)| *layer == 0)
        .map(|(id, _)| *id)
}

/// `owner` のプロセスが画面に出している窓の、番号と重なりの段。
pub fn windows_of(owner: &str) -> Option<Vec<(u32, i64)>> {
    let option =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let info: CFRetained<CFArray> = CGWindowListCopyWindowInfo(option, 0)?;
    // SAFETY: この関数は、鍵が CFString、中身が CF のオブジェクトの辞書を並べて返す。
    let info =
        unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(info) };
    let (name, layer, number) = unsafe { (kCGWindowOwnerName, kCGWindowLayer, kCGWindowNumber) };
    let int = |value: CFRetained<CFType>| value.downcast_ref::<CFNumber>()?.as_i64();
    let mut found = Vec::new();
    for window in info.iter() {
        let shown = window.get(name);
        let shown = shown.as_ref().and_then(|v| v.downcast_ref::<CFString>());
        if shown.is_some_and(|v| v.to_string() == owner) {
            let id = window.get(number).and_then(int);
            let id = id.and_then(|id| u32::try_from(id).ok());
            found.extend(id.zip(window.get(layer).and_then(int)));
        }
    }
    Some(found)
}

fn attribute(element: &AXUIElement, name: &'static str) -> Option<CFRetained<CFType>> {
    let mut out = std::ptr::null();
    let name = CFString::from_static_str(name);
    let error = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut out)) };
    // SAFETY: 成功したときは、持ち主がこちらに移ったオブジェクトを指す。
    (error == AXError::Success)
        .then(|| NonNull::new(out.cast_mut()).map(|p| unsafe { CFRetained::from_raw(p) }))
        .flatten()
}

fn elements(element: &AXUIElement, name: &'static str) -> Vec<CFRetained<AXUIElement>> {
    let Some(Ok(list)) = attribute(element, name).map(CFRetained::downcast::<CFArray>) else {
        return Vec::new();
    };
    // SAFETY: AX が返す配列の中身は、すべて CF のオブジェクト。
    let list = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(list) };
    list.iter().filter_map(|e| e.downcast().ok()).collect()
}

fn text(element: &AXUIElement, name: &'static str) -> String {
    let value = attribute(element, name);
    let value = value.as_ref().and_then(|v| v.downcast_ref::<CFString>());
    value.map(ToString::to_string).unwrap_or_default()
}

/// 題名に `title` を含む窓の、文の欄を書き換える（試験の側で画面を変えるため。ライブラリにはこの口は無い）。
#[allow(dead_code)]
pub fn write_text(owner: &str, title: &str, new: &'static str) {
    let pid = owner_pid(owner).unwrap();
    let app = unsafe { AXUIElement::new_application(pid) };
    let windows = elements(&app, "AXWindows");
    let window = windows.iter().find(|w| text(w, "AXTitle").contains(title));
    let mut waiting = vec![window.unwrap().clone()];
    while let Some(element) = waiting.pop() {
        if text(&element, "AXRole") == "AXTextArea" {
            let name = CFString::from_static_str("AXValue");
            let new = CFString::from_static_str(new);
            let error = unsafe { element.set_attribute_value(&name, &new) };
            assert_eq!(error, AXError::Success);
            return;
        }
        waiting.extend(elements(&element, "AXChildren"));
    }
    panic!("文の欄が無い");
}

#[allow(dead_code)]
pub fn owner_pid(owner: &str) -> Option<i32> {
    let option =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let info: CFRetained<CFArray> = CGWindowListCopyWindowInfo(option, 0)?;
    // SAFETY: この関数は、鍵が CFString、中身が CF のオブジェクトの辞書を並べて返す。
    let info =
        unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(info) };
    let (name, pid) = unsafe { (kCGWindowOwnerName, kCGWindowOwnerPID) };
    info.iter().find_map(|window| {
        let shown = window.get(name);
        let shown = shown.as_ref().and_then(|v| v.downcast_ref::<CFString>());
        let found = shown.is_some_and(|v| v.to_string() == owner);
        let pid = window.get(pid).filter(|_| found)?;
        let pid = pid.downcast_ref::<CFNumber>()?.as_i64()?;
        i32::try_from(pid).ok()
    })
}
