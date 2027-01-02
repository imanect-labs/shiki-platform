//! 戻ってこない OS の呼び出しで止まったスレッドを数え、増えすぎないようにする。

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;

use crate::Error;

/// 見捨てたスレッドを、同時にいくつまで許すか。
const MAX: usize = 4;
static STUCK: AtomicUsize = AtomicUsize::new(0);

/// 札の状態。見捨てるのと終わるのは、どちらが先に起きてもよい。後から来た方が、もう一方を見て数を戻す。
const RUNNING: u8 = 0;
const ABANDONED: u8 = 1;
const ENDED: u8 = 2;

/// 呼ぶ側が持つ札。
pub(crate) struct Ticket(Arc<AtomicU8>);

/// スレッドが持つ札。見捨てられた後にスレッドが終わったら、数から引く。
pub(crate) struct Alive(Arc<AtomicU8>);

/// 新しいスレッドを始める前に取る。
pub(crate) fn enter() -> Result<(Ticket, Alive), Error> {
    if STUCK.load(Ordering::Acquire) >= MAX {
        return Err(Error::Busy);
    }
    let flag = Arc::new(AtomicU8::new(RUNNING));
    Ok((Ticket(Arc::clone(&flag)), Alive(flag)))
}

impl Ticket {
    /// もう待たない。スレッドは、OS の呼び出しが終わりしだい自分で終わる。
    pub(crate) fn abandon(self) {
        // 先に足す。逆にすると、すぐ終わったスレッドが、足す前の数から引いてしまう。
        STUCK.fetch_add(1, Ordering::AcqRel);
        if self.0.swap(ABANDONED, Ordering::AcqRel) == ENDED {
            STUCK.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        if self.0.swap(ENDED, Ordering::AcqRel) == ABANDONED {
            STUCK.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ほかの試験も同じ数を動かすので、増え残りは、上限より多く繰り返して見つける。
    #[test]
    fn ending_and_abandoning_in_either_order_leaves_nothing_behind() {
        for _ in 0..MAX * 25 {
            let (ticket, alive) = wait_for_seat();
            drop(alive);
            ticket.abandon();
            let (ticket, alive) = wait_for_seat();
            ticket.abandon();
            drop(alive);
        }
    }

    fn wait_for_seat() -> (Ticket, Alive) {
        for _ in 0..500 {
            if let Ok(seat) = enter() {
                return seat;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("終わったスレッドが数に残っている");
    }
}
