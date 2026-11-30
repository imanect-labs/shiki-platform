//! 会話の手動の圧縮（コンパクション）を実行する。
//!
//! コンテキスト画面のボタン（`POST /threads/{id}/compact`）から呼ぶ。表示中の枝の会話（前回の
//! 要約より後）を agent-core の要約係（[`agent_core::compaction_manual`]・自動の圧縮と同じ
//! 見出し・無害化）で要約 1 本にし、`thread_compaction` に残す。次のターンからの履歴は
//! 「要約＋その後のメッセージ」になる（ワーカーの `build_history`）。画面のメッセージは消さない。
//!
//! - 要約は llm-gateway を通る（許可モデル・利用制限・会計がそのまま効く・主体は操作した本人）。
//! - 編集権限が要り、生成中は拒否する（[`ChatStore::compaction_input`]）。

use authz::AuthContext;
use llm_gateway::{GenerationRecord, LlmGateway, Message as LlmMessage, Role as LlmRole};
use uuid::Uuid;

use crate::error::ChatError;
use crate::model::Role;
use crate::store::{ChatStore, NewCompaction};

/// 圧縮の結果（画面に出す見積り・手元の概算）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactOutcome {
    /// 圧縮前の会話の見積り（トークン）。
    pub before_tokens: usize,
    /// 要約の見積り（トークン）。
    pub after_tokens: usize,
}

/// 会話を圧縮する。`model` は要約に使う論理モデル（`None` はゲートウェイの既定）。
pub async fn compact_thread(
    store: &ChatStore,
    gateway: &LlmGateway,
    ctx: &AuthContext,
    thread_id: Uuid,
    model: Option<String>,
    trace_id: Option<&str>,
) -> Result<CompactOutcome, ChatError> {
    let input = store.compaction_input(ctx, thread_id, trace_id).await?;
    let messages = to_llm(&input.messages);
    let mut before: Vec<LlmMessage> = Vec::with_capacity(messages.len() + 1);
    if let Some(p) = &input.previous {
        before.push(LlmMessage::text(LlmRole::User, p.clone()));
    }
    before.extend(messages.iter().cloned());
    let before_tokens = agent_core::context::estimate_prompt_tokens(&before);
    let started = chrono::Utc::now();
    let summary = agent_core::compaction_manual::summarize_conversation(
        gateway,
        ctx,
        agent_core::compaction_manual::ConversationSummaryRequest {
            model,
            session_id: Some(thread_id.to_string()),
            previous: input.previous.as_deref(),
            messages: &messages,
            max_summary_tokens: agent_core::compaction_manual::DEFAULT_MAX_SUMMARY_TOKENS,
        },
    )
    .await
    .map_err(ChatError::from_llm)?
    .ok_or_else(|| ChatError::Invalid("圧縮できるやり取りがまだありません".into()))?;
    // 要約にも生成 1 回ぶんを使っている。成否によらず積む（隠さない）。
    gateway
        .record_generation(
            ctx,
            &GenerationRecord {
                idempotency_key: format!("compact:{thread_id}:{}", Uuid::new_v4()),
                model: summary.model.clone(),
                usage: summary.usage,
                trace_id: trace_id.map(str::to_string),
                input_preview: String::new(),
                output_preview: String::new(),
                app_id: None,
                source: llm_gateway::UsageSource::Chat,
                first_in_trace: true,
                started_at: Some(started),
            },
        )
        .await;
    if summary.text.is_empty() {
        return Err(ChatError::Unavailable(
            "要約を作れませんでした。しばらくしてからもう一度お試しください".into(),
        ));
    }
    let after_tokens = agent_core::context::estimate_prompt_tokens(&[LlmMessage::text(
        LlmRole::User,
        summary.text.clone(),
    )]);
    store
        .save_compaction(
            ctx,
            thread_id,
            NewCompaction {
                through_message_id: input.through_message_id,
                summary: &summary.text,
                model: &summary.model,
            },
            trace_id,
        )
        .await?;
    Ok(CompactOutcome {
        before_tokens,
        after_tokens,
    })
}

/// 会話を要約係に渡す形（利用者・回答の本文と添付名）にする。
fn to_llm(messages: &[crate::model::Message]) -> Vec<LlmMessage> {
    messages
        .iter()
        .filter_map(|m| {
            let role = match m.role {
                Role::User => LlmRole::User,
                Role::Assistant => LlmRole::Assistant,
                _ => return None,
            };
            let text = crate::worker::history::message_text(&m.content);
            (!text.trim().is_empty()).then(|| LlmMessage::text(role, text))
        })
        .collect()
}
