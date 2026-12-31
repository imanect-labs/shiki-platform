//! 対象外の OS（開発とテストのために、ビルドだけは通す）。

use super::*;

pub(crate) struct Backend;

impl super::Backend for Backend {
    type Handle = ();
    type Cursor = ();

    fn new() -> Result<Self, Error> {
        Err(Error::Unsupported)
    }

    fn open(
        &mut self,
        _: Window,
        _: Depth,
        _: &Blocklist,
        _: Instant,
    ) -> Result<(String, ()), Error> {
        Err(Error::Unsupported)
    }

    fn step(&mut self, (): (), _: Instant) -> Result<Batch<(), ()>, StepError> {
        Err(StepError::Fatal(Error::Unsupported))
    }

    fn refresh(&mut self, (): &(), _: Depth) -> Result<Raw, StepError> {
        Err(StepError::Fatal(Error::Unsupported))
    }

    fn watch(
        _: Window,
        _: &Blocklist,
        _: &Arc<Bell>,
        ready: &Sender<Result<(), Error>>,
        _: &Receiver<()>,
    ) {
        // 受け手がもう待っていなければ、伝える相手がいないだけ。
        ready.send(Err(Error::Unsupported)).ok();
    }
}
