//! いつ確かめ、いつ入れるか。時計も OS も見ない純粋な関数で、呼ぶ側が状態を渡す。
//!
//! 呼ぶのは、起動したとき、[`Plan::wake_at`] の時刻、返した [`Action`] が終わったとき、同期・書込み・承認が終わったとき、
//! 窓や電源の状態が変わったとき、終了するとき、本人が操作したとき。
//! `wake_at` が `None` なら、タイマーを置かない。

use std::time::Duration;

use semver::Version;

use crate::record::{History, Record};

/// 成功した確認から次の確認まで。
const CHECK_EVERY: u64 = 24 * 60 * 60;
/// 失敗の後の待ちは、ここから倍にしていく。
const FIRST_RETRY: u64 = 15 * 60;
const LONGEST_RETRY: u64 = 24 * 60 * 60;
/// 最後の入力からこれだけ経つまでは、打っている途中とみなす。
const TYPING: Duration = Duration::from_secs(60);
/// 操作が無いまま、これだけ経ったら空いているとみなす。
const IDLE: Duration = Duration::from_secs(10 * 60);
/// 従量制や電池のために見送ったとき、見直すまで。
const LOOK_AGAIN: u64 = 60 * 60;

/// なぜ呼んだか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// 起動、タイマー、状態の変化。
    Automatic,
    /// アプリを終了する。
    Quitting,
    /// 本人が「確認する」を押した。取り終えた更新があっても、入れない。
    CheckRequested,
    /// 本人が「更新する」（再起動して入れる）を押した。
    InstallRequested,
}

/// 手元の配布物の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Package {
    None,
    /// 新しい版があるが、まだ取っていない。ダウンロードに失敗したら `None` に戻す
    /// （配布元が差し替えたり取り下げたりしていても、次の確認で追い付くように）。
    Offered,
    /// 取り終えた。`announced` は、再起動して入れることを本人に伝えたか。
    Ready {
        version: Version,
        announced: bool,
    },
}

/// 今の様子。OS が教えない項目は `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conditions {
    /// 最後の入力からの時間。
    pub since_input: Option<Duration>,
    /// アプリの窓が出ている。
    pub window_visible: bool,
    pub syncing: bool,
    pub writing: bool,
    /// 承認を待っているか、承認した操作を実行している。
    pub approval: bool,
    pub metered: Option<bool>,
    pub on_battery: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Nothing,
    Check,
    Download,
    /// 次の終了か、空いたときに入れると伝える。伝えたら `announced` にする。
    Announce,
    Install,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub action: Action,
    /// 次に呼ぶ時刻（UNIX 秒）。時刻で変わることが無ければ `None`。
    pub wake_at: Option<u64>,
}

impl Plan {
    const IDLE: Self = Self {
        action: Action::Nothing,
        wake_at: None,
    };

    fn now(action: Action) -> Self {
        Self {
            action,
            wake_at: None,
        }
    }

    fn at(time: u64) -> Self {
        Self {
            action: Action::Nothing,
            wake_at: Some(time),
        }
    }
}

/// 失敗が `failures` 回続いた後の待ち。
fn retry_after(failures: u32) -> u64 {
    let doublings = failures.saturating_sub(1).min(16);
    (FIRST_RETRY << doublings).min(LONGEST_RETRY)
}

/// `limit` までの残りの秒。端数は切り上げる（切り捨てると、起きる時刻が「今」になって回り続ける）。
fn seconds_left(limit: Duration, passed: Duration) -> u64 {
    let left = limit.saturating_sub(passed);
    left.as_secs() + u64::from(left.subsec_nanos() > 0)
}

/// `from` から `wait` 経った時刻。時計が戻っていて `from` が先の時刻なら、待たない。
fn due(from: u64, wait: u64, now: u64) -> u64 {
    if from > now {
        now
    } else {
        from.saturating_add(wait)
    }
}

/// 次の確認かダウンロードをしてよくなる時刻。
fn network_due(history: &History, package: &Package, now: u64) -> u64 {
    if let Some(failed) = history.last_failure.filter(|_| history.failures > 0) {
        return due(failed, retry_after(history.failures), now);
    }
    if *package == Package::Offered {
        return now;
    }
    history
        .last_success
        .map_or(now, |success| due(success, CHECK_EVERY, now))
}

/// `enabled` は、組織と本人の設定が更新を許すか（[`UpdatePermit::new`](crate::UpdatePermit::new) が通るか）。
pub fn plan(
    enabled: bool,
    trigger: Trigger,
    record: &Record,
    package: &Package,
    now_conditions: &Conditions,
    now: u64,
) -> Plan {
    let c = now_conditions;
    if !enabled {
        return Plan::IDLE;
    }
    let busy = c.syncing || c.writing || c.approval;
    let typing = c.since_input.is_some_and(|since| since < TYPING);
    let network = match package {
        Package::Offered => Action::Download,
        _ => Action::Check,
    };

    // 本人が押したときは、従量制、電池、待ち時間を気にしない。
    if trigger == Trigger::CheckRequested {
        return Plan::now(Action::Check);
    }
    if trigger == Trigger::InstallRequested {
        return match package {
            Package::Ready { .. } if busy => Plan::IDLE,
            Package::Ready { .. } => Plan::now(Action::Install),
            _ => Plan::now(network),
        };
    }
    // 同期、書込み、承認の間は何もしない。終わったら呼び直される。
    if busy {
        return Plan::IDLE;
    }

    // 入れ替え。ここで入れないときは、下の定期の確認へ進み、起きる時刻の早い方を残す。
    let mut install_at = None;
    if let Package::Ready { version, announced } = package {
        let retry_at = record
            .attempt
            .as_ref()
            .filter(|attempt| attempt.version == *version && attempt.failures > 0)
            .map(|attempt| due(attempt.at, retry_after(attempt.failures), now));
        if let Some(at) = retry_at.filter(|&at| at > now) {
            install_at = Some(at);
        } else if !*announced {
            // 黙って入れない。打っている途中には知らせも出さない。
            if trigger != Trigger::Quitting {
                if !typing {
                    return Plan::now(Action::Announce);
                }
                install_at = c.since_input.map(|since| now + seconds_left(TYPING, since));
            }
        } else if c.on_battery == Some(true) {
            install_at = Some(now + LOOK_AGAIN);
        } else if trigger == Trigger::Quitting {
            return Plan::now(Action::Install);
        } else if !c.window_visible {
            // 窓が出ている間は入れない（再起動で、打ちかけの内容が消えないように）。
            match c.since_input {
                Some(since) if since >= IDLE => return Plan::now(Action::Install),
                Some(since) => install_at = Some(now + seconds_left(IDLE, since)),
                None => {}
            }
        }
    }
    if trigger == Trigger::Quitting {
        return Plan::IDLE;
    }

    let due_at = network_due(&record.checks, package, now);
    let network_plan = if due_at > now {
        Plan::at(due_at)
    } else if c.metered == Some(true) || c.on_battery == Some(true) {
        Plan::at(now + LOOK_AGAIN)
    } else if typing {
        Plan::at(now + c.since_input.map_or(0, |since| seconds_left(TYPING, since)))
    } else {
        Plan::now(network)
    };
    match (network_plan.action, install_at) {
        (Action::Nothing, Some(at)) => Plan::at(network_plan.wake_at.map_or(at, |w| w.min(at))),
        _ => network_plan,
    }
}

#[cfg(test)]
mod tests;
