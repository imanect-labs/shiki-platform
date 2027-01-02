//! パイプラインの常駐ループの失敗を、一時的な失敗と続く障害に分けてログに出す。
//!
//! relay・consumer・まとめての取り込み・索引の作り直しのループは、失敗しても次の周期でやり直す（Tx はロールバックされ、
//! outbox・ジョブは未処理のまま残る）。DB 接続の一瞬の途切れのような一時的な失敗が 1 回起きただけで
//! ERROR を出すと、運用の障害通知に載ってしまう。そこで一時的な失敗は WARN に留め、次のどちらかで ERROR にする。
//!
//! - [`ESCALATE_AFTER`] 回続けて失敗した（成功を挟まない障害）。
//! - 成功を挟んでいても、直近 [`WINDOW`] の間に [`WINDOW_LIMIT`] 回失敗した（断続的に続く障害）。
//!
//! 再試行しても直らない恒久エラーは 1 回目から ERROR。
//!
//! ログの target はループを置いた `pipeline` のモジュール（[`super::LOG_TARGET`]）にそろえる。
//! この部品のモジュール名（`…::streak`）で出すと、target で絞る障害通知や名寄せから外れる。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::error::RagError;

/// 一時的な失敗がこの回数続いたら ERROR にする。
pub(super) const ESCALATE_AFTER: u32 = 5;
/// 断続的な失敗を数える期間。
pub(super) const WINDOW: Duration = Duration::from_mins(10);
/// [`WINDOW`] の間の失敗がこの回数に達したら、成功を挟んでいても ERROR にする。
pub(super) const WINDOW_LIMIT: usize = 10;

/// ログの水準。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Severity {
    /// 一時的な失敗（次の周期で回復しうる）。
    Warn,
    /// 続いている、または恒久的な失敗（調べるべき障害）。
    Error,
}

/// パイプラインの 4 つのループの失敗の数え方。
///
/// プロセスに 1 つ持ち、リーダーの交代（[`super::run_as_leader`] のやり直し）をまたいで使う。
/// ループごとに数えるのは、ERROR の文言（障害通知の名寄せ）をループごとに分けるため。
#[derive(Debug)]
pub(super) struct LoopStreaks {
    pub(super) relay: FailureStreak,
    pub(super) consume: FailureStreak,
    pub(super) backfill: FailureStreak,
    pub(super) index_run: FailureStreak,
}

impl LoopStreaks {
    pub(super) fn new() -> Self {
        Self {
            relay: FailureStreak::new(
                "outbox relay に失敗（次周期で再試行）",
                "outbox relay に失敗（一時的な失敗とみて次周期で再試行）",
            ),
            consume: FailureStreak::new(
                "consumer ループに失敗（次周期で再試行）",
                "consumer ループに失敗（一時的な失敗とみて次周期で再試行）",
            ),
            backfill: FailureStreak::new(
                "取り込みのまとめての取り込みに失敗（次周期で再試行）",
                "取り込みのまとめての取り込みに失敗（一時的な失敗とみて次周期で再試行）",
            ),
            index_run: FailureStreak::new(
                "索引の作り直しに失敗（次周期で再試行）",
                "索引の作り直しに失敗（一時的な失敗とみて次周期で再試行）",
            ),
        }
    }
}

/// 1 つのループの失敗の数え方とログの文言。
#[derive(Debug)]
pub(super) struct FailureStreak {
    /// ERROR のときの文言（障害通知の名寄せに使われるので、変えない）。
    error_message: &'static str,
    /// WARN のときの文言。
    warn_message: &'static str,
    /// 連続失敗の回数（成功で 0 に戻る）。
    consecutive: u32,
    /// 直近の失敗の時刻（[`WINDOW`] より古いものは捨てる・最大 [`WINDOW_LIMIT`] 件）。
    recent: VecDeque<Instant>,
}

impl FailureStreak {
    pub(super) fn new(error_message: &'static str, warn_message: &'static str) -> Self {
        Self {
            error_message,
            warn_message,
            consecutive: 0,
            recent: VecDeque::with_capacity(WINDOW_LIMIT),
        }
    }

    /// ループの 1 周の結果を受け取り、失敗ならログを 1 行出す。各ループは 1 周に 1 回だけこれを呼ぶ。
    pub(super) fn observe<T>(&mut self, result: &Result<T, RagError>) {
        self.observe_at(result, Instant::now());
    }

    fn observe_at<T>(&mut self, result: &Result<T, RagError>, now: Instant) {
        let Err(error) = result else {
            self.consecutive = 0;
            return;
        };
        let severity = self.failed_at(error, now);
        let streak = self.consecutive;
        let recent = self.recent.len();
        let kind = error.kind();
        match severity {
            Severity::Warn => tracing::warn!(
                target: super::LOG_TARGET,
                error = %error,
                kind,
                streak,
                recent,
                "{}",
                self.warn_message
            ),
            Severity::Error => tracing::error!(
                target: super::LOG_TARGET,
                error = %error,
                kind,
                streak,
                recent,
                "{}",
                self.error_message
            ),
        }
    }

    /// 失敗を数え、出すべき水準を返す。
    fn failed_at(&mut self, error: &RagError, now: Instant) -> Severity {
        self.consecutive = self.consecutive.saturating_add(1);
        while self
            .recent
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= WINDOW)
        {
            self.recent.pop_front();
        }
        if self.recent.len() >= WINDOW_LIMIT {
            self.recent.pop_front();
        }
        self.recent.push_back(now);
        if !error.is_transient()
            || self.consecutive >= ESCALATE_AFTER
            || self.recent.len() >= WINDOW_LIMIT
        {
            Severity::Error
        } else {
            Severity::Warn
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::fmt::MakeWriter;

    use super::*;

    const RELAY_ERROR: &str = "outbox relay に失敗（次周期で再試行）";
    const RELAY_WARN: &str = "outbox relay に失敗（一時的な失敗とみて次周期で再試行）";

    fn relay() -> FailureStreak {
        LoopStreaks::new().relay
    }

    fn transient() -> Result<(), RagError> {
        Err(RagError::Db(sqlx::Error::PoolTimedOut))
    }

    fn permanent() -> Result<(), RagError> {
        Err(RagError::Config("壊れた設定".into()))
    }

    fn severity(s: &mut FailureStreak, r: &Result<(), RagError>, now: Instant) -> Severity {
        s.failed_at(r.as_ref().unwrap_err(), now)
    }

    #[test]
    fn 一時的な失敗は続くまで_warn_で_続いたら_error() {
        let mut s = relay();
        let t = Instant::now();
        for i in 1..ESCALATE_AFTER {
            assert_eq!(
                severity(&mut s, &transient(), t),
                Severity::Warn,
                "{i} 回目"
            );
        }
        assert_eq!(severity(&mut s, &transient(), t), Severity::Error);
        assert_eq!(severity(&mut s, &transient(), t), Severity::Error);
    }

    #[test]
    fn 成功を挟むと連続回数は戻る() {
        let mut s = relay();
        let t = Instant::now();
        for _ in 1..ESCALATE_AFTER {
            s.observe_at(&transient(), t);
        }
        s.observe_at(&Ok(()), t);
        assert_eq!(s.consecutive, 0);
        assert_eq!(severity(&mut s, &transient(), t), Severity::Warn);
    }

    #[test]
    fn 成功を挟む断続的な失敗も_期間内に重なれば_error() {
        let mut s = relay();
        let t = Instant::now();
        let step = WINDOW / (WINDOW_LIMIT as u32 * 2);
        for i in 0..WINDOW_LIMIT - 1 {
            let now = t + step * i as u32;
            assert_eq!(severity(&mut s, &transient(), now), Severity::Warn, "{i}");
            s.observe_at(&Ok(()), now);
        }
        let now = t + step * (WINDOW_LIMIT as u32 - 1);
        assert_eq!(severity(&mut s, &transient(), now), Severity::Error);
    }

    #[test]
    fn 期間より古い失敗は数えない() {
        let mut s = relay();
        let t = Instant::now();
        for _ in 0..WINDOW_LIMIT - 1 {
            s.observe_at(&transient(), t);
            s.observe_at(&Ok(()), t);
        }
        let later = t + WINDOW;
        assert_eq!(severity(&mut s, &transient(), later), Severity::Warn);
        assert_eq!(s.recent.len(), 1);
    }

    #[test]
    fn 同じ数え方を使い続ければ_やり直しをまたいでも続く障害は_error() {
        // リーダーの交代では LoopStreaks を作り直さず、同じものを次の run_as_leader に渡す。
        let mut streaks = LoopStreaks::new();
        let t = Instant::now();
        for _ in 0..ESCALATE_AFTER - 1 {
            assert_eq!(
                severity(&mut streaks.relay, &transient(), t),
                Severity::Warn
            );
        }
        // ここでリーダーが交代したとする（同じ streaks を使い続ける）。
        let streaks = &mut streaks;
        assert_eq!(
            severity(&mut streaks.relay, &transient(), t),
            Severity::Error
        );
        // ほかのループの数え方には影響しない。
        assert_eq!(
            severity(&mut streaks.consume, &transient(), t),
            Severity::Warn
        );
    }

    #[test]
    fn 恒久エラーは1回目から_error() {
        let mut s = relay();
        assert_eq!(
            severity(&mut s, &permanent(), Instant::now()),
            Severity::Error
        );
    }

    /// 出力されたログ行を溜める書き込み先。
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn captured(f: impl FnOnce()) -> String {
        let out = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(out.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = out.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn relay_の1回きりの_db_の失敗は_error_で出さない() {
        let log = captured(|| relay().observe(&transient()));
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains(" WARN "), "{log}");
        assert!(!log.contains("ERROR"), "{log}");
        assert!(log.contains(RELAY_WARN), "{log}");
        assert!(log.contains("kind=\"db\""), "{log}");
    }

    #[test]
    fn relay_の失敗が続くと_error_を1周に1行だけ出す() {
        let log = captured(|| {
            let mut s = relay();
            for _ in 0..ESCALATE_AFTER {
                s.observe(&transient());
            }
        });
        // 1 周に 1 行（ERROR と WARN の二重出力をしない）。
        assert_eq!(log.lines().count(), ESCALATE_AFTER as usize, "{log}");
        let errors: Vec<&str> = log.lines().filter(|l| l.contains("ERROR")).collect();
        assert_eq!(errors.len(), 1, "{log}");
        assert!(
            errors[0].contains(&format!("streak={ESCALATE_AFTER}")),
            "{log}"
        );
        assert!(errors[0].contains(RELAY_ERROR), "{log}");
    }

    #[test]
    fn 成功はログを出さない() {
        let log = captured(|| relay().observe(&Ok::<usize, RagError>(3)));
        assert!(log.is_empty(), "{log}");
    }

    #[test]
    fn ログの_target_はループのモジュールにそろえる() {
        assert_eq!(super::super::LOG_TARGET, "rag::pipeline");
        let log = captured(|| relay().observe(&permanent()));
        assert!(log.contains(" rag::pipeline: "), "{log}");
        assert!(!log.contains("pipeline::streak"), "{log}");
    }
}
