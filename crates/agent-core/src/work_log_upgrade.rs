//! 種別の無い旧チェックポイントの作業記録を読み替える。
//!
//! 以前の履歴は、前のターンの作業記録を利用者メッセージの先頭に本文（[`Block::Text`]）として添えて
//! いた。再開した run が今の版の圧縮と同じに扱えるよう、再開時に 1 度だけ次を直す。
//!
//! - 本文として入っている作業記録を [`Block::WorkLog`] にする。
//! - 圧縮の要約の「利用者の発言（原文）」に写っている作業記録を外す（前後の発言は残す）。
//!
//! 新しいチェックポイント（`typed_work_logs`）には触らない。利用者が同じ印で始まる文を書いていても、
//! 種別で区別できるため。

use llm_gateway::{Block, Role, SUMMARY_MARK, WORK_LOG_MARK};

use crate::checkpoint::Checkpoint;
use crate::compaction::USER_VERBATIM_HEADING;

/// 作業記録の最後の行（本文の中の同じタグは chat が書き換えるので、記録ごとに 1 つ）。
const CLOSING: &str = "</work_log>";

/// 旧チェックポイントなら読み替える。
pub(crate) fn upgrade(cp: &mut Checkpoint) {
    if std::mem::replace(&mut cp.typed_work_logs, true) {
        return;
    }
    for m in cp.messages.iter_mut().filter(|m| m.role == Role::User) {
        type_leading_log(&mut m.content);
        for b in &mut m.content {
            if let Block::Text { text } = b {
                if text.starts_with(SUMMARY_MARK) {
                    *text = drop_logs_from_verbatim(text);
                }
            }
        }
    }
}

/// 要約を除いた最初の本文が作業記録で、後ろに発話の本文が続くなら、種別を付ける。
/// 続きが無ければ、それ自体が利用者の書いた本文（作業記録は必ず発話に添えられる）。
fn type_leading_log(content: &mut [Block]) {
    let mut bodies = content
        .iter_mut()
        .filter(|b| matches!(b, Block::Text { text } if !text.starts_with(SUMMARY_MARK)));
    let (Some(first), Some(_)) = (bodies.next(), bodies.next()) else {
        return;
    };
    if let Block::Text { text } = first {
        if text.starts_with(WORK_LOG_MARK) && text.ends_with(CLOSING) {
            *first = Block::WorkLog {
                text: std::mem::take(text),
            };
        }
    }
}

/// 要約ブロックの原文の節から、作業記録の項目（印で始まる項目から閉じの行まで）を外す。
///
/// 閉じの行が見つからない、または閉じの行の後ろに同じ項目の文が続くときは、利用者が記録を貼った
/// 発言とみなして残す（発言を消すより、残すほうを選ぶ）。
fn drop_logs_from_verbatim(block: &str) -> String {
    let heading = format!("\n{USER_VERBATIM_HEADING}\n");
    let Some(at) = block.find(&heading) else {
        return block.to_string();
    };
    let (before, section) = block.split_at(at + heading.len());
    let lines: Vec<&str> = section.split_inclusive('\n').collect();
    let starts_log = format!("- {WORK_LOG_MARK}");
    let mut out = before.to_string();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].starts_with(&starts_log) {
            let end = lines[i..]
                .iter()
                .position(|l| l.trim_end() == CLOSING)
                .map(|n| i + n + 1)
                .filter(|&e| {
                    lines
                        .get(e)
                        .is_none_or(|l| l.starts_with("- ") || l.trim().is_empty())
                });
            if let Some(end) = end {
                i = end;
                continue;
            }
        }
        out.push_str(lines[i]);
        i += 1;
    }
    // 記録しか無かった節は、見出しごと外す。
    if out[before.len()..].trim().is_empty() || out[before.len()..].trim_start().starts_with("## ")
    {
        let rest = out.split_off(before.len());
        out.truncate(at);
        out.push('\n');
        out.push_str(&rest);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm_gateway::Message;

    fn log() -> String {
        format!(
            "{WORK_LOG_MARK} ツールと結果の記録です。\n<work_log>\n- a {{}} → 成功: 1\n- b {{}} → 成功: 2\n{CLOSING}"
        )
    }

    fn text(t: impl Into<String>) -> Block {
        Block::Text { text: t.into() }
    }

    fn user(content: Vec<Block>) -> Message {
        Message {
            role: Role::User,
            content,
        }
    }

    /// 欄の無い旧チェックポイントを JSON から読んで読み替える。
    fn restore(messages: Vec<Message>) -> Checkpoint {
        let mut json = serde_json::to_value(Checkpoint::start(messages)).expect("JSON");
        json.as_object_mut()
            .expect("オブジェクト")
            .remove("typed_work_logs");
        let mut cp: Checkpoint = serde_json::from_value(json).expect("復元");
        assert!(!cp.typed_work_logs);
        upgrade(&mut cp);
        cp
    }

    /// 以前の版の圧縮が作った要約（記録と発言が同じ節に並ぶ）。
    fn old_summary(items: &[&str], after: &str) -> String {
        let items: String = items.iter().map(|i| format!("- {i}\n")).collect();
        format!("{SUMMARY_MARK}\n前置き\n\n## 目標と制約\n- 集計\n\n{USER_VERBATIM_HEADING}\n{items}{after}")
    }

    #[test]
    fn leading_logs_get_their_kind() {
        let cp = restore(vec![
            user(vec![
                text(old_summary(&["前"], "")),
                text(log()),
                text("続けて"),
            ]),
            user(vec![text(log())]),
            user(vec![text("表にして"), text(log())]),
        ]);
        assert_eq!(
            cp.messages[0].content[1..],
            [Block::WorkLog { text: log() }, text("続けて")]
        );
        // 添える相手の無い本文と、先頭でない本文は、利用者の発話のまま。
        assert_eq!(cp.messages[1].content, [text(log())]);
        assert_eq!(cp.messages[2].content, [text("表にして"), text(log())]);
    }

    #[test]
    fn logs_leave_the_verbatim_section_and_user_words_stay() {
        let plan = "\n## 現在の計画（plan ツールの最新の状態）\n- [todo] x\n";
        let cp = restore(vec![user(vec![
            text("依頼"),
            text(old_summary(
                &["一つ目\n- 列は月別", &log(), "二つ目", &log()],
                plan,
            )),
        ])]);
        assert_eq!(
            cp.messages[0].content[1],
            text(old_summary(&["一つ目\n- 列は月別", "二つ目"], plan))
        );
        // 記録だけの節は見出しごと外れ、後ろの計画は残る。
        let cp = restore(vec![user(vec![text(old_summary(&[&log()], plan))])]);
        let Block::Text { text: t } = &cp.messages[0].content[0] else {
            panic!("要約");
        };
        assert!(!t.contains(USER_VERBATIM_HEADING), "{t}");
        assert!(t.ends_with(plan) && !t.contains("成功"), "{t}");
    }

    #[test]
    fn a_record_quoted_by_the_user_is_kept() {
        let quoted = format!("{}\nこれは何ですか", log());
        let summary = old_summary(&[&quoted, "次"], "");
        let cp = restore(vec![user(vec![text(summary.clone())])]);
        assert_eq!(cp.messages[0].content, [text(summary)]);
    }

    #[test]
    fn typed_checkpoints_are_left_alone() {
        let messages = vec![user(vec![text(log()), text("画像の注記")])];
        let mut cp = Checkpoint::start(messages.clone());
        upgrade(&mut cp);
        assert_eq!(cp.messages, messages);
    }
}
