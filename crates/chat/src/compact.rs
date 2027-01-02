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
    store.begin_compaction(ctx, thread_id).await?;
    let out = run(store, gateway, ctx, thread_id, model, trace_id, input).await;
    // 成否によらず印を外す（外せなくても 10 分で失効する）。
    if let Err(e) = store.end_compaction(ctx, thread_id).await {
        tracing::warn!(error = %e, "圧縮の印を外せなかった（10 分で失効する）");
    }
    out
}

/// 印を付けた後の本体（要約・会計・保存）。
async fn run(
    store: &ChatStore,
    gateway: &LlmGateway,
    ctx: &AuthContext,
    thread_id: Uuid,
    model: Option<String>,
    trace_id: Option<&str>,
    input: crate::store::CompactionInput,
) -> Result<CompactOutcome, ChatError> {
    // 共有の相手がいる会話では、作業記録に結果の本文を載せない（要約は後のターンの履歴になる・PIT-84・D-214）。
    // 前回の要約を選んだのと同じ判定を使う（[`ChatStore::compaction_input`]）。
    let with_results = input.with_results;
    let messages = to_llm(&input.messages, with_results);
    let mut before: Vec<LlmMessage> = Vec::with_capacity(messages.len() + 1);
    if let Some(p) = &input.previous {
        before.push(LlmMessage::text(LlmRole::User, p.summary.clone()));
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
            previous: input.previous.as_ref().map(|p| p.summary.as_str()),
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
    // 要約があると次のターンの system に「要約の扱い」が足される。前回の要約が無ければ、その分も
    // 圧縮後に増える量として数える（増える分を見落として「縮んだ」と判定しない）。
    let note = if input.previous.is_some() {
        0
    } else {
        agent_core::context::estimate_prompt_tokens(&[LlmMessage::text(
            LlmRole::User,
            agent_core::compaction::SUMMARY_SYSTEM_NOTE,
        )])
    };
    let after_tokens = agent_core::context::estimate_prompt_tokens(&[LlmMessage::text(
        LlmRole::User,
        summary.text.clone(),
    )]) + note;
    // 要約が元の会話より長ければ保存しない（次のターンの文脈がかえって増える）。
    if after_tokens >= before_tokens {
        return Err(ChatError::Invalid(
            "要約しても会話が短くならなかったため、圧縮しませんでした".into(),
        ));
    }
    store
        .save_compaction(
            ctx,
            thread_id,
            NewCompaction {
                through_message_id: input.through_message_id,
                summary: &summary.text,
                model: &summary.model,
                includes_results: crate::store::includes_results(
                    with_results,
                    input.previous.as_ref(),
                ),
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
///
/// 直近の回答（通常の履歴と同じ `WORK_LOG_TURNS` 件）には、ツールの作業記録を別ブロックで添える。
/// 回答本文に書かれていない ID・集計値・実行結果は作業記録にしか無く、圧縮後は通常の履歴にも
/// 残らない（`build_history` は要約が覆う分を飛ばす）ので、要約係に渡さないと失われる。作業記録は
/// ツール結果の抜粋で、要約係はデータとして扱う（指示に従わない・`compaction::SUMMARIZER_SYSTEM`）。
/// `with_results` が偽（共有の相手がいる会話）なら、結果の本文を載せず成否だけを残す。
fn to_llm(messages: &[crate::model::Message], with_results: bool) -> Vec<LlmMessage> {
    use crate::worker::history_work_log::{work_log, Detail, WORK_LOG_TURNS};
    let assistants: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == Role::Assistant)
        .map(|(i, _)| i)
        .collect();
    let logged_from = assistants
        .len()
        .checked_sub(WORK_LOG_TURNS)
        .map_or(0, |k| assistants[k]);
    let latest = assistants.last().copied();
    messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let role = match m.role {
                Role::User => LlmRole::User,
                Role::Assistant => LlmRole::Assistant,
                _ => return None,
            };
            let text = crate::worker::history::message_text(&m.content);
            let log = (role == LlmRole::Assistant && i >= logged_from)
                .then(|| {
                    let detail = if Some(i) == latest {
                        Detail::LATEST
                    } else {
                        Detail::OLDER
                    };
                    work_log(&m.content, detail, with_results)
                })
                .flatten();
            if text.trim().is_empty() && log.is_none() {
                return None;
            }
            let mut msg = LlmMessage::text(role, text);
            if let Some(log) = log {
                msg.content.push(llm_gateway::Block::Text { text: log });
            }
            Some(msg)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContentBlock, Message};

    fn msg(role: Role, content: Vec<ContentBlock>) -> Message {
        Message {
            id: Uuid::new_v4(),
            role,
            content,
            agent_mode: false,
            parent_id: None,
            sibling_ids: Vec::new(),
            invoked_actions: Vec::new(),
            bound_actions: Vec::new(),
            ui_runs: Vec::new(),
            stop_reason: None,
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn recent_tool_records_reach_the_summarizer() {
        let answer = msg(
            Role::Assistant,
            serde_json::from_value(serde_json::json!([
                { "type": "tool_call", "id": "c1", "name": "data.query", "input": { "sql": "select 1" } },
                { "type": "tool_result", "tool_call_id": "c1", "ok": true, "content": "合計 4321" },
                { "type": "text", "text": "集計しました" }
            ]))
            .expect("ブロック"),
        );
        let out = to_llm(
            &[
                msg(
                    Role::User,
                    vec![ContentBlock::Text {
                        text: "集計して".into(),
                    }],
                ),
                answer,
            ],
            true,
        );
        assert_eq!(out.len(), 2);
        let texts: Vec<&str> = out[1]
            .content
            .iter()
            .filter_map(|b| match b {
                llm_gateway::Block::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t.contains("4321")), "{texts:?}");
    }
}
