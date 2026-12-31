//! `run_agent` ループのエンドツーエンド結合テスト（Task 3.3 / 3.9）。
//!
//! `STORAGE_TEST_DATABASE_URL` が設定されている時のみ実行。実 LLM の代わりに決定的 stub
//! プロバイダを使い、**run_agent → llm-gateway(stub) → EventSink** の実コード経路を走らせて、
//! 通常応答・ツール呼出ループ・キャンセル・最大ステップ停止を検証する。
//!
//! stub は「ツールあり＋1 ターン目＋本文が `search:` 始まり」のときだけ最初のツールを 1 回呼ぶ
//! （crates/llm-gateway/src/providers/stub.rs）。この決定的挙動を土台にループの分岐を網羅する。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::similar_names
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agent_core::{
    approval::{ApprovalDecision, ApprovalPolicy, Approver},
    budget::BudgetKind,
    run_agent, AgentError, AgentEvent, AgentOptions, AgentStop, Citation, EventSink, RunContext,
    Tool, ToolError, ToolOutcome,
};
use async_trait::async_trait;
use authz::{AuthContext, Principal};
use llm_gateway::{
    GatewayConfig, LlmGateway, Message as LlmMessage, ModelCatalog, ModelEntry, ProviderConfig,
    ProviderKind, Role as LlmRole,
};
use sqlx::{postgres::PgPoolOptions, PgPool};

/// イベントを Vec に貯めるだけのインメモリ sink。`cancel` フラグで協調キャンセルを模す。
struct TestSink {
    events: Vec<AgentEvent>,
    cancel: bool,
}

impl TestSink {
    fn new() -> Self {
        TestSink {
            events: Vec::new(),
            cancel: false,
        }
    }

    /// キャンセル要求済みの sink。
    fn cancelled() -> Self {
        TestSink {
            events: Vec::new(),
            cancel: true,
        }
    }

    /// 指定 variant のイベント数（判別子一致で数える）。
    fn count<F: Fn(&AgentEvent) -> bool>(&self, pred: F) -> usize {
        self.events.iter().filter(|e| pred(e)).count()
    }
}

#[async_trait]
impl EventSink for TestSink {
    async fn emit(&mut self, event: AgentEvent) -> Result<(), AgentError> {
        self.events.push(event);
        Ok(())
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
    }
}

/// 決定的なモックツール。stub が呼ぶ最初のツールとして提示し、引用付き結果を返す。
struct MockSearchTool;

#[async_trait]
impl Tool for MockSearchTool {
    // literal 返しでも &'static 化できない（本番 DocSearchTool と同じ allow）。
    #[allow(clippy::unnecessary_literal_bound)]
    fn name(&self) -> &str {
        "doc_search"
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn description(&self) -> &str {
        "テスト用の決定的検索ツール。"
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": { "query": { "type": "string" } },
            "required": ["query"]
        })
    }

    async fn call(
        &self,
        _ctx: &AuthContext,
        input: serde_json::Value,
        _trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let query = input
            .get("query")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(ToolOutcome {
            help_search_receipt: None,
            bug_report_draft: None,
            feature_request_draft: None,
            content: format!("検索結果: {query}"),
            help_citations: vec![],
            citations: vec![Citation {
                cite_id: 0,
                version: None,
                anchor: None,
                quote: None,
                boxes: Vec::new(),
                node_id: "n1".into(),
                chunk_id: "c1".into(),
                snippet: "根拠スニペット".into(),
                page: Some(1),
                heading_path: vec!["第1章".into()],
                score: 0.9,
                web: None,
            }],
            // 成果物 1 件（ループが Artifact イベントとして外部化することの検証用）。
            artifacts: vec![agent_core::ArtifactRef {
                node_id: "artifact-n1".into(),
                name: "result.csv".into(),
            }],
            workflow_refs: vec![],
            note_refs: vec![],
            note_drafts: vec![],
            slide_drafts: vec![],
            csv_drafts: vec![],
            skill_drafts: vec![],
            document_refs: vec![],
            // 参照カード 1 件（ループが BuilderRef イベントとして外部化することの検証用・D-204）。
            builder_refs: vec![serde_json::json!({
                "kind": "workflow", "id": "wf-1", "name": "経費", "version": 1
            })],
            skill_invocations: vec![],
            subagent_runs: vec![],
            translations: vec![],
            usage: None,
            is_error: false,
        })
    }
}

/// 常に成功する決定的ツール（`loop:` 駆動でループ検出を trip させずに予算だけ効かせる用）。
struct MockOkTool;

#[async_trait]
impl Tool for MockOkTool {
    #[allow(clippy::unnecessary_literal_bound)]
    fn name(&self) -> &str {
        "noop"
    }
    #[allow(clippy::unnecessary_literal_bound)]
    fn description(&self) -> &str {
        "常に成功するテストツール。"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {}, "additionalProperties": true })
    }
    async fn call(
        &self,
        _ctx: &AuthContext,
        _input: serde_json::Value,
        _trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::ok("ok"))
    }
}

/// 常に失敗する決定的ツール（`loop:` 駆動で同一失敗の反復＝ループ検出の検証用）。
struct MockFailTool;

#[async_trait]
impl Tool for MockFailTool {
    #[allow(clippy::unnecessary_literal_bound)]
    fn name(&self) -> &str {
        "boom"
    }
    #[allow(clippy::unnecessary_literal_bound)]
    fn description(&self) -> &str {
        "常に失敗するテストツール。"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {}, "additionalProperties": true })
    }
    async fn call(
        &self,
        _ctx: &AuthContext,
        _input: serde_json::Value,
        _trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::error("常に失敗"))
    }
}

/// テスト DB へ接続しマイグレーションを適用する（未設定ならスキップ）。
async fn setup() -> Option<PgPool> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    Some(pool)
}

fn ctx(tenant: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

fn stub_gateway(pool: PgPool) -> LlmGateway {
    stub_gateway_with_window(pool, None)
}

fn stub_gateway_with_window(pool: PgPool, context_window_tokens: Option<u32>) -> LlmGateway {
    let config = GatewayConfig {
        provider: ProviderConfig {
            kind: ProviderKind::Stub,
            base_url: None,
            api_key: None,
            user_agent: None,
            session_header: None,
            ..Default::default()
        },
        catalog: ModelCatalog {
            default_model: "m".into(),
            models: vec![ModelEntry {
                id: "m".into(),
                real_id: None,
                prompt_price_micros_per_mtok: 0,
                completion_price_micros_per_mtok: 0,
                context_window_tokens,
                ..Default::default()
            }],
        },
        langfuse: None,
        ..Default::default()
    };
    LlmGateway::build(pool, reqwest::Client::new(), config).expect("gateway")
}

fn user_msg(text: &str) -> Vec<LlmMessage> {
    vec![LlmMessage::text(LlmRole::User, text)]
}

fn run_context<'a>(ctx: &'a AuthContext, preview: &str) -> RunContext<'a> {
    RunContext {
        ctx,
        idempotency_prefix: format!("run-{}:0", uuid::Uuid::new_v4()),
        trace_id: None,
        input_preview: preview.to_string(),
        app_id: None,
        // テストは単独 run。
        owns_trace: true,
    }
}

/// ツール無し・ツールを呼ばない発話 → 自然終了し Text イベントが流れる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_agent_completes_without_tools() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let tools: Vec<Arc<dyn Tool>> = vec![];
    let mut sink = TestSink::new();

    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("hello world"),
        &run_context(&c, "hello world"),
        &AgentOptions::default(),
        None,
        None,
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    assert_eq!(stop, AgentStop::Completed, "ツールを呼ばず自然終了する");
    let text: String = sink
        .events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        text.contains("hello world"),
        "本文が Text で流れる: {text:?}"
    );
    assert_eq!(
        sink.count(|e| matches!(e, AgentEvent::ToolCall { .. })),
        0,
        "ツール呼出は起きない"
    );
}

/// `search:` 始まりの発話 → stub がツールを呼び、ループが dispatch して観測を戻し完了する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_agent_dispatches_tool_then_completes() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(MockSearchTool)];
    let mut sink = TestSink::new();

    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("search: 経費規程"),
        &run_context(&c, "search: 経費規程"),
        &AgentOptions::chat(4),
        None,
        None,
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    // 1 ターン目でツールを呼び、2 ターン目は tool_result 済みで自然終了する。
    assert_eq!(stop, AgentStop::Completed, "ツール実行後に完了する");
    assert_eq!(
        sink.count(|e| matches!(e, AgentEvent::ToolCall { name, .. } if name == "doc_search")),
        1,
        "doc_search が 1 回呼ばれる"
    );
    let tool_result_ok = sink.events.iter().any(
        |e| matches!(e, AgentEvent::ToolResult { ok, content, .. } if *ok && content.contains("経費規程")),
    );
    assert!(tool_result_ok, "ツール観測が成功として戻る");
    assert_eq!(
        sink.count(|e| matches!(e, AgentEvent::Citation(_))),
        1,
        "引用が 1 件流れる"
    );
    // 成果物はツール呼び出し ID に紐づいた Artifact イベントとして流れる（Task 4.11）。
    let artifact_ok = sink.events.iter().any(|e| {
        matches!(e, AgentEvent::Artifact { tool_call_id, artifact }
            if !tool_call_id.is_empty() && artifact.name == "result.csv" && artifact.node_id == "artifact-n1")
    });
    assert!(artifact_ok, "成果物イベントが 1 件流れる");
    // 参照カードは builder_refs の中身のまま BuilderRef イベントとして流れる（D-204）。
    let builder_refs: Vec<&serde_json::Value> = sink
        .events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::BuilderRef { item } => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(builder_refs.len(), 1, "参照カードが 1 件流れる");
    assert_eq!(builder_refs[0]["kind"], "workflow");
    assert_eq!(builder_refs[0]["id"], "wf-1");
}

/// プロバイダ固有の推論アイテム（#542）は、前後の本文・ツール呼び出しと届いた順のまま assistant
/// メッセージに積まれ、次のステップのリクエストでそのまま送り返される（stub の `reasoning:` が
/// 2 ターン目に確かめる）。
#[tokio::test]
async fn run_agent_carries_reasoning_items_to_the_next_step() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(MockOkTool)];
    let mut sink = TestSink::new();

    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("reasoning: 考えてから呼ぶ"),
        &run_context(&c, "reasoning: 考えてから呼ぶ"),
        &AgentOptions::chat(4),
        None,
        None,
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    assert_eq!(stop, AgentStop::Completed);
    let text: String = sink
        .events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        text.contains("推論を引き継ぎました"),
        "2 ターン目の本文: {text}"
    );
}

/// 事前にキャンセル要求済みの sink → ループはステップ境界で即停止する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_agent_stops_on_cancellation() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let tools: Vec<Arc<dyn Tool>> = vec![];
    let mut sink = TestSink::cancelled();

    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("hello world"),
        &run_context(&c, "hello world"),
        &AgentOptions::default(),
        None,
        None,
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    assert_eq!(stop, AgentStop::Cancelled, "キャンセルで停止する");
    assert!(
        sink.events.is_empty(),
        "ステップ境界で即停止しイベントは流れない"
    );
}

/// `max_steps=1` でツールが呼ばれ続ける入力 → ステップ上限で MaxSteps 停止する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_agent_stops_on_max_steps() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(MockSearchTool)];
    let mut sink = TestSink::new();

    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("search: 上限テスト"),
        &run_context(&c, "search: 上限テスト"),
        &AgentOptions::chat(1),
        None,
        None,
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    // step 0 でツールを呼び観測まで進むが、上限 1 のためステップ予算で停止。
    assert_eq!(
        stop,
        AgentStop::Budget(BudgetKind::Steps),
        "最大ステップで停止する"
    );
    assert_eq!(
        sink.count(|e| matches!(e, AgentEvent::ToolCall { .. })),
        1,
        "上限内で 1 回はツールを呼ぶ"
    );
    // **上限で切るときも成果物は書かせる**（#407）。ツールを外した 1 ターンを回すので、
    // 「トークンを使ったのに何も返らない」で終わらない。
    assert!(
        sink.count(|e| matches!(e, AgentEvent::Text(_))) > 0,
        "予算で畳む前に着地ターンの本文が流れる"
    );
}

/// 自律プロファイル: `plan:` 駆動で plan メタツールを呼び、計画分解イベントが流れて完了する（5.2）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn autonomous_plan_decomposition_emits_plan_event() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    // 自律版はループが plan メタツールを提示する。ユーザーツールも 1 つ足す。
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(MockSearchTool)];
    let mut sink = TestSink::new();

    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("plan: 調査, 実装, 検証"),
        &run_context(&c, "plan"),
        &AgentOptions::autonomous(20, None, 1_000_000, 1_000_000),
        None,
        None,
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    assert_eq!(stop, AgentStop::Completed, "計画→次ターンで自然終了する");
    // 計画分解イベントが 1 回流れ、3 サブタスクを持つ。
    let plan = sink.events.iter().find_map(|e| match e {
        AgentEvent::PlanUpdated(p) => Some(p.clone()),
        _ => None,
    });
    let plan = plan.expect("PlanUpdated が流れる");
    assert_eq!(plan.subtasks.len(), 3, "3 サブタスクに分解される");
    assert_eq!(plan.subtasks[0].title, "調査");
    assert_eq!(plan.revision, 1);
    // plan ツールは横取りされ、ユーザーツール（doc_search）は呼ばれない。
    assert_eq!(
        sink.count(|e| matches!(e, AgentEvent::ToolCall { name, .. } if name == "doc_search")),
        0
    );
}

/// 自律プロファイル: `loop:` ＋常に失敗するツール → 同一失敗の反復をループ検出し安全停止する（5.5）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn autonomous_loop_detection_stops_safely() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(MockFailTool)];
    let mut sink = TestSink::new();

    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("loop: fail forever"),
        &run_context(&c, "loop"),
        // 予算は潤沢（ループ検出が先に効くことを見る）。
        &AgentOptions::autonomous(100, None, 1_000_000_000, 1_000_000_000),
        None,
        None,
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    assert_eq!(
        stop,
        AgentStop::LoopDetected,
        "同一失敗の反復で安全停止する"
    );
    // 失敗回復イベント（StopLooping）が流れる。
    let stopped = sink.events.iter().any(|e| {
        matches!(e, AgentEvent::FailureRecovery { action, .. }
            if *action == agent_core::RecoveryAction::StopLooping)
    });
    assert!(stopped, "ループ検出の FailureRecovery が流れる");
}

/// 自律プロファイル: `loop:` ＋常に成功するツール → トークン予算の超過で安全停止する（5.7）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn autonomous_token_budget_stops_safely() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(MockOkTool)];
    let mut sink = TestSink::new();

    // トークン上限を小さく、ステップ上限を大きく → トークンで先に停止する。
    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("loop: keep going"),
        &run_context(&c, "loop"),
        // 上限判定は **`fresh_tokens`（新規ぶん）** で行う（#404）。スタブは履歴の語数を
        // prompt とみなすので、ツール結果が 1 つ積まれるたびに 10 前後ずつ伸びる。
        // 上限 100（80%=80 で警告 → 超過）なら、警告の帯（80〜99）に必ず 1 回入る。
        &AgentOptions::autonomous(1000, None, 100, 1_000_000_000),
        None,
        None,
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    assert_eq!(
        stop,
        AgentStop::Budget(BudgetKind::Tokens),
        "トークン予算で安全停止する"
    );
    // 上限接近で予算警告が少なくとも 1 回流れる。
    assert!(
        sink.count(|e| matches!(e, AgentEvent::BudgetWarning { .. })) >= 1,
        "予算警告イベントが流れる"
    );
    // 最後のコンテキスト表示は着地の生成（ツール定義を送らない）を指す。
    let last = sink
        .events
        .iter()
        .rev()
        .find_map(|e| match e {
            AgentEvent::ContextUsage(u) => Some(u),
            _ => None,
        })
        .expect("context_usage が流れる");
    let tools = last
        .categories
        .iter()
        .find(|c| c.category == agent_core::ContextCategory::Tools)
        .expect("ツール定義のカテゴリ");
    assert_eq!(tools.tokens, 0, "着地の生成はツール定義を送らない");
}

/// 承認が必要な決定的ツール（`requires_confirmation=true`）。実行回数を数える。
struct MockConfirmTool {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for MockConfirmTool {
    #[allow(clippy::unnecessary_literal_bound)]
    fn name(&self) -> &str {
        "danger"
    }
    #[allow(clippy::unnecessary_literal_bound)]
    fn description(&self) -> &str {
        "承認が必要なテストツール。"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {}, "additionalProperties": true })
    }
    fn requires_confirmation(&self) -> bool {
        true
    }
    async fn call(
        &self,
        _ctx: &AuthContext,
        _input: serde_json::Value,
        _trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutcome::ok("実行しました"))
    }
}

/// 決定を固定で返すフェイク承認者。
struct FakeApprover {
    decision: ApprovalDecision,
}

#[async_trait]
impl Approver for FakeApprover {
    async fn decide(
        &self,
        _tool_call_id: &str,
        _name: &str,
        _input: &serde_json::Value,
    ) -> ApprovalDecision {
        self.decision
    }
}

/// 承認された破壊系ツールは実行され、承認要求/結果イベントが流れる（5.6）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_granted_runs_tool() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let calls = Arc::new(AtomicUsize::new(0));
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(MockConfirmTool {
        calls: calls.clone(),
    })];
    let approver = FakeApprover {
        decision: ApprovalDecision::Approved,
    };
    let mut sink = TestSink::new();

    // loop: で tools[0]（danger）を呼ぶ。max_steps=1 で 1 回だけ。
    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("loop: do danger"),
        &run_context(&c, "loop"),
        &AgentOptions::autonomous(1, None, 1_000_000, 1_000_000),
        None,
        Some(&approver),
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    assert_eq!(stop, AgentStop::Budget(BudgetKind::Steps));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "承認後にツールが実行される"
    );
    assert_eq!(
        sink.count(|e| matches!(e, AgentEvent::ApprovalRequested { .. })),
        1,
        "承認要求が 1 回流れる"
    );
    let approved = sink
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::ApprovalResolved { approved: true, .. }));
    assert!(approved, "承認結果（true）が流れる");
}

/// 却下された破壊系ツールは実行されず、観測に却下が戻る（5.6）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_rejected_skips_tool() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let calls = Arc::new(AtomicUsize::new(0));
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(MockConfirmTool {
        calls: calls.clone(),
    })];
    let approver = FakeApprover {
        decision: ApprovalDecision::Rejected,
    };
    let mut sink = TestSink::new();

    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("loop: do danger"),
        &run_context(&c, "loop"),
        &AgentOptions::autonomous(1, None, 1_000_000, 1_000_000),
        None,
        Some(&approver),
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    assert_eq!(stop, AgentStop::Budget(BudgetKind::Steps));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "却下でツールは実行されない"
    );
    let rejected = sink.events.iter().any(|e| {
        matches!(
            e,
            AgentEvent::ApprovalResolved {
                approved: false,
                ..
            }
        )
    });
    assert!(rejected, "承認結果（false）が流れる");
    let observed = sink.events.iter().any(
        |e| matches!(e, AgentEvent::ToolResult { ok, content, .. } if !*ok && content.contains("却下")),
    );
    assert!(observed, "却下が観測として戻る");
}

/// 承認待ち中のキャンセルは run を停止する（5.6）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_cancelled_stops_run() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let calls = Arc::new(AtomicUsize::new(0));
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(MockConfirmTool {
        calls: calls.clone(),
    })];
    let approver = FakeApprover {
        decision: ApprovalDecision::Cancelled,
    };
    let mut sink = TestSink::new();

    let stop = run_agent(
        &gateway,
        &tools,
        user_msg("loop: do danger"),
        &run_context(&c, "loop"),
        &AgentOptions::autonomous(10, None, 1_000_000, 1_000_000),
        None,
        Some(&approver),
        &mut sink,
    )
    .await
    .expect("run_agent 成功")
    .stop;

    assert_eq!(stop, AgentStop::Cancelled, "承認待ちキャンセルで停止");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// 事前許可（auto-approve）済みツールは承認なしで実行される（5.6 スコープ限定事前許可）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_authorized_tool_skips_approval() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let gateway = stub_gateway(pool);
    let c = ctx(&tenant);
    let calls = Arc::new(AtomicUsize::new(0));
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(MockConfirmTool {
        calls: calls.clone(),
    })];
    let approver = FakeApprover {
        decision: ApprovalDecision::Rejected, // 呼ばれたら却下だが、事前許可なので呼ばれない
    };
    let mut opts = AgentOptions::autonomous(1, None, 1_000_000, 1_000_000);
    opts.approval = ApprovalPolicy::auto(["danger".to_string()]);
    let mut sink = TestSink::new();

    run_agent(
        &gateway,
        &tools,
        user_msg("loop: do danger"),
        &run_context(&c, "loop"),
        &opts,
        None,
        Some(&approver),
        &mut sink,
    )
    .await
    .expect("run_agent 成功");

    assert_eq!(calls.load(Ordering::SeqCst), 1, "事前許可で承認なしに実行");
    assert_eq!(
        sink.count(|e| matches!(e, AgentEvent::ApprovalRequested { .. })),
        0,
        "承認要求は出ない"
    );
}

/// 窓の小さいモデルでは、設定値（24k）未満の履歴でも溢れる前に古いツール出力を畳む（#529）。
/// 同じ履歴を窓未設定のモデルで流すと畳まない（従来挙動の維持）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn autonomous_prunes_against_model_context_window() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let c = ctx(&tenant);
    let tools: Vec<Arc<dyn Tool>> = vec![];
    // ツール結果 2 件で概算 ≒ 12k トークン（設定値 24k 未満）。
    let big = "r".repeat(24_000);
    let history = || {
        let mut m = Vec::new();
        for i in 0..2 {
            let id = format!("call-{i}");
            m.push(LlmMessage {
                role: LlmRole::Assistant,
                content: vec![llm_gateway::Block::ToolUse {
                    id: id.clone(),
                    name: "mock_search".into(),
                    input: serde_json::json!({}),
                }],
            });
            m.push(LlmMessage {
                role: LlmRole::Tool,
                content: vec![llm_gateway::Block::tool_result(id, big.clone(), false)],
            });
        }
        m.push(LlmMessage::text(LlmRole::User, "まとめて"));
        m
    };
    let folded = |outcome: &agent_core::AgentOutcome| {
        outcome
            .checkpoint
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|b| {
                matches!(b, llm_gateway::Block::ToolResult { content, .. } if content.len() < big.len())
            })
            .count()
    };
    let opts = AgentOptions::autonomous(4, None, 10_000_000, 10_000_000);

    // 窓 16k・出力 4096 → 有効 ≒ 11.9k（soft 7.1k・hard 10.1k）。12k は非常閾値も超える。
    let small = stub_gateway_with_window(pool.clone(), Some(16_000));
    let mut sink = TestSink::new();
    let outcome = run_agent(
        &small,
        &tools,
        history(),
        &run_context(&c, "x"),
        &opts,
        None,
        None,
        &mut sink,
    )
    .await
    .expect("run_agent 成功");
    assert_eq!(outcome.stop, AgentStop::Completed);
    // 非常閾値で、最後のツール結果（「まとめて」の根拠）より前だけが畳まれる。
    assert_eq!(folded(&outcome), 1, "窓に合わせて古いツール出力が畳まれる");
    let last_result = outcome
        .checkpoint
        .messages
        .iter()
        .rev()
        .flat_map(|m| m.content.iter())
        .find_map(|b| match b {
            llm_gateway::Block::ToolResult { content, .. } => Some(content.len()),
            _ => None,
        });
    assert_eq!(last_result, Some(big.len()), "直前のツール結果は無傷で残る");

    let unknown = stub_gateway(pool);
    let mut sink = TestSink::new();
    let outcome = run_agent(
        &unknown,
        &tools,
        history(),
        &run_context(&c, "x"),
        &opts,
        None,
        None,
        &mut sink,
    )
    .await
    .expect("run_agent 成功");
    assert_eq!(
        folded(&outcome),
        0,
        "窓を知らなければ設定値どおり（24k 未満は畳まない）"
    );
}
