//! 自律版の作業の作法と、最後の操作・未完了の計画の確かめ（小さいモデル向け・agent_observation.rs から分割）。

use llm_gateway::{Block, Message as LlmMessage};

/// 自律版の作業の作法（小さいモデル向け・docs/agent/small-model-harness.md）。
///
/// 実測で見えた崩れに対応する: 呼び出しを予告だけして終える、古い結果が畳まれ・要約されて
/// 値を失う、数十個の数値を暗算でまとめて誤る、日付の差を数え違える、変わらない呼び出しを
/// 繰り返す、確かめずに完了と言う。
pub(crate) const DISCIPLINE_PROMPT: &str = "\n\n## 作業の作法\n\
- ツールを使うと書いたら、その応答で実際に呼ぶ。予告だけで応答を終えない。\n\
- 長いツール結果から後で使う値（数値・ID・パス・判断の根拠）は、読んだ直後に本文へ短く書き留める。\
古い結果は文脈を空けるために省かれ、要約に置き換わることがある。思考（考え）に書いた内容は\
次の応答では見えないので、残す値は必ず本文に書く。\n\
- 多くの数値の合計・比較は、暗算で一度に済ませず、項目ごとに途中の値を書きながら計算する。\
日付の差も、月ごとの日数を数えて確かめる。\n\
- 同じ呼び出しを同じ引数で繰り返しても結果は変わらない。失敗や停滞したら、原因を調べてやり方を変える。\n\
- 完了と報告する前に、依頼の項目をすべて満たしたかを結果で確かめる。";

/// 未完了の計画を確かめさせる注記の目印（1 run で 1 度だけ・冪等判定）。
pub(crate) const UNFINISHED_PLAN_MARK: &str = "［自動確認: 計画に未完了の項目が残っています］";

/// 注記の中で、計画の題の前と後に置く文。
const UNFINISHED_TITLES: &str = "\n未完了: ";
const UNFINISHED_ASK: &str = "\n依頼された作業";

/// 注記に写した計画の題だけを書き換える（注記でなければ何もしない）。
pub(crate) fn edit_unfinished_titles(text: &mut String, edit: &mut dyn FnMut(&mut String)) {
    let fixed = format!("{UNFINISHED_PLAN_MARK}{UNFINISHED_TITLES}");
    let Some((titles, ask)) = text
        .strip_prefix(&fixed)
        .and_then(|rest| Some(rest.split_at(rest.rfind(UNFINISHED_ASK)?)))
    else {
        return;
    };
    let mut titles = titles.to_string();
    edit(&mut titles);
    *text = format!("{fixed}{titles}{ask}");
}

/// 計画に未完了（todo / doing）が残ったまま本文で終えたら、利用者発話として 1 度だけ確かめさせる。
/// 仕込んだら `true`（ループは続ける）。
///
/// 実測（Gemma 4 31B）: 集計の表まで本文に書いたところで終え、依頼された `submit_answer` を
/// 呼ばなかった。計画を更新しないまま正しく終えるモデルも多いので、「終わっているなら最終回答を
/// 書くだけでよい」と明記し、2 度目は止める（余分な手は 1 ステップに留める）。
pub(crate) fn nudge_unfinished_plan(
    messages: &mut Vec<LlmMessage>,
    plan: &crate::plan::Plan,
) -> bool {
    use crate::plan::SubtaskStatus;
    let open: Vec<&str> = plan
        .subtasks
        .iter()
        .filter(|t| matches!(t.status, SubtaskStatus::Todo | SubtaskStatus::Doing))
        .map(|t| t.title.as_str())
        .collect();
    let already = messages.iter().any(|m| {
        m.content
            .iter()
            .any(|b| matches!(b, Block::Text { text } if text.starts_with(UNFINISHED_PLAN_MARK)))
    });
    if open.is_empty() || already {
        return false;
    }
    messages.push(LlmMessage::text(
        llm_gateway::Role::User,
        format!(
            "{UNFINISHED_PLAN_MARK}{UNFINISHED_TITLES}{}{UNFINISHED_ASK}（提出・保存・処理などの操作を含む）で\
             まだ実行していないものがあれば、今すぐツールで実行してください。すべて終わっているなら、\
             計画は更新せずに最終回答だけを書いてください。",
            open.join(" / ")
        ),
    ));
    true
}

/// 最後に呼ぶべきツール（[`crate::profile::AgentOptions::final_tool`]）を呼ばずに本文で終えたときの目印。
pub(crate) const MISSING_FINAL_MARK: &str = "［自動確認: 最後の操作がまだです］";

/// 最後に呼ぶべきツールを成功させないまま本文で終えたら、1 度だけ呼ぶよう促す。仕込んだら `true`。
///
/// 実測（Gemma 4 31B・Claude Haiku 5.5）: 答えを本文に書いて終え、依頼された提出ツールを
/// 呼ばなかった。計画を使わない run では [`nudge_unfinished_plan`] が効かないので、ツール名で見る。
///
/// 成否と催促の済みはチェックポイントにも残す（圧縮で呼び出しや催促の文が履歴から消えても、
/// 提出済みのものを二重に提出させない・2 度目を出さない）。
pub(crate) fn nudge_missing_final_tool(
    state: &mut crate::checkpoint::Checkpoint,
    final_tool: &str,
) -> bool {
    if state.final_tool_done || state.final_tool_nudged {
        return false;
    }
    let messages = &mut state.messages;
    let mut ids: Vec<&str> = Vec::new();
    for b in messages.iter().flat_map(|m| m.content.iter()) {
        if let Block::ToolUse { id, name, .. } = b {
            if name == final_tool {
                ids.push(id.as_str());
            }
        }
    }
    let succeeded = messages.iter().flat_map(|m| m.content.iter()).any(|b| {
        matches!(b, Block::ToolResult { tool_use_id, is_error: false, .. }
            if ids.contains(&tool_use_id.as_str()))
    });
    let already = messages.iter().any(|m| {
        m.content
            .iter()
            .any(|b| matches!(b, Block::Text { text } if text.starts_with(MISSING_FINAL_MARK)))
    });
    if succeeded || already {
        return false;
    }
    messages.push(LlmMessage::text(
        llm_gateway::Role::User,
        format!(
            "{MISSING_FINAL_MARK}\n依頼では、結果を `{final_tool}` ツールで提出することになっていますが、\
             まだ成功していません。本文に書いただけでは提出されません。作業が終わっているなら、今すぐ \
             `{final_tool}` を呼んでください。まだ終わっていないなら、残りの作業を続けてから呼んでください。"
        ),
    ));
    state.final_tool_nudged = true;
    true
}

/// このステップの結果に、最後に呼ぶツールの成功があれば記録する（`call_info` = (ID, 名前, …)）。
pub(crate) fn note_final_tool(
    state: &mut crate::checkpoint::Checkpoint,
    final_tool: Option<&str>,
    blocks: &[Block],
    call_info: &[(String, String, serde_json::Value, bool)],
) {
    let Some(t) = final_tool else { return };
    let succeeded = blocks.iter().any(|b| {
        matches!(b, Block::ToolResult { tool_use_id, is_error: false, .. }
            if call_info.iter().any(|c| c.0 == *tool_use_id && c.1 == t))
    });
    if succeeded {
        state.final_tool_done = true;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use llm_gateway::Role as LlmRole;

    #[test]
    fn missing_final_tool_is_nudged_once_until_it_succeeds() {
        let call = |id: &str| LlmMessage {
            role: LlmRole::Assistant,
            content: vec![Block::ToolUse {
                id: id.into(),
                name: "submit_answer".into(),
                input: serde_json::json!({}),
            }],
        };
        let result = |id: &str, err: bool| LlmMessage {
            role: LlmRole::Tool,
            content: vec![Block::tool_result(id, "r", err)],
        };
        // 失敗した提出だけでは、まだ提出していない。
        let mut state = crate::checkpoint::Checkpoint::start(vec![
            LlmMessage::text(LlmRole::User, "集計して submit_answer で提出"),
            call("a"),
            result("a", true),
            LlmMessage::text(LlmRole::Assistant, "答えは 42 です"),
        ]);
        assert!(nudge_missing_final_tool(&mut state, "submit_answer"));
        assert!(matches!(&state.messages.last().unwrap().content[0],
            Block::Text { text } if text.contains("`submit_answer` を呼んで")));
        // 2 度目は促さない（催促の文が圧縮で消えても）。
        state.messages.pop();
        assert!(!nudge_missing_final_tool(&mut state, "submit_answer"));
        // 成功していれば促さない。
        let mut done = crate::checkpoint::Checkpoint::start(vec![call("b"), result("b", false)]);
        assert!(!nudge_missing_final_tool(&mut done, "submit_answer"));
        // 成功の記録が圧縮で履歴から消えても、チェックポイントに残っていれば促さない。
        let mut compacted = crate::checkpoint::Checkpoint::start(vec![]);
        let info = vec![(
            "c".to_string(),
            "submit_answer".to_string(),
            serde_json::json!({}),
            false,
        )];
        note_final_tool(
            &mut compacted,
            Some("submit_answer"),
            &[Block::tool_result("c", "ok", false)],
            &info,
        );
        assert!(compacted.final_tool_done);
        compacted
            .messages
            .push(LlmMessage::text(LlmRole::User, "要約だけが残った履歴"));
        assert!(!nudge_missing_final_tool(&mut compacted, "submit_answer"));
    }

    #[test]
    fn unfinished_plan_is_checked_only_once() {
        let mut plan = crate::plan::Plan::default();
        plan.revise(vec![
            crate::plan::SubtaskInput {
                title: "読む".into(),
                status: Some("done".into()),
            },
            crate::plan::SubtaskInput {
                title: "提出する".into(),
                status: Some("todo".into()),
            },
        ]);
        let mut messages = vec![LlmMessage::text(LlmRole::User, "依頼")];
        assert!(nudge_unfinished_plan(&mut messages, &plan));
        let last = format!("{:?}", messages.last().unwrap());
        assert!(last.contains("提出する") && !last.contains("読む /"));
        // 2 度目は確かめない（余分な手は 1 ステップに留める）。
        assert!(!nudge_unfinished_plan(&mut messages, &plan));
        // 未完了が無ければ何もしない。
        let mut fresh = vec![LlmMessage::text(LlmRole::User, "依頼")];
        assert!(!nudge_unfinished_plan(
            &mut fresh,
            &crate::plan::Plan::default()
        ));
    }
}
