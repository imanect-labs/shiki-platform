//! OS ごとの実装。ここは事実を集めて返すだけで、断る・通すは `policy` が決める。
//!
//! どの OS も同じ形の関数を持つ:
//! - `open_root(path)` 許可したフォルダを、最後の要素のリンクをたどらずに開く
//! - `probe(dir, name)` 中身に触らず（待たされず・ダウンロードを起こさず）に調べる。リンクはたどらない
//! - `open_dir` / `open_list` / `open_file` `dir` の直下の `name` を、リンクをたどらずに開く
//! - `facts(handle)` 開いたハンドルの事実
//! - `read_at` / `DirReader` ハンドルからの読み取り
//! - `NoDownload::new()` 生きている間、このスレッドの I/O が未取得の中身を取りに行かないようにする

use std::time::SystemTime;

use crate::policy::Class;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::NoDownload;

/// macOS 以外では、開くときの指定（Windows）で足りるか、未取得という状態が無い（Linux）。
#[cfg(not(target_os = "macos"))]
pub(crate) struct NoDownload;

#[cfg(not(target_os = "macos"))]
impl NoDownload {
    // macOS と形をそろえるため Result を返す。
    #[allow(clippy::unnecessary_wraps)]
    pub(crate) fn new() -> crate::error::Result<Self> {
        Ok(Self)
    }
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

/// 一覧の 1 件の、判定前の事実。
pub(crate) struct RawEntry {
    pub(crate) name: String,
    pub(crate) name_is_lossy: bool,
    pub(crate) class: Class,
    pub(crate) not_downloaded: bool,
    /// 一覧から分からない OS では `None`。
    pub(crate) volume: Option<u64>,
    pub(crate) size: u64,
    pub(crate) modified: Option<SystemTime>,
}
