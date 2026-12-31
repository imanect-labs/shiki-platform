//! 開いているアプリの部品（ボタン・メニュー・入力欄など）を読み、1 つずつ番号を付けたテキストにする。**読むだけ**で、押す・入力する・
//! フォーカスを移す関数は持たない。
//!
//! 窓は呼ぶ側が 1 つ渡す。窓を探す・並べる関数も持たない。アプリの部品の名前と文は、相手のアプリが決めた
//! 信頼しない文字として扱うこと。エラーと `Debug` の表示には、それらを入れない。
//!
//! 測った結果と限界は `docs/desktop/ui-reader.md`。

// 対象外の OS では、型の検査と OS に依らないテストだけを通す。
#![cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]

mod blocked;
mod diff;
mod error;
mod os;
mod reader;
mod snapshot;
mod stuck;
mod tree;
mod watch;

pub use blocked::{BlockReason, Blocklist};
pub use diff::{Added, Changes, Update};
pub use error::Error;
pub use reader::{Limits, Options, Reader};
pub use snapshot::{
    Actions, Checked, Depth, Element, Incomplete, Kind, Rect, RefId, RefParseError, Snapshot,
};
pub use watch::Watch;

/// 読む窓。選ぶのは呼ぶ側。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Window(u64);

impl Window {
    /// Windows の `HWND` の値。子の窓を渡すと、それを載せている一番外の窓を読む。
    #[cfg(windows)]
    #[must_use]
    pub fn from_hwnd(hwnd: isize) -> Self {
        Self(hwnd.cast_unsigned() as u64)
    }

    /// macOS の窓の番号（`CGWindowID`）。
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn from_window_id(id: u32) -> Self {
        Self(u64::from(id))
    }

    pub(crate) fn raw(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
impl Window {
    pub(crate) fn fake(id: u64) -> Self {
        Self(id)
    }
}
