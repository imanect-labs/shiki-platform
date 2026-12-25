//! 圧縮（[`crate::compaction`]）をループから実行する: LLM 呼び出し・会計・イベント・失敗時の後退。

use llm_gateway::{GenerationRecord, LlmGateway};

use crate::agent::RunContext;
use crate::checkpoint::Checkpoint;
use crate::event::{AgentError, AgentEvent, EventSink, RecoveryAction};
use crate::profile::AgentOptions;

/// 圧縮を試みる。置き換えたら（置き換え前, 後）の見積り（手元の見積りの単位）。要約の失敗
/// （LLM エラー・空・縮まない）はループを止めず `None` を返す（呼び出し側は剪定へ後退する）。
pub(crate) async fn try_compact(
    gateway: &LlmGateway,
    run: &RunContext<'_>,
    opts: &AgentOptions,
    state: &mut Checkpoint,
    sink: &mut dyn EventSink,
    budget: crate::compaction::CompactBudget,
) -> Result<Option<(usize, usize)>, AgentError> {
    if sink.is_cancelled() {
        return Ok(None);
    }
    let started_at = chrono::Utc::now();
    let outcome = crate::compaction::compact(
        gateway,
        run.ctx,
        opts,
        &state.messages,
        &state.plan,
        budget,
        sink,
    )
    .await;
    let mut compacted = match outcome {
        Ok(Some(c)) => c,
        Ok(None) => return Ok(None),
        Err(e) => {
            tracing::warn!(error = %e, "文脈の圧縮に失敗（剪定で続行）");
            return Ok(None);
        }
    };
    // 要約にも 1 生成ぶんを使っている。成否によらず隠さず積む（ステップは進めない）。
    let cost = gateway.estimate_cost_usd_micros(&compacted.model, compacted.usage);
    gateway
        .record_generation(
            run.ctx,
            &GenerationRecord {
                idempotency_key: format!(
                    "{}:{}:compact{}",
                    run.idempotency_prefix, state.spent.steps, state.compactions
                ),
                model: compacted.model.clone(),
                usage: compacted.usage,
                trace_id: run.trace_id.clone(),
                input_preview: run.input_preview.clone(),
                output_preview: String::new(),
                app_id: run.app_id,
                source: crate::agent::usage_source(opts, run.app_id),
                first_in_trace: false,
                started_at: Some(started_at),
            },
        )
        .await;
    state.spent.add_external(
        compacted
            .usage
            .prompt_tokens
            .saturating_add(compacted.usage.completion_tokens),
        compacted.usage.completion_tokens,
        cost,
    );
    state.compactions = state.compactions.saturating_add(1);
    if compacted.messages.is_empty() {
        tracing::warn!("文脈の圧縮で要約が得られなかった（剪定で続行）");
        return Ok(None);
    }
    // 要約に回した区間の原本を保存し、要約に索引を足す（元に戻せる圧縮・[`crate::archive`]）。
    if let Some(archive) = opts.archive.as_deref() {
        let split = compacted.split;
        let middle = state.messages[split.head_end..split.tail_start].to_vec();
        crate::agent_archive::archive_history(
            archive,
            run.ctx,
            state,
            &middle,
            &mut compacted.messages,
        )
        .await;
    }
    state.messages = compacted.messages;
    sink.emit(AgentEvent::FailureRecovery {
        detail: format!(
            "文脈の上限に近づいたため、古いやり取りを要約に置き換えました（推定 {} → {} トークン）",
            compacted.before_tokens, compacted.after_tokens
        ),
        action: RecoveryAction::Compacted,
    })
    .await?;
    Ok(Some((compacted.before_tokens, compacted.after_tokens)))
}

/// ステップの前に見る窓の状態（閾値・見積り・ツール定義の見積り）。
#[derive(Clone, Copy)]
pub(crate) struct WindowView<'a> {
    pub limits: &'a crate::context::ContextLimits,
    pub gauge: &'a crate::context::ContextGauge,
    /// 文脈に載るツール定義の見積り（遅延ロード分を含む・このステップ時点）。
    pub tool_est: usize,
}

impl<'a> WindowView<'a> {
    pub(crate) fn new(
        limits: &'a crate::context::ContextLimits,
        gauge: &'a crate::context::ContextGauge,
        tool_est: usize,
    ) -> Self {
        WindowView {
            limits,
            gauge,
            tool_est,
        }
    }
}

/// ループをまたぐ圧縮の状態。
pub(crate) struct CompactionState {
    /// system プロンプトの見積り（run 内で固定・トークナイザ比の分母に足す）。
    system_est: usize,
    /// 直近に圧縮したステップ（直後のステップは、非常閾値を超えない限り繰り返さない）。
    last_step: Option<usize>,
    /// 直近の圧縮が失敗した（soft の剪定を後ろ盾として戻す）。
    failing: bool,
    /// 続けて効かなかった圧縮の回数（置き換えなかった、または 1 割も縮まなかった）。
    /// 回数に応じて次の試行までの間隔を空け、[`MAX_INEFFECTIVE`] 回続いたらこの run では諦める。
    ineffective: u32,
    /// このステップ数に達するまで、効かなかった圧縮をやり直さない。
    retry_at: usize,
    /// 実トークン ÷ 手元の見積り（[`crate::context::ContextGauge::ratio`]・ステップごとに更新）。
    ratio: f64,
    /// 窓あふれのやり直しを済ませたか（生成まで進んだステップで戻す）。
    pub(crate) overflow_retried: bool,
    /// 引き上げた出力上限が窓を超えて拒否された（このステップは引き上げずにやり直す）。
    pub(crate) boost_refused: bool,
}

impl CompactionState {
    /// `system_est` = system プロンプトの見積り（[`crate::context::estimate_static_tokens`]）。
    pub(crate) fn new(system_est: usize) -> Self {
        CompactionState {
            system_est,
            last_step: None,
            failing: false,
            ineffective: 0,
            retry_at: 0,
            ratio: 1.0,
            overflow_retried: false,
            boost_refused: false,
        }
    }

    /// このステップに使う設定（出力上限で呼び出しが切れた直後だけ上限を引き上げる・
    /// [`crate::agent_observation::boosted_options`]）。引き上げないなら `None`。
    pub(crate) fn step_options(
        &self,
        opts: &AgentOptions,
        messages: &[llm_gateway::Message],
        view: WindowView<'_>,
    ) -> Option<AgentOptions> {
        if self.boost_refused {
            return None;
        }
        crate::agent_observation::boosted_options(opts, messages, view.limits, view.gauge)
    }

    /// 生成まで進んだステップの後に、やり直しの印を戻す。
    pub(crate) fn step_done(&mut self) {
        self.overflow_retried = false;
        self.boost_refused = false;
    }

    /// 実トークンで決めた量（1 ステップの結果の上限）を、手元の見積りの単位へ直す。
    #[must_use]
    pub(crate) fn to_estimate(&self, real: Option<usize>) -> Option<usize> {
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )] // トークン数の換算（正の小さな値）。
        real.map(|r| (r as f64 / self.ratio) as usize)
    }
}

/// 続けて効かなかった圧縮がこの回数に達したら、その run では圧縮をやめて剪定に任せる。
///
/// 先頭の依頼そのものが大きい・要約モデルがエラーを返し続ける、といった run では、何度要約しても
/// soft を下回らない。間隔を空けずに試すと、毎ステップ依頼全体を含む要約の LLM 呼び出しが
/// 本生成の前に走り、費用と遅延がほぼ倍になる。
const MAX_INEFFECTIVE: u32 = 3;

/// ステップの前の文脈管理（自律版）: 窓を知っていて見積りが soft を超えていれば要約で置き換え、
/// 残りを剪定する。
///
/// 圧縮を使う run では、soft の畳み込みは圧縮が受け持つ（非常閾値だけ畳む）。直近の圧縮が
/// 失敗していれば、従来どおり soft でも畳む。圧縮の直後のステップは、非常閾値を超えない限り
/// 繰り返さない（尻尾そのものが大きいときに毎ステップ要約しない・要約の費用を抑える）。
pub(crate) async fn before_step(
    gateway: &LlmGateway,
    run: &RunContext<'_>,
    opts: &AgentOptions,
    state: &mut Checkpoint,
    sink: &mut dyn EventSink,
    view: WindowView<'_>,
    cs: &mut CompactionState,
) -> Result<(), AgentError> {
    let (limits, gauge) = (view.limits, view.gauge);
    cs.ratio = gauge.ratio(&state.messages, cs.system_est + view.tool_est);
    if let Some(w) = limits.window.filter(|_| opts.compaction.enabled) {
        let steps = state.spent.steps;
        let cooled = cs.last_step.is_none_or(|s| steps >= s + 2);
        let tokens = gauge.tokens(&state.messages);
        // 冷却中でも非常閾値を超えるなら要約する。待つと、この後の剪定が未要約の結果を畳む
        // （要約が大きい・1 ステップの結果が多いと、圧縮の直後のステップで超える）。
        // ただし置き換えに失敗した後は、間隔（2・4・8 ステップ）を空けるまでやり直さない。
        let allowed = cs.ineffective < MAX_INEFFECTIVE && steps >= cs.retry_at;
        if allowed && tokens > w.soft && (cooled || tokens > w.hard) {
            let budget = crate::compaction::CompactBudget {
                effective_window: w.effective,
                keep_permille: opts.compaction.keep_recent_permille,
                scale: cs.ratio,
            };
            let replaced = try_compact(gateway, run, opts, state, sink, budget).await?;
            if replaced.is_some() {
                cs.last_step = Some(steps);
            }
            cs.failing = replaced.is_none();
            // 効いた = 置き換えて 1 割以上縮んだ。比べるのは圧縮が返す手元の見積り同士（置き換え
            // 直後の補正済みの値は、古い実測の補正に引きずられて当てにならない）。
            // 間隔を空けるのは置き換えに失敗したときだけ（置き換えたが縮みが小さいときは数えるだけ。
            // 待つと、次に hard を超えたときに未要約の結果が剪定で畳まれる）。
            match replaced {
                Some((before, after)) if after.saturating_mul(10) <= before.saturating_mul(9) => {
                    cs.ineffective = 0;
                }
                Some(_) => cs.ineffective = cs.ineffective.saturating_add(1),
                None => {
                    cs.ineffective = cs.ineffective.saturating_add(1);
                    cs.retry_at = steps + (2usize << cs.ineffective.min(3).saturating_sub(1));
                }
            }
        }
        // 圧縮を諦めた run は、従来どおり soft でも畳む（窓を守る後ろ盾）。
        if cs.ineffective >= MAX_INEFFECTIVE {
            cs.failing = true;
        }
    }
    limits.apply_with(
        &mut state.messages,
        gauge,
        !opts.compaction.enabled || cs.failing,
    );
    Ok(())
}

/// 窓あふれで拒否された直後の立て直し: 圧縮（できなければ非常の剪定）。やり直せる形にできたか。
/// やり直しは 1 度だけ（`cs.overflow_retried` を立てる。生成まで進んだら [`CompactionState::step_done`] で戻す）。
///
/// 拒否は応答の前に起きるので、履歴にはそのステップの痕跡が無い（やり直して安全）。窓を
/// 知らないモデルでは、今の見積りの 3/4 を窓とみなして要約する。
pub(crate) async fn recover_overflow(
    gateway: &LlmGateway,
    run: &RunContext<'_>,
    opts: &AgentOptions,
    state: &mut Checkpoint,
    sink: &mut dyn EventSink,
    view: WindowView<'_>,
    cs: &mut CompactionState,
) -> Result<bool, AgentError> {
    cs.overflow_retried = true;
    let (limits, gauge) = (view.limits, view.gauge);
    let scale = gauge.ratio(&state.messages, cs.system_est + view.tool_est);
    let effective = limits
        .window
        .map_or_else(|| gauge.tokens(&state.messages) * 3 / 4, |w| w.effective);
    let compacted = opts.compaction.enabled
        && try_compact(
            gateway,
            run,
            opts,
            state,
            sink,
            // 窓あふれの直後は、逐語で残す直近を小さくする（有効窓の 10%）。
            crate::compaction::CompactBudget {
                effective_window: effective,
                keep_permille: 100,
                scale,
            },
        )
        .await?
        .is_some();
    if compacted {
        cs.last_step = Some(state.spent.steps);
    }
    let folded = crate::context::emergency_fold(&mut state.messages);
    Ok(compacted || folded)
}

/// プロバイダの「窓を超えた」拒否か（vLLM・OpenAI・Anthropic・Gemini の文言）。
pub(crate) fn is_context_overflow(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    [
        "maximum context length",
        "context_length_exceeded",
        "context length",
        "context window",
        "prompt is too long",
        "input is too long",
        "too many tokens",
        "exceeds the context",
        "input token count",
    ]
    .iter()
    .any(|p| m.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_provider_overflow_messages() {
        assert!(is_context_overflow(
            "openai 400 Bad Request: This model's maximum context length is 32768 tokens. However, you requested 33000 tokens"
        ));
        assert!(is_context_overflow(
            "anthropic 400: prompt is too long: 210000 tokens > 200000 maximum"
        ));
        assert!(is_context_overflow("code: context_length_exceeded"));
        assert!(!is_context_overflow("openai 401 Unauthorized"));
        assert!(!is_context_overflow("rate limited"));
    }
}
