//! OS ごとの読み方。`unsafe` はこの下だけに置く。

use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

use crate::tree::{Batch, Raw, StepError};
use crate::watch::Bell;
use crate::{Blocklist, Depth, Error, Window};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(windows, target_os = "macos")))]
mod unsupported;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub(crate) use macos::Backend as Native;
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) use unsupported::Backend as Native;
#[cfg(windows)]
pub(crate) use windows::Backend as Native;

/// 読む仕事のスレッドの中だけで使う。OS の取っ手を別のスレッドへ渡さない。
pub(crate) trait Backend: Sized + 'static {
    type Handle: 'static;
    type Cursor: 'static;

    fn new() -> Result<Self, Error>;

    /// 読んでよい窓かを確かめ、題名と、最初の読み場所を返す。
    fn open(
        &mut self,
        window: Window,
        depth: Depth,
        blocked: &Blocklist,
        deadline: Instant,
    ) -> Result<(String, Self::Cursor), Error>;

    /// 1 か所を読む。1 回の問い合わせが、できるだけ `deadline` を超えないようにする。
    fn step(
        &mut self,
        cursor: Self::Cursor,
        deadline: Instant,
    ) -> Result<Batch<Self::Handle, Self::Cursor>, StepError>;

    /// `open` した窓の、今の題名。
    fn title(&mut self) -> Option<String> {
        None
    }

    /// `open` した窓を読み終えた。`complete` は、最後まで読めたか。
    fn finished(&mut self, _complete: bool) {}

    /// 次の仕事が来るまでの間に、次に速く読むための調べものを少しだけ進める。もう無ければ `false`。
    fn idle(&mut self) -> bool {
        false
    }

    /// 前に読んだ部品の、今の状態。
    fn refresh(&mut self, handle: &Self::Handle, depth: Depth) -> Result<Raw, StepError>;

    /// 窓の変化を待ち、変わるたびに `bell` を鳴らす。準備ができたら `ready` に知らせ、`stop` が閉じたら戻る。
    fn watch(
        window: Window,
        blocked: &Blocklist,
        bell: &Arc<Bell>,
        ready: &Sender<Result<(), Error>>,
        stop: &Receiver<()>,
    );
}
