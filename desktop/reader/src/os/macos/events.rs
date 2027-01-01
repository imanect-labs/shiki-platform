//! 画面の変化の知らせ（`AXObserver`）。

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFRetained, CFRunLoop, CFString};

use super::{attribute, find, string, Wait};
use crate::watch::Bell;
use crate::{Blocklist, Error, Window};

/// 窓そのものに頼む知らせ。
const OF_WINDOW: &[&str] = &[
    "AXUIElementDestroyed",
    "AXTitleChanged",
    "AXMoved",
    "AXResized",
    "AXWindowMoved",
    "AXWindowResized",
    "AXSheetCreated",
];

/// 中の部品についての知らせ。窓に頼んでも届かないのでアプリに頼み、届いたときに窓で絞る（`concerns`）。
/// どちらも、対応していないものは断られるが、残りは使える。
const OF_PARTS: &[&str] = &[
    "AXCreated",
    "AXValueChanged",
    "AXTitleChanged",
    "AXLayoutChanged",
    "AXMenuOpened",
    "AXMenuClosed",
    "AXRowCountChanged",
    "AXRowExpanded",
    "AXRowCollapsed",
    "AXSelectedChildrenChanged",
    "AXSelectedRowsChanged",
    "AXFocusedUIElementChanged",
];

/// 知らせの出どころを尋ねるときの待ち時間。
const ASK: Duration = Duration::from_millis(200);

/// 知らせを受ける所に渡すもの。
struct Target {
    bell: Arc<Bell>,
    window: CFRetained<AXUIElement>,
}

/// 止めてよいかを確かめる間隔（秒）。知らせそのものは、この間も待たずに届く。
const SLICE: f64 = 0.25;

/// 中身は見ずに、見ている窓の中のことなら鳴らす。
unsafe extern "C-unwind" fn ring(
    _: NonNull<AXObserver>,
    element: NonNull<AXUIElement>,
    _: NonNull<CFString>,
    target: *mut c_void,
) {
    // SAFETY: `watch` が持つ `Target` の参照。知らせは `watch` の中の run loop からしか届かないので、まだ生きている。
    let target = unsafe { &*target.cast_const().cast::<Target>() };
    // SAFETY: OS が、呼び出しの間だけ有効な部品を渡す。
    if concerns(unsafe { element.as_ref() }, &target.window) {
        target.bell.ring();
    }
}

/// `element` が `window` の中のものか。どの窓のものか分からないとき（メニューや、もう消えた部品）は、
/// 知らせを落とさないように「中のもの」とする。
fn concerns(element: &AXUIElement, window: &AXUIElement) -> bool {
    if element == window {
        return true;
    }
    let wait = Wait::until(Instant::now() + ASK);
    if let Ok(Some(role)) = string(element, "AXRole", wait) {
        if role == "AXWindow" {
            return false;
        }
    }
    match attribute(element, "AXWindow", wait) {
        Ok(Some(owner)) => owner
            .downcast_ref::<AXUIElement>()
            .is_none_or(|owner| owner == window),
        _ => true,
    }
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
    let Ok((observer, target)) = begun else {
        return;
    };
    let mode = unsafe { kCFRunLoopDefaultMode };
    while stop.try_recv() == Err(TryRecvError::Empty) {
        CFRunLoop::run_in_mode(mode, SLICE, false);
    }
    // 登録を消してから、知らせに渡したものを手放す。
    drop(observer);
    drop(target);
}

/// 登録した受け手と、それに渡したもの。
type Watching = (CFRetained<AXObserver>, Box<Target>);

fn begin(window: Window, blocked: &Blocklist, bell: &Arc<Bell>) -> Result<Watching, Error> {
    super::permitted()?;
    // 呼ぶ側は 1 秒で戻る。
    let wait = Wait::until(Instant::now() + Duration::from_secs(1));
    let (pid, window, _) = find(window, blocked, wait)?;
    let mut out = std::ptr::null_mut();
    let error = unsafe { AXObserver::create(pid, Some(ring), NonNull::from(&mut out)) };
    let observer = NonNull::new(out).filter(|_| error == AXError::Success);
    // SAFETY: 成功したので、持ち主がこちらに移った AXObserver を指す。
    let observer = unsafe { CFRetained::from_raw(observer.ok_or(Error::Os(error.0))?) };

    let app = unsafe { AXUIElement::new_application(pid) };
    wait.hold(&app);
    let target = Box::new(Target {
        bell: Arc::clone(bell),
        window,
    });
    wait.hold(&target.window);
    let context = std::ptr::from_ref::<Target>(&target).cast_mut();
    let of_window = OF_WINDOW.iter().map(|name| (&*target.window, *name));
    let of_parts = OF_PARTS.iter().map(|name| (&*app, *name));
    let mut last = AXError::Success;
    let mut any = false;
    for (element, name) in of_window.chain(of_parts) {
        let name = CFString::from_static_str(name);
        // SAFETY: `target` は Box の中で動かず、知らせの届くこのスレッドの `watch` が終わるまで生きている。
        let error = unsafe { observer.add_notification(element, &name, context.cast()) };
        any |= error == AXError::Success;
        last = error;
    }
    if !any {
        return Err(Error::Os(last.0));
    }
    let run_loop = CFRunLoop::current().ok_or(Error::Os(0))?;
    let source = unsafe { observer.run_loop_source() };
    run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
    Ok((observer, target))
}
