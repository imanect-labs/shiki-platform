//! 組織の設定（docs/shiki-desktop.md §9・docs/desktop/update.md）。
//!
//! 端末管理ツールで配った値（Windows はグループポリシー、macOS は強制の管理環境設定）を読み、本人の設定と
//! サーバーの禁止を合わせて、アプリが従う値を 1 つにする。強さは サーバーの禁止 > 組織 > 本人。
//! 読めない値や型の違う値は、制限する側に倒す。

mod effective;
mod key;
mod layer;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

pub use effective::{Effective, Person, ServerChoice, ServerPolicy, Setting, Source, UpdateBlock};
pub use key::{Feature, Key, Kind, POLICY_PATH, PREFERENCE_DOMAIN};
pub use layer::{Layer, Managed, NameMatch, Problem, RawValue};

/// この PC の組織の設定を読む。Windows と macOS 以外では、組織の設定は無い。
///
/// 値は後から変わり得るので、覚えたままにせず、使うたびに読み直す。
pub fn read_system() -> Managed {
    #[cfg(windows)]
    return windows::read();
    #[cfg(target_os = "macos")]
    return macos::read(PREFERENCE_DOMAIN);
    #[cfg(not(any(windows, target_os = "macos")))]
    return Managed::default();
}
