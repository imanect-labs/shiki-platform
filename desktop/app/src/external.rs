//! 窓の中で開かないリンクを、いつものブラウザに渡す。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use url::Url;

/// 画面の JavaScript は、人の操作なしにも移動を起こせる。ブラウザのタブを開き続けられないように数を絞る。
const LIMIT: usize = 5;
const WINDOW: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Throttle(VecDeque<Instant>);

impl Throttle {
    pub fn allow(&mut self, now: Instant) -> bool {
        while self
            .0
            .front()
            .is_some_and(|at| now.duration_since(*at) >= WINDOW)
        {
            self.0.pop_front();
        }
        if self.0.len() >= LIMIT {
            return false;
        }
        self.0.push_back(now);
        true
    }
}

/// 呼ぶ前に `Policy::decide` で `External`（http・https・mailto）と決まっていること。
pub fn open(url: &Url) {
    #[cfg(feature = "e2e")]
    {
        crate::e2e::log("external", url.as_str());
    }
    #[cfg(not(feature = "e2e"))]
    if let Err(error) = open::that_detached(url.as_str()) {
        eprintln!("ブラウザで開けませんでした: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_cannot_flood_the_browser() {
        let start = Instant::now();
        let mut throttle = Throttle::default();
        for _ in 0..LIMIT {
            assert!(throttle.allow(start));
        }
        assert!(!throttle.allow(start + WINDOW / 2));
        assert!(throttle.allow(start + WINDOW));
    }
}
