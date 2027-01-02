//! 予算超過でループを畳む直前の着地（ツールを外した 1 ターン・agent.rs から分割）。

use llm_gateway::{
    Block, GenerateRequest, GenerationRecord, LlmGateway, Message as LlmMessage, Role as LlmRole,
    StreamDelta, Usage,
};

use crate::agent::{map_llm_error, usage_source, RunContext};
use crate::agent_observation::demand_final_answer;
use crate::checkpoint::Checkpoint;
use crate::event::{
    await_unless_cancelled, next_unless_cancelled, AgentError, AgentEvent, EventSink, NextDelta,
};
use crate::profile::AgentOptions;

/// 予算超過でループを畳む直前に、**ツールを外した 1 ターン**だけ回して成果物を書かせる。
///
/// 残量を観測に載せる（`[予算]`）だけでは取りこぼす。実測では、着地指示を読んでいるはずの
/// 調査サブエージェントの 1/3 が最後までツールを呼び続け、**findings ゼロのまま上限で切られた**
/// ——トークンを使って何も返らない、純粋な損失になる。ここで機械的に保証する。
///
/// - **ツールを渡さない**ので、追加の取得は起こり得ない（上限を超えて調べ続けない）。
/// - コストは 1 生成ぶん。「それまでの仕事が丸ごと消える」方がはるかに高くつく。
///   トークン/コスト上限で切れた場合も同じ理由で書かせる（超過は 1 生成ぶんに留まる）。
/// - **キャンセル時は書かせない**（ユーザーが止めたのだから、そこで止める）。
/// - 添える先（ツール結果）が無い＝1 手も実行していないので、書かせる材料も無い。
///
/// 戻り値は**ユーザー停止で打ち切ったか**。呼び出し元はそれを予算超過ではなく停止として返す
/// （公開の `AgentOutcome.stop` やサブエージェントの監査に正しい理由を残す）。
pub(crate) async fn land_on_budget(
    gateway: &LlmGateway,
    run: &RunContext<'_>,
    opts: &AgentOptions,
    // このステップの 1 応答の出力上限（予算を広げていれば広げた値・D-204）。
    max_tokens: Option<u32>,
    state: &mut Checkpoint,
    sink: &mut dyn EventSink,
) -> Result<bool, AgentError> {
    if sink.is_cancelled() {
        return Ok(true);
    }
    if !demand_final_answer(&mut state.messages) {
        return Ok(false);
    }
    let step = state.spent.steps;
    // Langfuse の所要時間に使う（未指定だと 0 秒と表示される）。
    let started_at = chrono::Utc::now();

    let setup = gateway.stream(
        run.ctx,
        GenerateRequest {
            model: opts.model.clone(),
            system: opts.system.clone(),
            messages: state.messages.clone(),
            tools: Vec::new(), // ← 追加の取得を構造的に不可能にする
            effort: opts.effort,
            max_tokens,
            temperature: opts.temperature,
            session_id: opts.session_id.clone(),
            response_format: None,
        },
    );
    let Some(stream) = await_unless_cancelled(setup, sink).await else {
        return Ok(true);
    };
    let mut stream = stream.map_err(map_llm_error)?;

    let mut text_acc = String::new();
    let mut usage = Usage::default();
    let mut cancelled = false;
    loop {
        // 最終回答の生成中に止められたら、そこで打ち切る（#602）。
        let delta = match next_unless_cancelled(&mut stream, sink).await {
            NextDelta::Item(delta) => delta,
            NextDelta::End => break,
            NextDelta::Cancelled => {
                cancelled = true;
                break;
            }
        };
        match delta.map_err(map_llm_error)? {
            StreamDelta::TextDelta { text } => {
                text_acc.push_str(&text);
                sink.emit(AgentEvent::Text(text)).await?;
            }
            StreamDelta::ThinkingDelta { text } => sink.emit(AgentEvent::Thinking(text)).await?,
            StreamDelta::Done { usage: u, .. } => usage = u,
            _ => {}
        }
    }

    // 会計（DB・Langfuse）を待つ間も上流を握り続けないよう、先に手放す。
    drop(stream);
    // 会計は通常ステップと同じ扱い（実際に 1 回呼んでいるので、隠さず積む）。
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
                idempotency_key: format!("{}:{step}:land", run.idempotency_prefix),
                model: opts
                    .model
                    .clone()
                    .unwrap_or_else(|| gateway.default_model().to_string()),
                usage,
                trace_id: run.trace_id.clone(),
                input_preview: run.input_preview.clone(),
                output_preview: opts.output_preview(&text_acc),
                app_id: run.app_id,
                source: usage_source(opts, run.app_id),
                // step 0 がそのリクエストの最初の生成。
                first_in_trace: run.owns_trace && step == 0,
                started_at: Some(started_at),
            },
        )
        .await;
    // **ステップは進めない**（`add_external`）。`spent.steps` はループの回数であり予算の軸で、
    // 着地は予算を使い切った**外側**で起こる。ここで +1 すると `steps > max_steps` になり、
    // チェックポイントから再開したときに「最初から予算超過」の状態が復元される。
    // トークンとコストは実際に使ったぶんを隠さず積む。
    state.spent.add_external(
        usage.prompt_tokens.saturating_add(usage.completion_tokens),
        usage.completion_tokens,
        cost,
    );
    // 着地も 1 リクエストなので表示を追従させる（ツール定義は送っていない）。
    if !cancelled {
        sink.emit(AgentEvent::ContextUsage(
            crate::context_usage::ContextUsage::of_request(
                gateway,
                opts.model.as_deref(),
                max_tokens,
                opts.system.as_deref(),
                [],
                &state.messages,
                usage.prompt_tokens,
            ),
        ))
        .await?;
    }
    if !text_acc.is_empty() {
        state.messages.push(LlmMessage {
            role: LlmRole::Assistant,
            content: vec![Block::Text { text: text_acc }],
        });
    }
    Ok(cancelled)
}
