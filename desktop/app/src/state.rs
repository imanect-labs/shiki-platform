//! アプリ全体で 1 つの状態。

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use shiki_desktop_policy::{Policy, ServerAddress};
use url::Url;

use crate::external::Throttle;
use crate::settings::Settings;

/// 同梱画面に何を出すか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    /// 保存したアドレスへつなぐ。無ければ入力を待つ。
    Start,
    /// 「接続先を変える」。
    Edit,
    /// 使っている途中でつながらなくなった。
    Lost(String),
}

pub struct Inner {
    pub settings: Settings,
    pub screen: Screen,
    /// つないでいる Shiki。Web の窓が無いあいだは `None`。
    pub policy: Option<Policy>,
    /// つながらなくなったときに、どの窓が何を開こうとしていたか。戻ったら、それぞれの窓で続ける。
    pub resume: BTreeMap<String, Url>,
    pub external: Throttle,
    pub next_window: u32,
    /// 窓ごとの、最後に始めた接続の確認の番号。古い確認の結果は捨てる。
    pub checks: BTreeMap<String, u64>,
}

pub struct AppState(Mutex<Inner>);

impl AppState {
    pub fn new(settings: Settings) -> Self {
        Self(Mutex::new(Inner {
            settings,
            screen: Screen::Start,
            policy: None,
            resume: BTreeMap::new(),
            external: Throttle::default(),
            next_window: 1,
            checks: BTreeMap::new(),
        }))
    }

    /// 途中で panic した相手がいても、状態は 1 文ずつしか変えないので読み続けてよい。
    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn server(&self) -> Option<ServerAddress> {
        self.lock().policy.as_ref().map(|p| p.server().clone())
    }
}
