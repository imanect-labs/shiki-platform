//! 承認の前の検査（[`Tool::prepare`]）の順序の単体テスト。
//!
//! 検査に落ちた回は承認を求めないこと、承認した中身と実行する中身が同じであること、
//! 承認を飛ばすモードでも検査は飛ばさないことを確かめる。

use std::sync::Mutex;

use crate::approval::{ApprovalDecision, ApprovalPolicy};
use crate::tool::{Prepared, ToolError};

use super::*;

/// `text` が 3 文字以内なら通し、確定した入力に差し替えるツール。
#[derive(Default)]
struct CheckedTool {
    executed: Mutex<Vec<serde_json::Value>>,
}

#[async_trait::async_trait]
impl Tool for CheckedTool {
    fn name(&self) -> &str {
        "checked"
    }
    fn description(&self) -> &str {
        "checked"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object" })
    }
    fn requires_confirmation(&self) -> bool {
        true
    }
    async fn prepare(
        &self,
        _ctx: &AuthContext,
        input: &serde_json::Value,
        _trace_id: Option<&str>,
    ) -> Result<Prepared, ToolError> {
        let text = input["text"]
            .as_str()
            .ok_or_else(|| ToolError::Invalid("text がありません".into()))?;
        if text.chars().count() > 3 {
            return Ok(Prepared::Refused(Box::new(ToolOutcome::error(
                "長すぎます",
            ))));
        }
        Ok(Prepared::Ready(
            serde_json::json!({ "text": text, "rows": 7 }),
        ))
    }
    async fn call(
        &self,
        _ctx: &AuthContext,
        input: serde_json::Value,
        _trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        self.executed.lock().unwrap().push(input);
        Ok(ToolOutcome::ok("作りました"))
    }
}

#[derive(Default)]
struct Sink(Vec<AgentEvent>);

#[async_trait::async_trait]
impl EventSink for Sink {
    async fn emit(&mut self, event: AgentEvent) -> Result<(), AgentError> {
        self.0.push(event);
        Ok(())
    }
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// 決まった答えを返し、聞かれた中身を覚える承認者。
struct Asked {
    decision: ApprovalDecision,
    inputs: Mutex<Vec<serde_json::Value>>,
}

#[async_trait::async_trait]
impl Approver for Asked {
    async fn decide(&self, _id: &str, _name: &str, input: &serde_json::Value) -> ApprovalDecision {
        self.inputs.lock().unwrap().push(input.clone());
        self.decision
    }
}

struct Ran {
    observation: String,
    is_error: bool,
    executed: Vec<serde_json::Value>,
    asked: Vec<serde_json::Value>,
    requested: Vec<serde_json::Value>,
}

async fn run(input: serde_json::Value, decision: ApprovalDecision, policy: ApprovalPolicy) -> Ran {
    let tool = Arc::new(CheckedTool::default());
    let dynamic: Arc<dyn Tool> = tool.clone();
    let map: HashMap<&str, &Arc<dyn Tool>> = HashMap::from([("checked", &dynamic)]);
    let mut opts = AgentOptions::chat(8);
    opts.approval = policy;
    let approver = Asked {
        decision,
        inputs: Mutex::default(),
    };
    let ctx = super::tests::ctx();
    let phase = ToolPhase {
        tool_map: &map,
        tool_search: None,
        ctx: &ctx,
        trace_id: None,
        opts: &opts,
        approver: Some(&approver),
        recall: Default::default(),
    };
    let mut sink = Sink::default();
    let outcome = run_tool_calls(
        &phase,
        vec![PendingCall {
            id: "1".into(),
            name: "checked".into(),
            input,
        }],
        &mut Plan::default(),
        &mut CitationLedger::default(),
        &mut crate::help_cite::HelpCitationLedger::default(),
        &mut sink,
        &mut LoopDetector::default(),
    )
    .await
    .unwrap();
    let ToolPhaseOutcome::Executed { blocks, .. } = outcome else {
        panic!("取り消されていない")
    };
    let Block::ToolResult {
        content, is_error, ..
    } = &blocks[0]
    else {
        panic!("ツールの結果が返る")
    };
    let executed = tool.executed.lock().unwrap().clone();
    let asked = approver.inputs.lock().unwrap().clone();
    Ran {
        observation: content.clone(),
        is_error: *is_error,
        executed,
        asked,
        requested: sink
            .0
            .into_iter()
            .filter_map(|e| match e {
                AgentEvent::ApprovalRequested { input, .. } => Some(input),
                _ => None,
            })
            .collect(),
    }
}

/// 検査に落ちた回は、承認の画面も実行も無く、理由だけがモデルへ返る。
#[tokio::test]
async fn refused_call_never_asks_for_approval() {
    for policy in [ApprovalPolicy::deny_all(), ApprovalPolicy::allow_all()] {
        let ran = run(
            serde_json::json!({ "text": "長すぎる文" }),
            ApprovalDecision::Approved,
            policy,
        )
        .await;
        assert!(ran.is_error);
        assert_eq!(ran.observation, "長すぎます");
        assert!(ran.requested.is_empty() && ran.asked.is_empty() && ran.executed.is_empty());
    }
}

/// 検査そのものの失敗（入力の形の誤りなど）も、承認を求めずに観測へ戻す。
#[tokio::test]
async fn prepare_error_becomes_an_observation() {
    let ran = run(
        serde_json::json!({}),
        ApprovalDecision::Approved,
        ApprovalPolicy::deny_all(),
    )
    .await;
    assert!(ran.is_error);
    assert!(ran.observation.contains("text がありません"));
    assert!(ran.requested.is_empty() && ran.executed.is_empty());
}

/// 画面に出した中身・承認者が見た中身・実行した中身が、どれも確定した入力になる。
#[tokio::test]
async fn approved_content_is_what_runs() {
    let ran = run(
        serde_json::json!({ "text": "短い" }),
        ApprovalDecision::Approved,
        ApprovalPolicy::deny_all(),
    )
    .await;
    let confirmed = vec![serde_json::json!({ "text": "短い", "rows": 7 })];
    assert!(!ran.is_error);
    assert_eq!(ran.requested, confirmed);
    assert_eq!(ran.asked, confirmed);
    assert_eq!(ran.executed, confirmed);
}

/// 断ったら実行しない。
#[tokio::test]
async fn rejected_call_does_not_run() {
    let ran = run(
        serde_json::json!({ "text": "短い" }),
        ApprovalDecision::Rejected,
        ApprovalPolicy::deny_all(),
    )
    .await;
    assert!(ran.is_error);
    assert_eq!(ran.asked.len(), 1);
    assert!(ran.executed.is_empty());
}

/// 前の道具を動かしている間に止められたら、同じステップの残りの道具は動かさない（承認も求めない）。
#[tokio::test]
async fn remaining_calls_do_not_run_after_a_stop() {
    /// 1 つ動いたら、止められたと答える。
    struct StopsAfterFirst(Arc<CheckedTool>);
    #[async_trait::async_trait]
    impl EventSink for StopsAfterFirst {
        async fn emit(&mut self, _: AgentEvent) -> Result<(), AgentError> {
            Ok(())
        }
        fn is_cancelled(&self) -> bool {
            !self.0.executed.lock().unwrap().is_empty()
        }
    }
    let tool = Arc::new(CheckedTool::default());
    let dynamic: Arc<dyn Tool> = tool.clone();
    let map: HashMap<&str, &Arc<dyn Tool>> = HashMap::from([("checked", &dynamic)]);
    let mut opts = AgentOptions::chat(8);
    opts.approval = ApprovalPolicy::allow_all();
    let ctx = super::tests::ctx();
    let phase = ToolPhase {
        tool_map: &map,
        tool_search: None,
        ctx: &ctx,
        trace_id: None,
        opts: &opts,
        approver: None,
        recall: Default::default(),
    };
    let call = |id: &str| PendingCall {
        id: id.into(),
        name: "checked".into(),
        input: serde_json::json!({ "text": id }),
    };
    let outcome = run_tool_calls(
        &phase,
        vec![call("1"), call("2")],
        &mut Plan::default(),
        &mut CitationLedger::default(),
        &mut crate::help_cite::HelpCitationLedger::default(),
        &mut StopsAfterFirst(tool.clone()),
        &mut LoopDetector::default(),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, ToolPhaseOutcome::Cancelled { .. }));
    assert_eq!(tool.executed.lock().unwrap().len(), 1);
}
