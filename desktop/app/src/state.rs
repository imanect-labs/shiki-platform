//! アプリ全体で 1 つの状態。

use std::collections::BTreeMap;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard, PoisonError};

use shiki_desktop_policy::{Policy, ServerAddress};
use tauri::async_runtime::JoinHandle;
use url::Url;

use crate::external::Throttle;
use crate::geometry;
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
    /// 読み込みに失敗した窓と、その行き先。「もう一度」が通ったら、それぞれの窓で続ける。
    pub resume: BTreeMap<String, Url>,
    /// 出ている画面を開き直したときの確認が、失敗したままか。画面は無事なので `resume` には入れない。
    pub unanswered: bool,
    pub external: Throttle,
    pub next_window: u32,
    /// 窓ごとの、進んでいる接続の確認。窓 1 枚に 1 つまでなので、同時に走る数は窓の数を超えない。
    pub checks: BTreeMap<String, Check>,
    pub next_check: u64,
    /// 同梱画面が頼んだ接続の番号。新しく頼まれたら、前の分は結果が届いても使わない。
    pub connection: u64,
    /// 上の接続が進んでいる最中か。
    pub connecting: bool,
    pub geometry: geometry::Store,
    /// 本体の窓を隠すと決めたか。macOS の全画面では、抜け終えてから隠すまでに間がある。
    pub hiding: bool,
    pub setup: Setup,
    /// 本体の窓の後片付けが済んだら知らせる先。
    pub web_closed: Option<Sender<()>>,
}

/// 同梱画面の窓を捨てる段取り。捨てると決めた窓を、開き直しで使わないようにする。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setup {
    /// 使っている。窓が無いときも。
    Kept,
    /// 隠してあり、この番号の予定で捨てる。開き直せば取りやめる。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Leaving(u64),
    /// 捨てている途中。`reopen` なら、片付いてから新しく開く。
    Closing { reopen: bool },
}

pub struct Check {
    pub number: u64,
    /// 画面はもう出ている（開き直したときの確認）。失敗しても、その画面は読み込み直さない。
    pub shown: bool,
    pub task: JoinHandle<()>,
}

impl Inner {
    /// 窓が次の画面へ進んだか、閉じた。前の画面の確認と再試行先は、もう関係ない。
    pub fn forget(&mut self, label: &str) {
        self.resume.remove(label);
        if let Some(check) = self.checks.remove(label) {
            check.task.abort();
        }
    }

    /// 進んでいる接続を無かったことにして、新しい番号を配る。
    pub fn restart_connection(&mut self) -> u64 {
        self.connection += 1;
        self.connecting = false;
        self.connection
    }
}

pub struct AppState(Mutex<Inner>);

impl AppState {
    pub fn new(settings: Settings, geometry: geometry::Store) -> Self {
        Self(Mutex::new(Inner {
            settings,
            screen: Screen::Start,
            policy: None,
            resume: BTreeMap::new(),
            unanswered: false,
            external: Throttle::default(),
            next_window: 1,
            checks: BTreeMap::new(),
            next_check: 0,
            connection: 0,
            connecting: false,
            geometry,
            hiding: false,
            setup: Setup::Kept,
            web_closed: None,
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
