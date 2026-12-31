//! 画面の変化の知らせ（`AXObserver`）。

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::Arc;

use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFRetained, CFRunLoop, CFString};

use super::find;
use crate::watch::Bell;
use crate::{Blocklist, Error, Window};

/// アプリに頼む知らせ。対応していないものは断られるが、残りは使える。
const NOTIFICATIONS: &[&str] = &[
    "AXCreated",
    "AXUIElementDestroyed",
    "AXValueChanged",
    "AXTitleChanged",
    "AXLayoutChanged",
    "AXResized",
    "AXMoved",
    "AXWindowMoved",
    "AXWindowResized",
    "AXSheetCreated",
    "AXMenuOpened",
    "AXMenuClosed",
    "AXRowCountChanged",
    "AXRowExpanded",
    "AXRowCollapsed",
    "AXSelectedChildrenChanged",
    "AXSelectedRowsChanged",
    "AXFocusedUIElementChanged",
];

/// 止めてよいかを確かめる間隔（秒）。知らせそのものは、この間も待たずに届く。
const SLICE: f64 = 0.25;

/// 中身を見ずに鳴らすだけ。
unsafe extern "C-unwind" fn ring(
    _: NonNull<AXObserver>,
    _: NonNull<AXUIElement>,
    _: NonNull<CFString>,
    bell: *mut c_void,
) {
    // SAFETY: `watch` が渡した `Bell` の参照。知らせは `watch` の中の run loop からしか届かないので、まだ生きている。
    unsafe { &*bell.cast_const().cast::<Bell>() }.ring();
}

pub(super) fn watch(
    window: Window,
    blocked: &Blocklist,
    bell: &Arc<Bell>,
    ready: &Sender<Result<(), Error>>,
    stop: &Receiver<()>,
) {
    let begun = begin(window, blocked, bell);
    // 受け手がもう待っていなければ、下の `try_recv` がすぐに終わりを知らせる。
    ready.send(begun.as_ref().map(|_| ()).map_err(|e| *e)).ok();
    let Ok(_observer) = begun else { return };
    let mode = unsafe { kCFRunLoopDefaultMode };
    while stop.try_recv() == Err(TryRecvError::Empty) {
        CFRunLoop::run_in_mode(mode, SLICE, false);
    }
    // スレッドが終わると run loop ごと片付き、`_observer` を手放すと登録も消える。
}

fn begin(
    window: Window,
    blocked: &Blocklist,
    bell: &Arc<Bell>,
) -> Result<CFRetained<AXObserver>, Error> {
    super::permitted()?;
    // 前の読み取りが残した短い待ち時間を引き継がない（呼ぶ側は 1 秒で戻る）。
    let _ = unsafe { AXUIElement::new_system_wide().set_messaging_timeout(1.0) };
    let (pid, _, _) = find(window, blocked)?;
    let mut out = std::ptr::null_mut();
    let error = unsafe { AXObserver::create(pid, Some(ring), NonNull::from(&mut out)) };
    let observer = NonNull::new(out).filter(|_| error == AXError::Success);
    // SAFETY: 成功したので、持ち主がこちらに移った AXObserver を指す。
    let observer = unsafe { CFRetained::from_raw(observer.ok_or(Error::Os(error.0))?) };

    let app = unsafe { AXUIElement::new_application(pid) };
    let mut last = AXError::Success;
    let mut any = false;
    for name in NOTIFICATIONS {
        let name = CFString::from_static_str(name);
        // SAFETY: `bell` は、知らせの届くこのスレッドの `watch` が終わるまで生きている。
        let error =
            unsafe { observer.add_notification(&app, &name, Arc::as_ptr(bell).cast_mut().cast()) };
        any |= error == AXError::Success;
        last = error;
    }
    if !any {
        return Err(Error::Os(last.0));
    }
    let run_loop = CFRunLoop::current().ok_or(Error::Os(0))?;
    let source = unsafe { observer.run_loop_source() };
    run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
    Ok(observer)
}
