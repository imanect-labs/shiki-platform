//! 戻ってこない OS の呼び出しで止まったスレッドを数え、増えすぎないようにする。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use crate::Error;

/// 見捨てたスレッドを、同時にいくつまで許すか。
const MAX: usize = 4;
static STUCK: AtomicUsize = AtomicUsize::new(0);

/// 呼ぶ側が持つ札。
pub(crate) struct Ticket(Arc<AtomicBool>);

/// スレッドが持つ札。見捨てられた後にスレッドが終わったら、数から引く。
pub(crate) struct Alive(Arc<AtomicBool>);

/// 新しいスレッドを始める前に取る。
pub(crate) fn enter() -> Result<(Ticket, Alive), Error> {
    if STUCK.load(Ordering::Relaxed) >= MAX {
        return Err(Error::Busy);
    }
    let flag = Arc::new(AtomicBool::new(false));
    Ok((Ticket(Arc::clone(&flag)), Alive(flag)))
}

impl Ticket {
    /// もう待たない。スレッドは、OS の呼び出しが終わりしだい自分で終わる。
    pub(crate) fn abandon(self) {
        STUCK.fetch_add(1, Ordering::Relaxed);
        self.0.store(true, Ordering::Release);
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        if self.0.load(Ordering::Acquire) {
            STUCK.fetch_sub(1, Ordering::Relaxed);
        }
    }
}
