//! 要約係の LLM 呼び出し（自動の圧縮 [`crate::compaction`] と手動の圧縮
//! [`crate::compaction_manual`] で共有する）。

use llm_gateway::{GenerateRequest, LlmGateway, Message, Role, StreamDelta, Usage};

/// 要約 1 回の呼び出しの中身。
pub(crate) struct SummarizeCall<'a> {
    /// 要約に使う論理モデル（`None` はゲートウェイの既定）。
    pub model: Option<String>,
    pub session_id: Option<String>,
    /// 要約の依頼文（[`crate::compaction::summarizer_prompt`]）。
    pub prompt: &'a str,
    /// 1 回目の出力上限。
    pub max_tokens: u32,
    /// 有効窓（取り直しで出力上限を広げるときの天井に使う）。
    pub effective_window: usize,
}

/// 要約を生成する（本文・消費）。停止されたら `None`。
///
/// 思考するモデル（Qwen3.x 等）は、思考だけで出力上限を使い切って本文が空になることがある。
/// そのときだけ、上限を倍（有効窓の 1/3 まで）にして 1 度だけ取り直す。取り直しが失敗・停止
/// しても 1 回目の消費は返す（空の本文として・捨てると 1 回目の生成が無料になる）。
pub(crate) async fn summarize_with_retry(
    gateway: &LlmGateway,
    ctx: &authz::AuthContext,
    call: SummarizeCall<'_>,
    sink: &mut dyn crate::event::EventSink,
) -> Result<Option<(String, Usage)>, llm_gateway::LlmError> {
    let mut usage = Usage::default();
    let mut text = String::new();
    let mut budget = call.max_tokens;
    for attempt in 0..2 {
        let once = summarize_once(
            gateway,
            ctx,
            call.model.clone(),
            call.session_id.clone(),
            call.prompt,
            budget,
            sink,
        )
        .await;
        let (t, u, stop) = match once {
            Ok(Some(r)) => r,
            // 停止された: 1 回目なら何も置き換えずに戻る。2 回目なら 1 回目の消費だけ積む。
            Ok(None) if attempt == 0 => return Ok(None),
            Ok(None) => {
                text.clear();
                break;
            }
            Err(e) if attempt == 1 => {
                tracing::warn!(error = %e, "要約の取り直しに失敗（1 回目の消費は積む）");
                text.clear();
                break;
            }
            Err(e) => return Err(e),
        };
        usage = add_usage(usage, u);
        text = t;
        let exhausted = stop == llm_gateway::StopReason::MaxTokens && text.trim().len() < 40;
        if !exhausted || attempt == 1 {
            break;
        }
        budget = budget
            .saturating_mul(2)
            .min(u32::try_from(call.effective_window / 3).unwrap_or(u32::MAX));
    }
    Ok(Some((text, usage)))
}

/// 要約を 1 回生成する（本文・消費・停止理由）。停止されたら `None`（待っている間も停止を見張り、
/// 止まったらストリームを手放す・通常の生成と同じ #602）。
async fn summarize_once(
    gateway: &LlmGateway,
    ctx: &authz::AuthContext,
    model: Option<String>,
    session_id: Option<String>,
    prompt: &str,
    max_tokens: u32,
    sink: &mut dyn crate::event::EventSink,
) -> Result<Option<(String, Usage, llm_gateway::StopReason)>, llm_gateway::LlmError> {
    let connect = gateway.stream(
        ctx,
        GenerateRequest {
            model,
            system: Some(crate::compaction::SUMMARIZER_SYSTEM.to_string()),
            messages: vec![Message::text(Role::User, prompt.to_string())],
            tools: Vec::new(),
            effort: Some(llm_gateway::Effort::Low),
            max_tokens: Some(max_tokens),
            temperature: None,
            session_id,
            response_format: None,
        },
    );
    let Some(stream) = crate::event::await_unless_cancelled(connect, sink).await else {
        return Ok(None);
    };
    let mut stream = stream?;
    let mut text = String::new();
    let mut usage = Usage::default();
    let mut stop = llm_gateway::StopReason::EndTurn;
    loop {
        let delta = match crate::event::next_unless_cancelled(&mut stream, sink).await {
            crate::event::NextDelta::Item(d) => d,
            crate::event::NextDelta::End => break,
            crate::event::NextDelta::Cancelled => return Ok(None),
        };
        match delta? {
            StreamDelta::TextDelta { text: t } => text.push_str(&t),
            StreamDelta::Done {
                usage: u,
                stop_reason,
            } => {
                usage = u;
                stop = stop_reason;
            }
            _ => {}
        }
    }
    Ok(Some((text, usage, stop)))
}

/// 2 回分の消費を足す（会計は呼んだ回数ぶん積む）。
fn add_usage(a: Usage, b: Usage) -> Usage {
    Usage {
        prompt_tokens: a.prompt_tokens.saturating_add(b.prompt_tokens),
        completion_tokens: a.completion_tokens.saturating_add(b.completion_tokens),
        cache_read_tokens: a.cache_read_tokens.saturating_add(b.cache_read_tokens),
        cache_write_tokens: a.cache_write_tokens.saturating_add(b.cache_write_tokens),
    }
}
