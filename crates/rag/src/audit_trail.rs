//! 検索・本文の読み出しの監査に残す「どの要求の・どの回答のためか」（#829）。
//!
//! trace_id は要求ごとの相関 ID。チャットからの検索では、それに加えて会話（thread）と、
//! いま生成している回答（assistant のメッセージ）を残し、1 回答に紐づく権限判定と引用を
//! 監査ログから一覧できるようにする（Task 8.1/8.2）。

use uuid::Uuid;

/// 監査に添える文脈。`Option<&str>`（trace_id だけ）からも作れる。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuditTrail<'a> {
    pub trace_id: Option<&'a str>,
    /// 会話のスレッド。
    pub thread_id: Option<Uuid>,
    /// 生成中の回答（assistant のメッセージ）。
    pub message_id: Option<Uuid>,
    /// 検索の呼び出し元（検索の記録 `rag_search_log` に残す）。監査の metadata には載せない。
    pub caller: crate::search_log::SearchCaller,
    /// 検索を始めた時刻（検索の記録の `started_at`・同じ回答の検索の回を開始順で数える）。
    /// 監査の metadata には載せない。
    pub started: Option<std::time::SystemTime>,
}

impl<'a> AuditTrail<'a> {
    /// 会話の回答のための検索・読み出し。
    #[must_use]
    pub fn for_answer(trace_id: Option<&'a str>, thread_id: Uuid, message_id: Uuid) -> Self {
        AuditTrail {
            trace_id,
            thread_id: Some(thread_id),
            message_id: Some(message_id),
            ..AuditTrail::default()
        }
    }

    /// 検索の呼び出し元を付ける。
    #[must_use]
    pub fn with_caller(mut self, caller: crate::search_log::SearchCaller) -> Self {
        self.caller = caller;
        self
    }

    /// 検索の開始時刻を付ける（既に付いていれば変えない）。
    #[must_use]
    pub fn started_now(mut self) -> Self {
        self.started.get_or_insert_with(std::time::SystemTime::now);
        self
    }

    /// 監査の metadata に会話と回答を書き足す（無ければ何もしない）。
    pub fn annotate(&self, metadata: &mut serde_json::Value) {
        if let Some(obj) = metadata.as_object_mut() {
            if let Some(t) = self.thread_id {
                obj.insert("thread_id".into(), serde_json::json!(t));
            }
            if let Some(m) = self.message_id {
                obj.insert("message_id".into(), serde_json::json!(m));
            }
        }
    }
}

impl<'a> From<Option<&'a str>> for AuditTrail<'a> {
    fn from(trace_id: Option<&'a str>) -> Self {
        AuditTrail {
            trace_id,
            ..AuditTrail::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotate_adds_only_known_ids() {
        let mut m = serde_json::json!({"k": 1});
        AuditTrail::from(Some("t")).annotate(&mut m);
        assert_eq!(m, serde_json::json!({"k": 1}));
        let (th, msg) = (Uuid::nil(), Uuid::max());
        let trail = AuditTrail::for_answer(Some("t"), th, msg);
        trail.annotate(&mut m);
        assert_eq!(m["thread_id"], serde_json::json!(th));
        assert_eq!(m["message_id"], serde_json::json!(msg));
        assert_eq!(trail.trace_id, Some("t"));
        let trail = trail.with_caller(crate::search_log::SearchCaller::Api);
        assert_eq!(trail.caller, crate::search_log::SearchCaller::Api);
    }
}
