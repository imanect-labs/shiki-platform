//! 発行した承認要求（承認 1 回ぶんの固有の ID と、承認の対象）。
//!
//! 承認を求めるたびに [`IssuedApproval::issue`] で ID を発行し、承認待ちの記録・SSE・承認 API・決定の台帳・
//! 待機中のワーカーの照合をこの ID にそろえる。決定を使う前に、対象（ツール名・入力）も突き合わせる。

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// 発行した承認要求 1 件（`generation_run.pending_approval` に残す形）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedApproval {
    /// 承認要求ごとに固有の ID（サーバが発行する）。
    pub approval_id: Uuid,
    /// 承認の対象のツール呼び出し（画面の行との対応と監査に使う。照合の鍵にはしない）。
    pub tool_call_id: String,
    pub tool_name: String,
    /// 入力の SHA-256（16 進）。入力の本文は残さない。
    pub input_sha256: String,
    /// 承認を求めた時刻。
    pub requested_at: DateTime<Utc>,
    /// 決定の期限。発行したときに 1 度だけ決める（受付も待つ側もこの値で閉じる）。
    pub expires_at: DateTime<Utc>,
}

impl IssuedApproval {
    /// 承認要求を新しい ID で発行する。`max_wait` を過ぎたら決定を受け付けない。
    #[must_use]
    pub fn issue(
        tool_call_id: &str,
        tool_name: &str,
        input: &serde_json::Value,
        max_wait: Duration,
    ) -> Self {
        let now = Utc::now();
        IssuedApproval {
            approval_id: Uuid::new_v4(),
            tool_call_id: tool_call_id.to_string(),
            tool_name: tool_name.to_string(),
            input_sha256: input_sha256(input),
            requested_at: now,
            expires_at: now + max_wait,
        }
    }

    /// 決定の期限を過ぎたか。
    #[must_use]
    pub fn expired(&self) -> bool {
        Utc::now() >= self.expires_at
    }

    /// これから実行する操作が、この承認要求の対象と同じか。
    #[must_use]
    pub fn covers(&self, tool_call_id: &str, tool_name: &str, input: &serde_json::Value) -> bool {
        self.tool_call_id == tool_call_id
            && self.tool_name == tool_name
            && self.input_sha256 == input_sha256(input)
    }
}

fn input_sha256(input: &serde_json::Value) -> String {
    format!("{:x}", Sha256::digest(input.to_string()))
}

/// 台帳に記録された決定（承認したときのツール名・入力のハッシュつき）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedDecision {
    pub approved: bool,
    pub tool_name: String,
    pub input_sha256: String,
}

impl RecordedDecision {
    /// 承認として使ってよいか（承認の決定で、対象が承認要求と同じ）。
    #[must_use]
    pub fn approves(&self, request: &IssuedApproval) -> bool {
        self.approved
            && self.tool_name == request.tool_name
            && self.input_sha256 == request.input_sha256
    }
}

/// いま承認を求めている要求。発行する側（`WorkerSink`）と決定を待つ側（[`crate::DbApprover`]）が
/// 同じ試行の中で共有する。DB からは復元しない（試行ごとに空から始まる）。
#[derive(Debug, Clone, Default)]
pub struct CurrentApproval(Arc<Mutex<Option<IssuedApproval>>>);

impl CurrentApproval {
    pub fn set(&self, request: IssuedApproval) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(request);
    }

    #[must_use]
    pub fn get(&self) -> Option<IssuedApproval> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// 決着した要求を取り出して空にする。
    pub fn take(&self) -> Option<IssuedApproval> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const WAIT: Duration = Duration::from_mins(5);

    #[test]
    fn each_request_gets_its_own_id_and_covers_only_its_target() {
        let input = json!({ "cmd": "ls" });
        let a = IssuedApproval::issue("tc", "shell", &input, WAIT);
        let b = IssuedApproval::issue("tc", "shell", &input, WAIT);
        assert_ne!(a.approval_id, b.approval_id);
        assert!(a.covers("tc", "shell", &input));
        assert!(!a.covers("tc", "shell", &json!({ "cmd": "pwd" })));
        assert!(!a.covers("tc", "fs_write", &input));
        assert!(!a.covers("other", "shell", &input));
    }

    #[test]
    fn a_decision_approves_only_the_recorded_target() {
        let req = IssuedApproval::issue("tc", "shell", &json!({ "cmd": "ls" }), WAIT);
        let ok = RecordedDecision {
            approved: true,
            tool_name: "shell".into(),
            input_sha256: req.input_sha256.clone(),
        };
        assert!(ok.approves(&req));
        for bad in [
            RecordedDecision {
                approved: false,
                ..ok.clone()
            },
            RecordedDecision {
                tool_name: "fs_write".into(),
                ..ok.clone()
            },
            RecordedDecision {
                input_sha256: "0".repeat(64),
                ..ok.clone()
            },
        ] {
            assert!(!bad.approves(&req), "{bad:?}");
        }
    }

    #[test]
    fn current_approval_is_shared_and_taken_once() {
        let current = CurrentApproval::default();
        let req = IssuedApproval::issue("tc", "shell", &json!({}), WAIT);
        current.clone().set(req.clone());
        assert_eq!(current.get(), Some(req.clone()));
        assert_eq!(current.take(), Some(req));
        assert_eq!(current.get(), None);
    }
}
