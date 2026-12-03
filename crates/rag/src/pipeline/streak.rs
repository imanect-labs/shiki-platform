//! パイプラインの常駐ループの失敗を、一時的な失敗と続く障害に分けてログに出す。
//!
//! relay・consumer・まとめての取り込みのループは、失敗しても次の周期でやり直す（Tx はロールバックされ、
//! outbox・ジョブは未処理のまま残る）。DB 接続の一瞬の途切れのような一時的な失敗が 1 回起きただけで
//! ERROR を出すと、運用の障害通知に載ってしまう。そこで一時的な失敗は連続回数を数え、
//! [`ESCALATE_AFTER`] 回続いたときだけ ERROR にする。再試行しても直らない恒久エラーは 1 回目から ERROR。

use crate::error::RagError;

/// 一時的な失敗がこの回数続いたら ERROR にする。
pub(super) const ESCALATE_AFTER: u32 = 5;

/// ログの水準。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Severity {
    /// 一時的な失敗（次の周期で回復しうる）。
    Warn,
    /// 続いている、または恒久的な失敗（調べるべき障害）。
    Error,
}

/// 1 つのループの連続失敗の回数。成功で 0 に戻る。
#[derive(Debug, Default)]
pub(super) struct FailureStreak {
    count: u32,
}

impl FailureStreak {
    /// 成功した（連続回数を 0 に戻す）。
    pub(super) fn succeeded(&mut self) {
        self.count = 0;
    }

    /// 失敗した。連続回数を進め、出すべき水準を返す。
    pub(super) fn failed(&mut self, error: &RagError) -> Severity {
        self.count = self.count.saturating_add(1);
        if !error.is_transient() || self.count >= ESCALATE_AFTER {
            Severity::Error
        } else {
            Severity::Warn
        }
    }

    /// いまの連続失敗の回数。
    #[cfg(test)]
    fn count(&self) -> u32 {
        self.count
    }

    /// 失敗を数えて、水準に応じたログを出す（`what` はループの名前・固定文字列）。
    pub(super) fn log_failure(&mut self, what: &'static str, error: &RagError) {
        let severity = self.failed(error);
        let streak = self.count;
        let kind = error.kind();
        match severity {
            Severity::Warn => tracing::warn!(
                error = %error,
                kind,
                streak,
                "{what}に失敗（一時的な失敗とみて次周期で再試行）"
            ),
            Severity::Error => tracing::error!(
                error = %error,
                kind,
                streak,
                "{what}に失敗（次周期で再試行）"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::fmt::MakeWriter;

    use super::*;

    fn transient() -> RagError {
        RagError::Db(sqlx::Error::PoolTimedOut)
    }

    fn permanent() -> RagError {
        RagError::Config("壊れた設定".into())
    }

    #[test]
    fn 一時的な失敗は続くまで_warn_で_続いたら_error() {
        let mut s = FailureStreak::default();
        for i in 1..ESCALATE_AFTER {
            assert_eq!(s.failed(&transient()), Severity::Warn, "{i} 回目");
        }
        assert_eq!(s.failed(&transient()), Severity::Error);
        assert_eq!(s.failed(&transient()), Severity::Error);
        assert_eq!(s.count(), ESCALATE_AFTER + 1);
    }

    #[test]
    fn 成功を挟むと連続回数が戻る() {
        let mut s = FailureStreak::default();
        for _ in 1..ESCALATE_AFTER {
            s.failed(&transient());
        }
        s.succeeded();
        assert_eq!(s.count(), 0);
        assert_eq!(s.failed(&transient()), Severity::Warn);
    }

    #[test]
    fn 恒久エラーは1回目から_error() {
        let mut s = FailureStreak::default();
        assert_eq!(s.failed(&permanent()), Severity::Error);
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
        let log = captured(|| {
            FailureStreak::default().log_failure("outbox relay の処理", &transient());
        });
        assert!(log.contains(" WARN "), "{log}");
        assert!(!log.contains("ERROR"), "{log}");
        assert!(log.contains("outbox relay の処理に失敗"), "{log}");
        assert!(log.contains("kind=\"db\""), "{log}");
    }

    #[test]
    fn relay_の失敗が続くと_error_で出す() {
        let log = captured(|| {
            let mut s = FailureStreak::default();
            for _ in 0..ESCALATE_AFTER {
                s.log_failure("outbox relay の処理", &transient());
            }
        });
        let errors: Vec<&str> = log.lines().filter(|l| l.contains("ERROR")).collect();
        assert_eq!(errors.len(), 1, "{log}");
        assert!(
            errors[0].contains(&format!("streak={ESCALATE_AFTER}")),
            "{log}"
        );
        assert!(
            errors[0].contains("outbox relay の処理に失敗（次周期で再試行）"),
            "{log}"
        );
    }
}
