//! 画面の変化の知らせ。「変わった」ことだけを渡し、何がどう変わったかは読み直して調べる。

use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use crate::os::{Backend, Native};
use crate::{stuck, Blocklist, Error, Reader, Window};

/// 知らせの準備を待つ時間。相手のアプリが応答しないと終わらない。
const READY: Duration = Duration::from_secs(1);

/// 続けて来た知らせを 1 つにまとめる。
#[derive(Default)]
pub(crate) struct Bell {
    rung: Mutex<bool>,
    wake: Condvar,
}

impl Bell {
    pub(crate) fn ring(&self) {
        *self.rung.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.wake.notify_all();
    }

    fn wait(&self, timeout: Duration) -> bool {
        let rung = self.rung.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut rung, _) = self
            .wake
            .wait_timeout_while(rung, timeout, |rung| !*rung)
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *rung)
    }
}

/// 1 つの窓の変化を待つ口。捨てると、知らせを受けるのをやめる。
///
/// 知らせを出さないアプリや、出し忘れる部品がある。来ないことを「変わっていない」と読まないこと。
pub struct Watch {
    bell: Arc<Bell>,
    /// 閉じると、知らせを受けるスレッドが片付けて終わる。
    _stop: Sender<()>,
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch").finish_non_exhaustive()
    }
}

impl Watch {
    /// 前に `true` を返した後に変化があれば `true`。無ければ `timeout` まで待つ。
    #[must_use]
    pub fn wait(&self, timeout: Duration) -> bool {
        self.bell.wait(timeout)
    }

    pub(crate) fn start<B: Backend>(window: Window, blocked: Blocklist) -> Result<Self, Error> {
        let (ticket, alive) = stuck::enter()?;
        let bell = Arc::new(Bell::default());
        let (stop, stopped) = channel();
        let (ready, is_ready) = channel();
        let ring = Arc::clone(&bell);
        std::thread::Builder::new()
            .name("ui-reader-watch".into())
            .spawn(move || {
                let _alive = alive;
                B::watch(window, &blocked, &ring, &ready, &stopped);
            })
            .map_err(|e| Error::Os(e.raw_os_error().unwrap_or(0)))?;
        match is_ready.recv_timeout(READY) {
            Ok(result) => result?,
            Err(RecvTimeoutError::Timeout) => {
                ticket.abandon();
                return Err(Error::NotResponding);
            }
            Err(RecvTimeoutError::Disconnected) => return Err(Error::Os(0)),
        }
        Ok(Self { bell, _stop: stop })
    }
}

impl Reader {
    /// 窓の変化の知らせを受け取る。準備は 1 秒まで待つ。
    ///
    /// # Errors
    /// 読まない相手・閉じた窓・許可が無いなど、読むときと同じ理由。
    pub fn watch(&self, window: Window) -> Result<Watch, Error> {
        Watch::start::<Native>(window, self.blocklist().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rings_are_merged() {
        let bell = Bell::default();
        assert!(!bell.wait(Duration::from_millis(1)));
        bell.ring();
        bell.ring();
        assert!(bell.wait(Duration::ZERO));
        assert!(!bell.wait(Duration::from_millis(1)));
    }
}
