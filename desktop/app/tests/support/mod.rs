//! 結合テストの相手（偽のサイト）と、アプリの操り方。

// テストのファイルごとに、使う分が違う。
#![allow(dead_code)]

mod app;
mod site;

use std::time::{Duration, Instant};

pub use app::App;
pub use site::{Site, World};

/// CI の遅いランナーで WebView の初回の起動に数十秒かかることがある。
const TIMEOUT: Duration = Duration::from_secs(60);

pub fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < TIMEOUT, "待ちきれなかった: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
