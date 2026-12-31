//! 試験と測定のために、窓の番号を探す。

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_graphics::{
    kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerName, CGWindowListCopyWindowInfo,
    CGWindowListOption,
};

/// `owner` のアプリの、いちばん手前のふつうの窓。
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
