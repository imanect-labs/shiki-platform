//! agent-core のエージェントループ（Task 3.3/3.9 制約版 → Task 5.1〜5.7 自律拡張）。
//!
//! LLM↔ツールのループ（計画→ツール呼出→観測→継続→終了）。ツールセット非依存で [`Tool`] を差す。
//! [`AgentProfile`] で挙動を切り替える: **Chat**＝短ホライズン・安全ツール（Phase 3/4 と同一）、
//! **Autonomous**＝長ホライズン・フルツール＋予算ガード（5.7）・計画分解（5.2）・コンテキスト剪定（5.3）・
//! 失敗ループ検出（5.5）。ツール呼出/結果/引用/計画/予算は [`EventSink`] で逐次外部化する。
//!
//! ツール自動選択ポリシ（Task 3.9）: 利用可能ツールを全提示し、モデルが自動選択する。
//! `requires_confirmation()` なツール（破壊/権限/高コスト系）は事前許可が無ければ実行しない。

use crate::agent_compact::{recover_overflow, WindowView};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use authz::AuthContext;
use llm_gateway::{
    Block, GenerateRequest, GenerationRecord, LlmGateway, Message as LlmMessage, Role as LlmRole,
    StopReason, StreamDelta, ToolDef, Usage,
};

use crate::agent_observation::{
    append_budget_observation, budget_system_prompt, nudge_empty_response,
};
use crate::approval::Approver;
use crate::budget::BudgetCheck;
use crate::checkpoint::Checkpoint;
use crate::event::{
    await_unless_cancelled, next_unless_cancelled, AgentError, AgentEvent, EventSink, NextDelta,
    RecoveryAction,
};
use crate::loop_detect::LoopDetector;
use crate::plan;
use crate::profile::{AgentOptions, AgentOutcome, StepBudget, WindowFit};
use crate::tool::Tool;

/// 計画メタツールの名前（自律版のみ提示・ループが横取りしてツールへは dispatch しない）。
pub(crate) const PLAN_TOOL: &str = crate::vocab::MetaToolName::Plan.as_str();

/// ループの停止理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStop {
    /// モデルが自然終了した。
    Completed,
    /// **1 応答の出力上限**（`max_tokens`）で切れた。完了ではない。
    ///
    /// `Completed` に潰すと、空の成果物が「正常終了」として報告される。実測（#407 の検証委譲）
    /// では、検証ロールの子が思考で 1 応答の枠を使い切って本文ゼロで終わり、親には
    /// 「停止理由: Completed なのに findings が無い」と届いた（親のログに「which is odd」と
    /// 残っている）。原因が言えないと、やり直すべきか自分でやるべきかも判断できない。
    Truncated,
    /// 最大ステップ/時間/トークン/コストの予算に達した（安全停止・Task 5.7）。
    Budget(crate::budget::BudgetKind),
    /// 同一失敗のループを検出して安全停止した（Task 5.5）。
    LoopDetected,
    /// キャンセル要求で停止した。
    Cancelled,
}

/// 1 run の会計/計装コンテキスト。
pub struct RunContext<'a> {
    pub ctx: &'a AuthContext,
    /// 冪等キーの接頭辞（`<run_id>:<attempt>`）。ステップごとに `:<step>` を足す。
    pub idempotency_prefix: String,
    pub trace_id: Option<String>,
    /// Langfuse 入力プレビュー（発話）。
    pub input_preview: String,
    /// 呼び出し元ミニアプリ（ゲートウェイ agent.invoke・Task 9.9）。chat 等は `None`。
    pub app_id: Option<uuid::Uuid>,
    /// **この run が trace の起点か。**
    ///
    /// サブエージェントは親と同じ `trace_id` を受け継ぐ（tools/subagent.rs）。
    /// step は子でも 0 から始まるので、これが無いと子の目的文が
    /// Langfuse の trace input を上書きし、利用者の最初の質問が消える。
    pub owns_trace: bool,
}

/// 累積中のツール呼び出し（1 ステップ分）。
pub(crate) struct PendingCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) input: serde_json::Value,
}

/// エージェントループを回す。ツールは全提示し、モデルが自動選択する。
///
/// `resume` を渡すと当該チェックポイント（計画・消費・履歴）から再開する（ステップ境界復元・5.5）。
/// 新規開始なら `None`（`messages` を起点に開始）。戻り値は停止理由＋再開用チェックポイント。
#[allow(clippy::too_many_arguments, clippy::too_many_lines)] // 引数の 8 点は本質的。予算の拡張（D-204）と圧縮・窓あふれのやり直し（#1408）の分岐で伸びる。
pub async fn run_agent(
    gateway: &LlmGateway,
    tools: &[Arc<dyn Tool>],
    messages: Vec<LlmMessage>,
    run: &RunContext<'_>,
    opts: &AgentOptions,
    resume: Option<Checkpoint>,
    approver: Option<&dyn Approver>,
    sink: &mut dyn EventSink,
) -> Result<AgentOutcome, AgentError> {
    // 上限は初回から知らせる。run 内で同じ system を使い、残量は観測に載せる。
    // 呼び出し元の opts を変えず、resume でも指示を重複させない。
    let run_opts = run_options(opts, tools);
    let opts = &run_opts;
    let tool_map: HashMap<&str, &Arc<dyn Tool>> = tools.iter().map(|t| (t.name(), t)).collect();
    // 出番の限られるツールは定義を遅延にし、`tool_search` で読み込ませる（候補は提示済みの
    // ツールだけ＝検索で認可は広がらない・tool_search.rs）。
    let (tool_defs, tool_search) =
        crate::tool_search::prepare(build_tool_defs(tools, opts), &opts.tool_search);
    // 文書の埋め込みを先に温めておく（モデルが最初に検索するまでに間に合えば融合で返せる）。
    if let Some(search) = &tool_search {
        search.prewarm(run.ctx);
    }

    // 再開 or 新規開始の状態。ループ検出器はチェックポイントから復元する（resume で失敗履歴を失わない）。
    // 種別の無い旧チェックポイントの作業記録は、組み直した履歴と照合して読み替える。
    let mut state = match resume {
        Some(mut state) => {
            crate::work_log_upgrade::upgrade(&mut state, &messages);
            state
        }
        None => Checkpoint::start(messages),
    };
    let mut detector = state.loop_detector.clone();
    let mut warned: std::collections::HashSet<crate::budget::BudgetKind> =
        std::collections::HashSet::new();
    // 剪定閾値はモデルの窓を天井にする（#529）。見積りは各ステップの実測 prompt で補正する。
    // 窓から空ける出力の上限は、予算を広げたら広げた値で引き直す（D-204）。
    let window_tokens = gateway.context_window_tokens(opts.model.as_deref());
    let resolve_limits = |max_output_tokens: Option<u32>| {
        crate::context::ContextLimits::resolve(
            opts.context_soft_limit_tokens,
            opts.context_keep_recent,
            window_tokens,
            max_output_tokens,
        )
    };
    let mut limits = resolve_limits(opts.max_tokens);
    // 作成系の道具を呼んで予算を広げたか（この呼び出しの中での移り変わりを見るだけ・保存しない・D-204）。
    let mut extended = false;
    // 実測の補正がまだ無い（新規開始・旧チェックポイント）なら、固定分（system＋ツール定義）を
    // 概算で入れておく。最初の 1 回で溢れて拒否されると、補正に必要な実測すら得られない。
    // 実測済みなら（0 でも）その値を使う。
    // 遅延ロードで未読込のツール定義は文脈に載らないので数えない。
    let context_tool_tokens = |messages: &[llm_gateway::Message]| {
        crate::context::estimate_static_tokens(
            None,
            llm_gateway::tool_loading::context_tools(&tool_defs, messages),
        )
    };
    let tool_tokens = context_tool_tokens(&state.messages);
    let initial_overhead = state.context_overhead_tokens.unwrap_or_else(|| {
        crate::context::estimate_static_tokens(opts.system.as_deref(), [])
            .saturating_add(tool_tokens)
    });
    let mut gauge =
        crate::context::ContextGauge::with_overhead(initial_overhead).with_tool_tokens(tool_tokens);
    // 直近に圧縮したステップ（連続して要約しない）と、窓あふれ・出力上限の引き上げのやり直し。
    let mut compaction = crate::agent_compact::CompactionState::new(
        crate::context::estimate_static_tokens(opts.system.as_deref(), []),
    );

    let stop = loop {
        if sink.is_cancelled() {
            break AgentStop::Cancelled;
        }
        // 作成系の道具を呼んでいれば、広げた予算と 1 応答の上限で回す（毎ステップ履歴から導く・D-204）。
        // 広げた上限はモデルの窓に収める。見積りの固定分には tool_search で読み込んだ定義の増分も入れる
        // （拡張のある run だけ。剪定する自律版は下でも同じものを足す）。
        if opts.budget_extension.is_some() {
            gauge.observe_tools(context_tool_tokens(&state.messages));
        }
        let fit = WindowFit {
            window_tokens,
            overhead_tokens: gauge.overhead_tokens(),
        };
        let budget =
            opts.step_budget_within(&state.messages, fit, state.spent.last_prompt_tokens());
        if budget.extended && !extended {
            extended = true;
            // 元の上限に対して出した警告を引きずらない（広げた上限に近づいたら出し直す）。
            warned.clear();
            limits = resolve_limits(budget.max_tokens);
            tracing::info!(
                step = state.spent.steps,
                max_steps = budget.budget.max_steps,
                max_fresh_tokens = ?budget.budget.max_tokens,
                max_cost_usd_micros = ?budget.budget.max_cost_usd_micros,
                max_response_tokens = ?budget.max_tokens,
                "作成系の道具を呼んだので、予算を 1 回だけ広げた"
            );
        }
        // --- 予算ガード（ステップに入る前に判定・Task 5.7）。 ---
        match budget.budget.check(&state.spent, Instant::now()) {
            // 上限で畳む前に、**ツールを外した 1 ターンだけ**回して成果物を書かせる。
            BudgetCheck::Exceeded(kind) => {
                // 着地の最中に止められたら、予算超過ではなくユーザー停止として返す。
                if crate::agent_land::land_on_budget(
                    gateway,
                    run,
                    opts,
                    budget.max_tokens,
                    &mut state,
                    sink,
                )
                .await?
                {
                    break AgentStop::Cancelled;
                }
                break AgentStop::Budget(kind);
            }
            BudgetCheck::Warn(kind, used, limit) => {
                if warned.insert(kind) {
                    sink.emit(AgentEvent::BudgetWarning { kind, used, limit })
                        .await?;
                }
            }
            BudgetCheck::Ok => {}
        }

        // --- コンテキスト剪定（自律版のみ・古い大きなツール出力を畳む・Task 5.3）。 ---
        if opts.profile.is_autonomous() {
            // tool_search で読み込んだ定義の増分を見積りに足す（次の実測で置き換わる）。
            let tool_est = context_tool_tokens(&state.messages);
            gauge.observe_tools(tool_est);
            // 窓を知っているモデルでは、**畳む前に**古いやり取りを要約で置き換え、残りを剪定する。
            let view = WindowView::new(&limits, &gauge, tool_est);
            crate::agent_compact::before_step(
                gateway,
                run,
                opts,
                &mut state,
                sink,
                view,
                &mut compaction,
            )
            .await?;
        }

        // 補正の基準（送る履歴の見積り）。剪定するのは自律版だけなので Chat では測らない。
        let sent_estimate = opts
            .profile
            .is_autonomous()
            .then(|| crate::context::estimate_prompt_tokens(&state.messages));
        let steps_before = state.spent.steps;
        let step_budget = compaction.to_estimate(limits.step_results(opts.aids.step_result_budget));
        // 出力上限で呼び出しが切れた直後は、そのステップだけ上限を引き上げる（窓の残りまで）。
        let boosted =
            compaction.step_options(opts, &state.messages, WindowView::new(&limits, &gauge, 0));
        // 生成に渡す出力上限は予算側（作成系の道具で広げた値・D-204）が持つので、引き上げはそちらへ反映する。
        let budget = match &boosted {
            Some(b) => crate::profile::StepBudget {
                max_tokens: budget.max_tokens.max(b.max_tokens),
                ..budget
            },
            None => budget,
        };
        let step_outcome = match run_step(
            gateway,
            &tool_defs,
            &tool_map,
            tool_search.as_ref(),
            run,
            boosted.as_ref().unwrap_or(opts),
            &budget,
            fit,
            approver,
            &mut state,
            sink,
            &mut detector,
            step_budget,
        )
        .await
        {
            // 引き上げた出力上限のぶん窓を超えて拒否された（窓の残りの見積りは、直近の実測より
            // 後に足された分を手元の見積りで数えるので甘くなりうる）: 引き上げずにやり直す。
            Err(AgentError::Llm(msg))
                if boosted.is_some() && crate::agent_compact::is_context_overflow(&msg) =>
            {
                compaction.boost_refused = true;
                continue;
            }
            // 窓あふれで拒否された: 圧縮（できなければ非常の剪定）をして、1 度だけやり直す。
            // 拒否は応答の前に起きるので、履歴にはこのステップの痕跡が無い（やり直して安全）。
            Err(AgentError::Llm(msg))
                if opts.aids.overflow_retry
                    && !compaction.overflow_retried
                    && crate::agent_compact::is_context_overflow(&msg) =>
            {
                let view = WindowView::new(&limits, &gauge, context_tool_tokens(&state.messages));
                let cs = &mut compaction;
                if !recover_overflow(gateway, run, opts, &mut state, sink, view, cs).await? {
                    return Err(AgentError::Llm(msg));
                }
                continue;
            }
            other => other?,
        };
        compaction.step_done();
        // 生成まで進んだステップだけ実測で補正する（途中キャンセルは報告が無い）。
        if let Some(sent) = sent_estimate.filter(|_| state.spent.steps > steps_before) {
            gauge.calibrate(sent, state.spent.last_prompt_tokens());
            // このステップで読み込んだ定義は実測に入っていない。保存前に足しておく（再開時の
            // 基準は履歴から求めるので、ここで足さないと再開直後に見落とす）。
            gauge.observe_tools(context_tool_tokens(&state.messages));
            state.context_overhead_tokens = Some(gauge.overhead_tokens());
        }
        // ステップ境界でループ検出器の状態をチェックポイントへ畳み込む（中断/再開に耐える）。
        state.loop_detector = detector.clone();
        match step_outcome {
            // **継続する**ステップ境界のみ durable run へ永続化する（クラッシュ/takeover 時は
            // ここから再開する・#351）。終端ステップ（自然終了・予算・ループ検出）では保存しない:
            // finalize 前にクラッシュすると、最終応答を含むチェックポイントから再開して LLM を
            // もう一度呼び、二重応答/余分なツール実行が起きるため（takeover は一つ前の境界から
            // 終端ステップを再生成して収束する）。非永続シンクは no-op。
            StepOutcome::Continue => sink.save_checkpoint(&state).await?,
            StepOutcome::Stop(stop) => break stop,
        }
    };

    Ok(AgentOutcome {
        stop,
        checkpoint: state,
    })
}

/// run 内で使う options（system に予算の説明と作業の作法を足す）。
///
/// 上限は初回から知らせる。run 内で同じ system を使い、残量は観測に載せる。
/// 呼び出し元の opts を変えず、resume でも指示を重複させない。
fn run_options(opts: &AgentOptions, tools: &[Arc<dyn Tool>]) -> AgentOptions {
    let mut run_opts = opts.clone();
    let has_tools = !tools.is_empty() || (opts.profile.is_autonomous() && opts.offer_plan_tool);
    run_opts.system = Some(budget_system_prompt(
        opts.system.as_deref(),
        &opts.budget,
        has_tools,
        opts.budget_extension.is_some(),
    ));
    // 小さいモデル向けの作業の作法（自律版・ツールあり）。run 内で固定（キャッシュを壊さない）。
    if opts.profile.is_autonomous() && has_tools && opts.aids.discipline_prompt {
        if let Some(system) = run_opts.system.as_mut() {
            system.push_str(crate::agent_observation::DISCIPLINE_PROMPT);
        }
    }
    // 圧縮を使う run では、要約の扱いを system で伝える（要約は指示ではない・compaction.rs）。
    if opts.profile.is_autonomous() && opts.compaction.enabled {
        // 手動の圧縮の要約を履歴に持つ run では、呼び出し側が既に足している（重ねない）。
        if let Some(system) = run_opts
            .system
            .as_mut()
            .filter(|s| !s.contains(crate::compaction::SUMMARY_SYSTEM_NOTE))
        {
            system.push_str(crate::compaction::SUMMARY_SYSTEM_NOTE);
        }
    }
    run_opts
}

/// 1 ステップの結果（継続 or 停止）。
enum StepOutcome {
    Continue,
    Stop(AgentStop),
}

/// LLM エラーをループのエラーへ写す。
///
/// **利用枠超過だけは種別を保つ**。文字列に潰すと「LLM が壊れた」と「枠を使い切った」の
/// 区別が消え、ユーザーにはプロバイダの生 JSON が出る（実測でその状態だった）。
pub(crate) fn map_llm_error(e: llm_gateway::LlmError) -> AgentError {
    match e {
        llm_gateway::LlmError::RateLimited(msg) => AgentError::RateLimited(msg),
        other => AgentError::Llm(other.to_string()),
    }
}

/// 1 ステップ（1 LLM 生成＋そのツール実行）を回し、状態を進める。
#[allow(clippy::too_many_lines, clippy::too_many_arguments)] // ストリーム分岐＋ツール実行で伸びる。
async fn run_step(
    gateway: &LlmGateway,
    tool_defs: &[ToolDef],
    tool_map: &HashMap<&str, &Arc<dyn Tool>>,
    tool_search: Option<&crate::tool_search::ToolSearch>,
    run: &RunContext<'_>,
    opts: &AgentOptions,
    // このステップの予算と 1 応答の出力上限（予算を広げていれば広げた値・D-204）。
    budget: &StepBudget<'_>,
    // 広げた 1 応答の上限を窓に収める材料（切れた呼び出しで広がる上限を知らせるのに使う・D-204）。
    fit: WindowFit,
    approver: Option<&dyn Approver>,
    state: &mut Checkpoint,
    sink: &mut dyn EventSink,
    detector: &mut LoopDetector,
    step_budget: Option<usize>,
) -> Result<StepOutcome, AgentError> {
    let step = state.spent.steps;
    let req = GenerateRequest {
        model: opts.model.clone(),
        system: opts.system.clone(),
        messages: state.messages.clone(),
        tools: tool_defs.to_vec(),
        // 思考だけで出力上限に達した直後の書き直しは思考を絞る（同じ深さで考え直すと、また
        // 上限を使い切って止まる）。
        effort: if crate::agent_observation::thinking_was_exhausted(&state.messages) {
            Some(llm_gateway::Effort::Low)
        } else {
            opts.effort
        },
        max_tokens: budget.max_tokens,
        // skill のモデル既定（Task 6.9）。None は provider 既定。
        temperature: opts.temperature,
        session_id: opts.session_id.clone(),
        response_format: None,
    };
    // Langfuse の所要時間に使う（未指定だと 0 秒と表示される）。
    let started_at = chrono::Utc::now();
    // 確立待ち（応答ヘッダ・再試行）の間に止められても手放す（#602）。
    let Some(stream) = await_unless_cancelled(gateway.stream(run.ctx, req), sink).await else {
        return Ok(StepOutcome::Stop(AgentStop::Cancelled));
    };
    let mut stream = stream.map_err(map_llm_error)?;

    let mut text_acc = String::new();
    let mut pending_names: HashMap<String, String> = HashMap::new();
    // 始まり（`ToolUseStart`）の届いた呼び出しを届いた順に（引数の届かなかった呼び出しを拾う・BUG-225）。
    let mut started: Vec<(String, String)> = Vec::new();
    let mut calls: Vec<PendingCall> = Vec::new();
    // assistant メッセージのブロックを**届いた順**に積む（推論アイテムは直後の本文・ツール呼び出しと
    // 対で送り返す必要があり、並べ替えると Responses が拒否する・#542）。本文は直前のブロックが本文なら
    // そこへ足し、推論アイテム・ツール呼び出しの後なら新しい本文ブロックを始める。
    let mut ordered: Vec<Block> = Vec::new();
    let mut usage = Usage::default();
    let mut final_stop = StopReason::EndTurn;
    // 思考を受け取ったか（思考だけで上限に達した応答の催促は、実際に思考した応答にだけ効かせる）。
    let mut thought = false;
    let continuing = crate::agent_observation::is_text_continuation(&state.messages);

    loop {
        // 黙っている間も停止を見張り、止まったらストリームを drop して上流を手放す（#602）。
        let delta = match next_unless_cancelled(&mut stream, sink).await {
            NextDelta::Item(delta) => delta,
            NextDelta::End => break,
            NextDelta::Cancelled => return Ok(StepOutcome::Stop(AgentStop::Cancelled)),
        };
        match delta.map_err(map_llm_error)? {
            StreamDelta::TextDelta { text } => {
                if !text.is_empty() {
                    match ordered.last_mut() {
                        Some(Block::Text { text: last }) => last.push_str(&text),
                        _ => ordered.push(Block::Text { text: text.clone() }),
                    }
                }
                text_acc.push_str(&text);
                sink.emit(AgentEvent::Text(text)).await?;
            }
            StreamDelta::ThinkingDelta { text } => {
                thought = true;
                // 本文の続きを書く生成では思考を画面へ流さない。思考が挟まると直前の本文と
                // 別ブロックになり、表の行・```ブロックの途中から続く本文が別の Markdown として
                // 描画されて壊れる（chat の sink・画面は思考を本文の区切りにする）。
                if !continuing {
                    sink.emit(AgentEvent::Thinking(text)).await?;
                }
            }
            StreamDelta::ToolUseStart { id, name } => {
                started.push((id.clone(), name.clone()));
                pending_names.insert(id, name);
            }
            StreamDelta::ToolUseInputDelta { .. } => {}
            StreamDelta::ReasoningItem { provider, item } => {
                ordered.push(Block::Reasoning { provider, item });
            }
            StreamDelta::ToolUseStop { id, input } => {
                let name = pending_names
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| "unknown".to_string());
                sink.emit(AgentEvent::ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                    // 同一ステップの呼び出しは同じ番号になる（UI の並行表示のグルーピング根拠）。
                    step: u32::try_from(step).unwrap_or(u32::MAX),
                })
                .await?;
                ordered.push(Block::ToolUse {
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                });
                calls.push(PendingCall { id, name, input });
            }
            StreamDelta::Done {
                stop_reason,
                usage: u,
            } => {
                final_stop = stop_reason;
                usage = u;
            }
        }
    }

    // 出力の上限で止まった応答で、始まりだけ届いて引数の届かなかった呼び出し（＝引数の途中で切れた呼び出し）。
    // アダプタは読めない引数の呼び出しを渡さない（BUG-225・D-156 (d)）ので、ここで拾わないと、モデルには何も
    // 返らず、作成系の道具の呼び出しで 1 応答の上限が広がることもない（D-204・D-216）。実行はしない。
    // 履歴には `{}` の呼び出しとして積み、次のツール結果で「切れた」と閉じる（画面のツールカードも同じ）。
    let cut: Vec<(String, String)> = if final_stop == StopReason::MaxTokens {
        started
            .into_iter()
            .filter(|(id, _)| !calls.iter().any(|c| &c.id == id))
            .collect()
    } else {
        Vec::new()
    };
    for (id, name) in &cut {
        sink.emit(AgentEvent::ToolCall {
            id: id.clone(),
            name: name.clone(),
            input: serde_json::json!({}),
            step: u32::try_from(step).unwrap_or(u32::MAX),
        })
        .await?;
        ordered.push(Block::ToolUse {
            id: id.clone(),
            name: name.clone(),
            input: serde_json::json!({}),
        });
    }

    // 本文に書かれたツール呼び出し（Qwen の `<tool_call>`・Gemma の `call:` 等）を回収する
    // （小さいモデル向け・call_repair.rs）。出力上限で切れた本文は対象にしない（途中かもしれない）。
    if opts.aids.text_tool_calls
        && calls.is_empty()
        && final_stop != StopReason::MaxTokens
        && !tool_defs.is_empty()
    {
        if let Some(recovered) = crate::agent_repair::recover_text_calls(
            tool_defs,
            &text_acc,
            step,
            &state.messages,
            &mut ordered,
            sink,
        )
        .await?
        {
            calls = recovered;
            final_stop = StopReason::ToolUse;
        }
    }
    // 揃った呼び出しがあるのに「自然終了」で届いた応答は、呼び出しを実行する（黙って畳まない・main の #1301）。
    // 出力上限で止まっても、引数が全部揃っている呼び出しは実行する。アダプタが引数の途中で切れた呼び出しを
    // 渡さなかった（上の `cut` に入る）なら、従来どおり書き直させる。
    final_stop = crate::agent_observation::settle_stop(
        final_stop,
        !calls.is_empty() && cut.is_empty(),
        calls
            .iter()
            .all(|c| crate::agent_observation::has_args(&c.input)),
    );

    // 会計＋Langfuse 計装（attempt/ステップ単位）＋予算の累積更新（Task 5.7）。
    let cost = gateway.estimate_cost_usd_micros(
        opts.model
            .as_deref()
            .unwrap_or_else(|| gateway.default_model()),
        usage,
    );
    gateway
        .record_generation(
            run.ctx,
            &GenerationRecord {
                idempotency_key: format!("{}:{}", run.idempotency_prefix, step),
                model: opts
                    .model
                    .clone()
                    .unwrap_or_else(|| gateway.default_model().to_string()),
                usage,
                trace_id: run.trace_id.clone(),
                input_preview: run.input_preview.clone(),
                output_preview: preview(&text_acc),
                app_id: run.app_id,
                source: usage_source(opts, run.app_id),
                // step 0 がそのリクエストの最初の生成。
                first_in_trace: run.owns_trace && step == 0,
                started_at: Some(started_at),
            },
        )
        .await;
    state
        .spent
        .add_step(usage.prompt_tokens, usage.completion_tokens, cost);
    // チェックポイントの step を消費ステップ数に追従させる（再開時の起点・監査の整合）。
    state.step = state.spent.steps;
    // 送った中身（このステップの応答を積む前の履歴）でコンテキストの内訳を出す。
    sink.emit(AgentEvent::ContextUsage(
        crate::context_usage::ContextUsage::of_request(
            gateway,
            opts.model.as_deref(),
            budget.max_tokens,
            opts.system.as_deref(),
            llm_gateway::tool_loading::context_tools(tool_defs, &state.messages),
            &state.messages,
            usage.prompt_tokens,
        ),
    ))
    .await?;

    // **本文もツール呼び出しも無い応答は「完了」ではない**。思考にだけ書いて content を空で
    // 返すプロバイダが実在する（実測: 委譲の子が 8 体中 3 体、本文ゼロで「正常終了」した）。
    // そのまま畳むと成果物が消えるので、**1 度だけ**書き直させる。空の assistant メッセージは
    // 積まない（content が空のメッセージを拒否するプロバイダがある）。
    //
    // 思考だけで出力上限に達した（本文もツール呼び出しも無い）: 作業の途中で手が止まっただけで、
    // 完了でも「本文の続き」でもない。思考を切り上げて次の手を出させる（何も積まずに次へ・main の #1261）。
    // 思考も無い空の応答（続きの催促に何も書けずに上限で止まったなど）は、思考を絞っても変わらないので催促しない。
    // 催促を使い切っても思考だけで止まるなら、空応答の催促（「本文として書いて」）は誤った指示になるので、
    // 空の assistant を積まずに打ち切りで止める。引数の途中で切れた呼び出し（`cut`）がある応答は、
    // 下で「切れた」と返して書き直させる。
    if final_stop == StopReason::MaxTokens
        && thought
        && calls.is_empty()
        && cut.is_empty()
        && text_acc.trim().is_empty()
        && crate::agent_observation::nudge_thinking_exhausted(
            &mut state.messages,
            budget.max_tokens,
        )
    {
        return Ok(StepOutcome::Continue);
    }
    if text_acc.is_empty() && calls.is_empty() && cut.is_empty() {
        if final_stop == StopReason::MaxTokens {
            return Ok(StepOutcome::Stop(AgentStop::Truncated));
        }
        if nudge_empty_response(&mut state.messages) {
            return Ok(StepOutcome::Continue);
        }
    }

    // ツール名の読み替え・引数の型の修復（読めない引数は実行せずにエラーで返す・call_repair.rs）。
    // 履歴の tool_use も直した形にする（厳格なプロバイダは履歴の名前・引数の形も検証する）。
    // 出力上限で切れた応答でも、切れる前に書き終えた呼び出しは実行する（切れた末尾だけ
    // 「書き直して」と返す）。全部を捨てると、実行していない処理を済んだと思い込むか、何も
    // 進まないと諦める（実測: 22 件の処理を 1 応答で書いて末尾で切れ、全件未処理のまま終えた）。
    // アダプタが渡さなかった切れた呼び出し（上の `cut`）がある応答は、下で全部を書き直させる（従来どおり）。
    let tail = if opts.aids.repair_calls && final_stop == StopReason::MaxTokens && cut.is_empty() {
        crate::agent_repair::truncated_tail(&calls)
    } else {
        Vec::new()
    };
    if !tail.is_empty() && tail.len() < calls.len() {
        final_stop = StopReason::ToolUse;
    }
    let mut repairs = if opts.aids.repair_calls && final_stop == StopReason::ToolUse {
        crate::agent_repair::repair_calls(tool_defs, &mut calls, &mut ordered)
    } else {
        crate::agent_repair::Repairs::default()
    };
    if final_stop == StopReason::ToolUse {
        repairs.mark_truncated(&tail, &calls, budget.max_tokens);
    }

    // assistant メッセージを履歴へ（届いた順のまま）。空の応答（催促しても本文も呼び出しも
    // 無かった）は積まない: content が空のメッセージを拒否するプロバイダがあり、続けて未完了の
    // 確認を入れると、次の要求がそのまま拒否される。
    if !ordered.is_empty() {
        state.messages.push(LlmMessage {
            role: LlmRole::Assistant,
            content: ordered,
        });
    }

    // ツール呼び出しの途中で出力上限に達した: どの呼び出しも実行せず、書き直させる。引数の途中で切れた呼び出し
    // （`cut`）と、引数まで届いた呼び出し（`calls`）とで返す文を分ける（届いた方を「切れた」と言わない）。
    if final_stop == StopReason::MaxTokens && !(calls.is_empty() && cut.is_empty()) {
        // 引数が読めない形で届いた呼び出し（生の文字列・OpenAI 互換のアダプタ）も、切れた呼び出しとして扱う。
        let (broken, whole): (Vec<PendingCall>, Vec<PendingCall>) =
            calls.into_iter().partition(|c| !c.input.is_object());
        let mut cut = cut;
        cut.extend(broken.into_iter().map(|c| (c.id, c.name)));
        let whole: Vec<(String, String)> = whole.into_iter().map(|c| (c.id, c.name)).collect();
        // 切れた呼び出しも履歴に入れたので、残量と次の応答の上限は入れた後の予算で数える（D-204・下の通常の道と同じ）。
        // 次の応答の上限は、次に送る prompt で窓に収めた値（実際に送る値と同じ）。
        let observed =
            opts.step_budget_within(&state.messages, fit, state.spent.last_prompt_tokens());
        if let Some(mut blocks) = crate::agent_observation::truncated_call_results(
            &state.messages,
            &crate::agent_observation::TruncatedCalls {
                cut: &cut,
                whole: &whole,
            },
            budget.max_tokens,
            observed.max_tokens,
        ) {
            for b in &blocks {
                if let Block::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } = b
                {
                    sink.emit(AgentEvent::ToolResult {
                        tool_call_id: tool_use_id.clone(),
                        ok: false,
                        content: content.clone(),
                    })
                    .await?;
                }
            }
            append_budget_observation(&mut blocks, &observed.budget, &state.spent);
            state.messages.push(LlmMessage {
                role: LlmRole::Tool,
                content: blocks,
            });
            return Ok(StepOutcome::Continue);
        }
        // 書き直させる回数を使い切った: 打ち切りで止める。出した画面のツールカードは、実行していないと閉じる
        // （出たまま止まらない）。モデルにはもう返さないので、履歴には積まない。
        for (id, _) in whole.iter().chain(&cut) {
            sink.emit(AgentEvent::ToolResult {
                tool_call_id: id.clone(),
                ok: false,
                content: "応答の出力上限で止まったため、実行していません。".to_string(),
            })
            .await?;
        }
        return Ok(StepOutcome::Stop(AgentStop::Truncated));
    }

    // 本文の途中で出力上限に達した: 完了ではないので、同じ run のまま続きを書かせる。
    // 次のステップへ進める予算が無ければ続けない（進んでも予算で止まり、未完の本文が
    // `Budget` の正常終了に見えてしまう。Truncated のまま畳んで中断の案内を出させる）。
    // 予算はこのステップの予算（作成系の道具で広げた後の上限・D-204）で数える（D-224）。
    let can_continue = matches!(
        budget.budget.check(&state.spent, Instant::now()),
        BudgetCheck::Ok | BudgetCheck::Warn(..)
    );
    if final_stop == StopReason::MaxTokens
        && calls.is_empty()
        && !text_acc.is_empty()
        && can_continue
    {
        // 本文の書き出しだけで、出力の大半を思考に使い切った: 本文の続きではなく次の手を出させる。
        if crate::agent_observation::output_mostly_hidden(&text_acc, usage.completion_tokens) {
            if let Some(nudge) = crate::agent_observation::thinking_exhausted_after_text(
                &state.messages,
                opts.max_tokens,
            ) {
                state.messages.push(nudge);
                return Ok(StepOutcome::Continue);
            }
        }
        if let Some(nudge) = crate::agent_observation::text_continuation(&state.messages) {
            state.messages.push(nudge);
            return Ok(StepOutcome::Continue);
        }
    }

    // 終了判定: ツール呼び出しが無ければ終わり。ただし **max_tokens で切れたのは完了ではない**。
    if final_stop != StopReason::ToolUse || calls.is_empty() {
        // 提出・保存などの最後の操作を忘れていないか 1 度だけ確かめさせる（自律版・予算が残って
        // いるときだけ・agent_observation.rs）。最後に呼ぶツールが決まっていればそれで判定し、
        // 決まっていなければ計画の未完了で判定する（提出済みなのに計画を更新していないだけの run で
        // 余分な 1 ステップを使わない）。
        if final_stop != StopReason::MaxTokens
            && opts.profile.is_autonomous()
            && opts.aids.completion_check
            && can_continue
            && match opts.final_tool.as_deref() {
                Some(t) => crate::agent_observation::nudge_missing_final_tool(state, t),
                None => crate::agent_observation::nudge_unfinished_plan(
                    &mut state.messages,
                    &state.plan,
                ),
            }
        {
            return Ok(StepOutcome::Continue);
        }
        return Ok(StepOutcome::Stop(if final_stop == StopReason::MaxTokens {
            AgentStop::Truncated
        } else {
            AgentStop::Completed
        }));
    }

    // ツール実行 → 観測を履歴へ。冪等 read は有界並列・それ以外は逐次（#349・agent_tools）。
    let phase = crate::agent_tools::ToolPhase {
        tool_map,
        tool_search,
        ctx: run.ctx,
        trace_id: run.trace_id.as_deref(),
        opts,
        approver,
        recall: crate::agent_archive::RecallAllowance::for_step(state, step_budget),
    };
    // 結果の後処理に使う（読み取り系か・呼び出しの名前と引数）。
    let call_info: Vec<(String, String, serde_json::Value, bool)> = calls
        .iter()
        .map(|c| {
            let ro = tool_map
                .get(c.name.as_str())
                .is_some_and(|t| t.is_read_only());
            (c.id.clone(), c.name.clone(), c.input.clone(), ro)
        })
        .collect();
    // 読めない引数の呼び出しは実行しない（結果は修復側で作り、呼び出し順に差し込む）。
    let (calls, invalid) = repairs.split_invalid(calls);
    let (mut result_blocks, looping, external) = match crate::agent_tools::run_tool_calls(
        &phase,
        calls,
        &mut state.plan,
        &mut state.citations,
        &mut state.help_citations,
        sink,
        detector,
    )
    .await?
    {
        crate::agent_tools::ToolPhaseOutcome::Cancelled { external } => {
            // キャンセルでも走った分は計上してから止める（「止めれば無料」を作らない）。
            state.spent.add_external(
                external.tokens,
                external.fresh_tokens,
                external.cost_usd_micros,
            );
            return Ok(StepOutcome::Stop(AgentStop::Cancelled));
        }
        crate::agent_tools::ToolPhaseOutcome::Executed {
            blocks,
            looping,
            external,
            recalled,
        } => {
            // 実際に実行した読み戻しだけを run の枠から引く。
            state.recalls = state
                .recalls
                .saturating_add(u32::try_from(recalled).unwrap_or(u32::MAX));
            (blocks, looping, external)
        }
    };
    // ツールの内側で起きた LLM 消費（サブエージェント委譲・#391）を親の会計へ積む。
    // steps は増やさない（親のループ回数の指標を保つ）。次のステップ境界の `Budget::check` が
    // 子の消費込みで判定するため、**トークン/コスト上限で確実に止まる**。
    if external.tokens > 0 || external.cost_usd_micros > 0 {
        state.spent.add_external(
            external.tokens,
            external.fresh_tokens,
            external.cost_usd_micros,
        );
    }
    let looping =
        crate::agent_repair::merge_invalid(&mut result_blocks, &call_info, invalid, detector, sink)
            .await?
            || looping;
    repairs.annotate(&mut result_blocks);
    crate::agent_observation::note_final_tool(
        state,
        opts.final_tool.as_deref(),
        &result_blocks,
        &call_info,
    );
    // 1 ステップの結果の総量を窓に収める（読み取り系の超過分は「未表示・呼び直せる」と返す）。
    if let Some(budget) = step_budget {
        let read_only: std::collections::HashSet<String> = call_info
            .iter()
            .filter(|c| c.3)
            .map(|c| c.0.clone())
            .collect();
        // 元に戻せる圧縮: 外した・削った結果は原本を保存し、参照に差し替える（[`crate::archive`]）。
        let before = opts
            .archive
            .is_some()
            .then(|| crate::agent_archive::snapshot(&result_blocks));
        crate::result_budget::cap_step_results(&mut result_blocks, &read_only, budget);
        if let (Some(archive), Some(before)) = (opts.archive.as_deref(), before) {
            crate::agent_archive::spill_step_results(
                archive,
                run.ctx,
                state,
                &mut result_blocks,
                &before,
                &call_info,
                budget,
            )
            .await;
        }
    }
    // 同じ呼び出しが同じ結果を返し続けていたら、変わっていないと添える（停滞・loop_detect.rs）。
    if opts.aids.repeat_notes {
        crate::agent_repair::note_repeats(&mut result_blocks, &call_info, &mut state.repeats);
    }
    // 残り予算を**観測として**添える（#407）。`BudgetWarning` は sink 専用でモデルに届かず、
    // エージェントは残量を知らないまま上限で切られていた（実測: 委譲 7 体中 6 体が Budget(Steps)）。
    // 通常の会話にも添える（#1176）。残量は**この呼び出しを履歴に入れた後の**予算で数える:
    // このステップで初めて作成系の道具を呼んだなら、次の生成からは広げた上限で回るので、
    // ステップの頭の（広げる前の）予算で「残り 1 手・畳め」と知らせない（D-204）。
    let observed = opts.step_budget(&state.messages);
    append_budget_observation(&mut result_blocks, &observed.budget, &state.spent);
    state.messages.push(LlmMessage {
        role: LlmRole::Tool,
        content: result_blocks,
    });

    if looping {
        sink.emit(AgentEvent::FailureRecovery {
            detail: "同一ツール呼び出しの失敗が反復したため安全停止しました".to_string(),
            action: RecoveryAction::StopLooping,
        })
        .await?;
        return Ok(StepOutcome::Stop(AgentStop::LoopDetected));
    }
    Ok(StepOutcome::Continue)
}

/// 提示するツール定義を組み立てる（自律版は `plan` メタツールを足す）。
fn build_tool_defs(tools: &[Arc<dyn Tool>], opts: &AgentOptions) -> Vec<ToolDef> {
    let mut defs: Vec<ToolDef> = tools
        .iter()
        .map(|t| ToolDef::new(t.name(), t.description(), t.input_schema()))
        .collect();
    if opts.profile.is_autonomous() && opts.offer_plan_tool {
        defs.push(ToolDef::new(
            PLAN_TOOL,
            "現在の計画（サブタスク列）を提示/改訂する。目標を数個のサブタスクに分解し、\
            進捗に応じて全置換で更新する（各要素に status: todo/doing/done/blocked）。\
            計画は UI に表示され進捗が追跡される。",
            plan::plan_tool_schema(),
        ));
    }
    if opts.profile.is_autonomous() && opts.archive.is_some() {
        defs.extend(crate::archive::recall_tool_defs());
    }
    defs
}

/// Langfuse 表示用に長文を切り詰める。
pub(crate) fn preview(s: &str) -> String {
    const MAX: usize = 2000;
    if s.len() <= MAX {
        return s.to_string();
    }
    let mut end = MAX;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// 会計の利用元（管理画面の利用元別集計・#553）。呼び出し側の上書き（ワークフローの agent.invoke）が
/// あればそれ、無ければミニアプリ経由はミニアプリ、チャット制約版はチャット、自律版はエージェントとして数える。
pub(crate) fn usage_source(
    opts: &AgentOptions,
    app_id: Option<uuid::Uuid>,
) -> llm_gateway::UsageSource {
    if let Some(source) = opts.usage_source {
        source
    } else if app_id.is_some() {
        llm_gateway::UsageSource::MiniApp
    } else if opts.profile.is_autonomous() {
        llm_gateway::UsageSource::Agent
    } else {
        llm_gateway::UsageSource::Chat
    }
}
