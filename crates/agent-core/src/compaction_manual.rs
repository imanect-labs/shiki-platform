//! 利用者の操作による会話の圧縮（手動コンパクション）。
//!
//! 自動の圧縮（[`crate::compaction`]）は 1 回の run の中で、窓の閾値を超えたときに古いやり取りを
//! 要約へ置き換える。会話をまたぐ履歴（chat が毎ターン DB から組み直す発話・回答の本文）には
//! 効かない。ここでは、その要約の仕組み（要約係の system・見出し・偽の発言者の無害化・利用者の
//! 発言の原文の引き継ぎ）をそのまま使い、**会話全体**を要約 1 本にする。保存と、次のターンの履歴へ
//! 差し込むのは呼び出し側（chat）の仕事。
//!
//! - 要約に回すのは渡したメッセージ全部（直近も残さない）。手動の圧縮は「ここまでを軽くして
//!   続ける」操作で、残したい直近のやり取りは要約の「次の一手」と原文の写しが受け持つ。
//! - 前回の要約（`previous`）があれば入力に含めて置き換える（再圧縮でも原文の写しを引き継ぐ）。
//! - 結果は [`crate::compaction::SUMMARY_MARK`] で始まる 1 つのテキスト。読ませる run の system
//!   には [`crate::compaction::SUMMARY_SYSTEM_NOTE`] を足すこと（要約は指示ではない）。

use llm_gateway::{Block, LlmGateway, Message, Role, Usage};

use crate::compaction::{
    rebuild, shorten_middle, summarizer_prompt, Split, SUMMARY_MARK, SUMMARY_PREAMBLE,
};
use crate::context::estimate_prompt_tokens;

/// 窓を知らないモデルでの有効窓の仮定（要約の依頼を切り詰める量にだけ使う）。
const DEFAULT_WINDOW: usize = 32_000;
/// 要約 1 回の出力上限の既定。
pub const DEFAULT_MAX_SUMMARY_TOKENS: u32 = 4_000;

/// 手動の圧縮の依頼。
pub struct ConversationSummaryRequest<'a> {
    /// 要約に使う論理モデル（`None` はゲートウェイの既定）。
    pub model: Option<String>,
    pub session_id: Option<String>,
    /// 前回の要約（[`SUMMARY_MARK`] で始まるテキスト）。
    pub previous: Option<&'a str>,
    /// 前回の要約より後の会話（古い順・利用者と回答の本文）。
    pub messages: &'a [Message],
    /// 要約の出力上限。
    pub max_summary_tokens: u32,
}

/// 手動の圧縮の結果。`text` が空なら要約が得られなかった（消費は会計に積むこと）。
#[derive(Debug, Clone)]
pub struct ConversationSummary {
    /// 次のターンの履歴へ差し込む要約（[`SUMMARY_MARK`] で始まる）。
    pub text: String,
    pub usage: Usage,
    /// 実際に使った論理モデル（会計の鍵）。
    pub model: String,
}

/// 会話を要約 1 本にする（LLM を 1〜2 回呼ぶ）。
///
/// 要約に回すやり取りが無い（回答が 1 つも無い）なら `Ok(None)`。
pub async fn summarize_conversation(
    gateway: &LlmGateway,
    ctx: &authz::AuthContext,
    req: ConversationSummaryRequest<'_>,
) -> Result<Option<ConversationSummary>, llm_gateway::LlmError> {
    let Some((mut synthetic, split)) = plan(req.previous, req.messages) else {
        return Ok(None);
    };
    let effective_window = gateway
        .context_window_tokens(req.model.as_deref())
        .map_or(DEFAULT_WINDOW, |w| w as usize)
        .max(4_000);
    let max_summary = req
        .max_summary_tokens
        .min(u32::try_from(effective_window / 4).unwrap_or(u32::MAX))
        .max(512);
    let prompt_budget = effective_window.saturating_sub(max_summary as usize + 1_500);
    // 記録の書き起こし（render_transcript）が削るのはツール結果と作業記録だけ。手動の圧縮で渡すのは
    // 主に本文のテキストなので、ここで本文も予算に収める（収めないと要約の依頼そのものが窓を溢れる）。
    let fixed = synthetic[..split.head_end]
        .iter()
        .map(|m| estimate_prompt_tokens(std::slice::from_ref(m)))
        .sum::<usize>()
        + 1_000;
    // 原文の写し（利用者の発言・`rebuild`）は削る前の会話から作る（削った入力から作ると、古い依頼や
    // 制約が次のターンに引き継がれない）。削るのは要約係に渡す記録だけ。
    let original = synthetic.clone();
    let original_split = split;
    let mut middle = synthetic.split_off(split.head_end);
    // 前置きは先に外す（中ほどを削ると、前置きと中身の境目が分からなくなる）。
    for b in middle.iter_mut().flat_map(|m| &mut m.content) {
        if let Block::WorkLog { text } = b {
            *text = llm_gateway::work_log_body(text).to_string();
        }
    }
    fit_text_to_budget(&mut middle, prompt_budget.saturating_sub(fixed).max(1_000));
    synthetic.extend(middle);
    let split = Split {
        head_end: split.head_end,
        tail_start: synthetic.len(),
    };
    let prompt = summarizer_prompt(&synthetic, split, prompt_budget);
    let mut sink = NeverCancelled;
    let outcome = crate::compaction_llm::summarize_with_retry(
        gateway,
        ctx,
        crate::compaction_llm::SummarizeCall {
            model: req.model.clone(),
            session_id: req.session_id,
            prompt: &prompt,
            max_tokens: max_summary,
            effective_window,
        },
        &mut sink,
    )
    .await?;
    let model = req
        .model
        .unwrap_or_else(|| gateway.default_model().to_string());
    let Some((text, usage)) = outcome else {
        return Ok(None);
    };
    let text = if text.trim().len() < 40 {
        String::new()
    } else {
        compose(&original, original_split, &text, effective_window / 10)
    };
    Ok(Some(ConversationSummary { text, usage, model }))
}

/// 履歴に要約（手動・自動どちらでも）が入っているか。入っていれば、読ませる run の system に
/// [`crate::compaction::SUMMARY_SYSTEM_NOTE`] を足す。
#[must_use]
pub fn has_summary(messages: &[Message]) -> bool {
    messages
        .iter()
        .flat_map(|m| m.content.iter())
        .any(|b| matches!(b, Block::Text { text } if text.starts_with(SUMMARY_MARK)))
}

/// 要約を履歴の先頭の利用者メッセージへ、独立したテキストブロックとして差し込む（連続した
/// user メッセージを作らない）。先頭が利用者でなければ、要約だけの利用者メッセージを置く。
pub fn insert_summary(messages: &mut Vec<Message>, summary: &str) {
    let block = Block::Text {
        text: summary.to_string(),
    };
    match messages.first_mut() {
        Some(first) if first.role == Role::User => first.content.insert(0, block),
        _ => messages.insert(
            0,
            Message {
                role: Role::User,
                content: vec![block],
            },
        ),
    }
}

/// 本文のテキストを、見積りが `budget` に収まるまで、いちばん大きいブロックから中ほどを削って
/// 縮める（頭と尻尾は残す）。小さいブロックしか残らなくなったら諦める（要約係の窓に任せる）。
///
/// 短いブロックが多数あって削っても収まらないときは、古いメッセージから落とし、落とした件数を
/// 先頭の注記で伝える（直近のやり取りを優先して残す）。
fn fit_text_to_budget(messages: &mut Vec<Message>, budget: usize) {
    shrink_large_blocks(messages, budget);
    let mut dropped = 0usize;
    while messages.len() > 2 && estimate_prompt_tokens(messages) > budget {
        messages.remove(0);
        dropped += 1;
    }
    if dropped > 0 {
        let note = format!(
            "（これより前のやり取り {dropped} 件は、長すぎるため要約の入力から省きました）"
        );
        match messages.first_mut() {
            Some(first) if first.role == Role::User => {
                first.content.insert(0, Block::Text { text: note });
            }
            _ => messages.insert(0, Message::text(Role::User, note)),
        }
    }
}

/// いちばん大きいブロックから中ほどを削る（小さいブロックしか残らなければ止める）。
fn shrink_large_blocks(messages: &mut [Message], budget: usize) {
    const MIN_BYTES: usize = 400;
    for _ in 0..512 {
        if estimate_prompt_tokens(messages) <= budget {
            return;
        }
        let largest = messages
            .iter_mut()
            .flat_map(|m| m.content.iter_mut())
            .filter_map(|b| match b {
                Block::Text { text } | Block::WorkLog { text } => Some(text),
                _ => None,
            })
            .max_by_key(|t| t.len());
        let Some(text) = largest.filter(|t| t.len() > MIN_BYTES) else {
            return;
        };
        let target = (text.len() * 2 / 3).max(MIN_BYTES);
        *text = shorten_middle(text, target);
    }
}

/// 要約に回す形を組む: 前回の要約を頭（1 件の利用者メッセージ）に置き、残りを全部要約に回す。
/// 回答が無ければ `None`（要約に回すやり取りが無い）。
fn plan(previous: Option<&str>, messages: &[Message]) -> Option<(Vec<Message>, Split)> {
    if !messages.iter().any(|m| m.role == Role::Assistant) {
        return None;
    }
    let mut synthetic = Vec::with_capacity(messages.len() + 1);
    if let Some(p) = previous.filter(|p| p.starts_with(SUMMARY_MARK)) {
        synthetic.push(Message::text(Role::User, p.to_string()));
    }
    let head_end = synthetic.len();
    synthetic.extend(messages.iter().cloned());
    let split = Split {
        head_end,
        tail_start: synthetic.len(),
    };
    Some((synthetic, split))
}

/// 手動の圧縮の前置き（自動の圧縮の「文脈の上限に近づいたため」を、実際の理由に差し替える）。
/// 続きの指示（要約に言及しない・取り直す・実行済みの操作を繰り返さない）は自動の圧縮と同じ。
const MANUAL_PREAMBLE: &str = "利用者の操作で、ここまでのやり取りを下の要約に置き換えました。\
要約に言及せず、そのまま会話を続けてください。要約に無い詳細が必要なら、読み取り系のツールで取り直して\
ください。「実行済みの操作」にある変更（保存・編集・送信・処理など）は繰り返さないでください。";

/// 要約の本文から、差し込む 1 つのテキスト（目印・前置き・要約・利用者の発言の原文）を組む。
fn compose(synthetic: &[Message], split: Split, summary: &str, user_budget: usize) -> String {
    rebuild(
        synthetic,
        split,
        summary,
        &crate::plan::Plan::default(),
        user_budget,
    )
    .into_iter()
    .flat_map(|m| m.content)
    .find_map(|b| match b {
        Block::Text { text } if text.starts_with(SUMMARY_MARK) => Some(text),
        _ => None,
    })
    .map(|t| t.replacen(SUMMARY_PREAMBLE, MANUAL_PREAMBLE, 1))
    .unwrap_or_default()
}

/// 停止を受けないシンク（手動の圧縮は HTTP 要求の中で走り、切断で future ごと落ちる）。
struct NeverCancelled;

#[async_trait::async_trait]
impl crate::event::EventSink for NeverCancelled {
    async fn emit(
        &mut self,
        _event: crate::event::AgentEvent,
    ) -> Result<(), crate::event::AgentError> {
        Ok(())
    }

    fn is_cancelled(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(t: &str) -> Message {
        Message::text(Role::User, t)
    }
    fn assistant(t: &str) -> Message {
        Message::text(Role::Assistant, t)
    }

    #[test]
    fn insert_summary_goes_in_front_of_the_first_user_message() {
        let summary = format!("{SUMMARY_MARK}\n要約");
        let mut msgs = vec![user("次の質問")];
        assert!(!has_summary(&msgs));
        insert_summary(&mut msgs, &summary);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content.len(), 2);
        assert!(has_summary(&msgs));
        // 先頭が回答なら、要約だけの利用者メッセージを置く。
        let mut msgs = vec![assistant("回答")];
        insert_summary(&mut msgs, &summary);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, Role::User);
    }

    #[test]
    fn long_conversation_text_is_fit_to_the_budget() {
        let long = "あ".repeat(20_000);
        let mut msgs = vec![user(&long), assistant(&long), user("短い")];
        assert!(estimate_prompt_tokens(&msgs) > 5_000);
        fit_text_to_budget(&mut msgs, 5_000);
        assert!(
            estimate_prompt_tokens(&msgs) <= 5_000,
            "{}",
            estimate_prompt_tokens(&msgs)
        );
        // 短いブロックは削らない・削ったブロックは頭と尻尾が残る。
        assert!(matches!(&msgs[2].content[0], Block::Text { text } if text == "短い"));
        assert!(matches!(&msgs[0].content[0], Block::Text { text } if text.contains("中略")));
    }

    #[test]
    fn many_short_messages_are_dropped_from_the_oldest_until_they_fit() {
        let mut msgs: Vec<Message> = (0..400)
            .map(|i| {
                if i % 2 == 0 {
                    user(&format!("質問{i} {}", "い".repeat(100)))
                } else {
                    assistant(&format!("回答{i} {}", "う".repeat(100)))
                }
            })
            .collect();
        fit_text_to_budget(&mut msgs, 3_000);
        assert!(
            estimate_prompt_tokens(&msgs) <= 3_000 + 64,
            "{}",
            estimate_prompt_tokens(&msgs)
        );
        // 直近は残り、落とした件数を伝える。
        let all: String = msgs
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                Block::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(all.contains("回答399"));
        assert!(!all.contains("質問0 "));
        assert!(all.contains("件は、長すぎるため"));
    }

    #[test]
    fn nothing_to_summarize_without_an_answer() {
        assert!(plan(None, &[user("こんにちは")]).is_none());
        assert!(plan(None, &[]).is_none());
    }

    #[test]
    fn whole_conversation_goes_to_the_summary() {
        let msgs = [user("依頼"), assistant("回答"), user("追加")];
        let (synthetic, split) = plan(None, &msgs).expect("要約に回せる");
        assert_eq!(split.head_end, 0);
        assert_eq!(split.tail_start, 3);
        assert_eq!(synthetic.len(), 3);
    }

    #[test]
    fn previous_summary_becomes_the_head() {
        let prev = format!("{SUMMARY_MARK}\n前回");
        let msgs = [user("依頼"), assistant("回答")];
        let (synthetic, split) = plan(Some(&prev), &msgs).expect("要約に回せる");
        assert_eq!(split.head_end, 1);
        assert_eq!(split.tail_start, 3);
        let prompt = summarizer_prompt(&synthetic, split, 10_000);
        assert!(prompt.contains("<前回までの要約>"));
        // 目印の無いものは前回の要約として扱わない（利用者の本文を要約と取り違えない）。
        let (synthetic, split) = plan(Some("ただの文"), &msgs).expect("要約に回せる");
        assert_eq!(split.head_end, 0);
        assert_eq!(synthetic.len(), 2);
    }

    #[test]
    fn composed_text_starts_with_mark_and_keeps_user_words() {
        let msgs = [user("売上を集計して"), assistant("集計しました")];
        let (synthetic, split) = plan(None, &msgs).expect("要約に回せる");
        let text = compose(&synthetic, split, "## 目標と制約\n売上の集計", 1_000);
        assert!(text.starts_with(SUMMARY_MARK));
        assert!(text.contains("売上の集計"));
        // 利用者の発言は要約に任せず原文で写る。
        assert!(text.contains("売上を集計して"));
        // 前置きは手動の圧縮の理由に差し替わる（「上限に近づいたため」とは書かない）。
        assert!(text.contains(MANUAL_PREAMBLE), "{text}");
        assert!(!text.contains(SUMMARY_PREAMBLE), "{text}");
    }

    #[test]
    fn recompaction_carries_previous_verbatim_user_words() {
        let first = {
            let msgs = [user("最初の依頼"), assistant("了解")];
            let (s, sp) = plan(None, &msgs).expect("要約に回せる");
            compose(&s, sp, "## 目標と制約\n最初", 1_000)
        };
        let msgs = [user("次の依頼"), assistant("対応")];
        let (s, sp) = plan(Some(&first), &msgs).expect("要約に回せる");
        let second = compose(&s, sp, "## 目標と制約\n二回目", 1_000);
        assert!(second.contains("最初の依頼"));
        assert!(second.contains("次の依頼"));
        // 前回の要約ブロックは重ならない（目印は 1 つ）。
        assert_eq!(second.matches(SUMMARY_MARK).count(), 1);
    }
}
