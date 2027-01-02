use super::*;
use crate::compaction::{rebuild, Split};
use crate::plan::Plan;

fn log(n: u32) -> String {
    format!(
        "{} ツールと結果の記録です。\n<work_log>\n- a {{}} → 成功: {n}\n- b {{}} → 成功: 2\n</work_log>",
        llm_gateway::WORK_LOG_MARK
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

fn answer() -> Message {
    Message::text(Role::Assistant, "了解")
}

/// 組み直した履歴（作業記録に種別がある）。
fn logged(log: String, own: &str) -> Message {
    user(vec![Block::WorkLog { text: log }, text(own)])
}

/// 以前の版の履歴（作業記録も本文）。
fn untyped(messages: &[Message]) -> Vec<Message> {
    let mut out = messages.to_vec();
    for b in out.iter_mut().flat_map(|m| &mut m.content) {
        if let Block::WorkLog { text: t } = b {
            *b = text(t.clone());
        }
    }
    out
}

/// 以前の版が `history` の先頭と末尾を残して圧縮し、保存したチェックポイント。
fn old_compacted(history: &[Message], budget: usize) -> Checkpoint {
    let split = Split {
        head_end: 1,
        tail_start: history.len() - 1,
    };
    let messages = rebuild(&untyped(history), split, "要約", &Plan::default(), budget);
    Checkpoint::start(messages)
}

fn verbatim(cp: &Checkpoint) -> &str {
    let Some(Block::Text { text }) = cp.messages[0].content.last() else {
        panic!("要約");
    };
    text.split_once(&format!("{USER_VERBATIM_HEADING}\n"))
        .expect("原文の節")
        .1
}

#[test]
fn untyped_logs_that_match_the_history_get_their_kind() {
    let history = [user(vec![text("依頼")]), logged(log(1), "続けて")];
    let mut cp = Checkpoint::start(untyped(&history));
    upgrade(&mut cp, &history);
    assert_eq!(cp.messages, history);
    // ハーネスの催促が発話の末尾に足されていても同じ。
    let nudged = format!("続けて\n\n{} 短く", llm_gateway::THINKING_EXHAUSTED_MARK);
    let mut cp = Checkpoint::start(vec![user(vec![text(log(1)), text(nudged.clone())])]);
    upgrade(&mut cp, &history);
    assert_eq!(cp.messages, [logged(log(1), &nudged)]);
}

#[test]
fn text_the_history_does_not_prove_stays_user_text() {
    // 記録を貼った本文の後ろに画像の注記が続く形・組と違う発話・中身の違う記録。
    let history = [logged(log(1), "続けて")];
    let messages = vec![
        user(vec![text(log(1)), text("[画像添付: a.png]")]),
        user(vec![text(log(2)), text("続けて")]),
        user(vec![text(log(1))]),
    ];
    let mut cp = Checkpoint::start(messages.clone());
    upgrade(&mut cp, &history);
    assert_eq!(cp.messages, messages);
}

#[test]
fn proven_logs_leave_the_verbatim_section() {
    let history = [
        user(vec![text("依頼")]),
        answer(),
        logged(log(1), "一つ目\n- 列は月別"),
        answer(),
        logged(log(2), "二つ目"),
        answer(),
    ];
    let mut cp = old_compacted(&history, 1_000);
    assert!(verbatim(&cp).contains("成功: 1"));
    upgrade(&mut cp, &history);
    assert_eq!(verbatim(&cp), "- 一つ目\n- 列は月別\n- 二つ目\n");
}

#[test]
fn shortened_copies_are_recognized() {
    let long = |n: u32| log(n).replace("成功: 2", &format!("成功: {}", "長い結果".repeat(400)));
    let history = [
        user(vec![text("依頼")]),
        answer(),
        logged(long(1), "続けて"),
        answer(),
    ];
    let mut cp = old_compacted(&history, 600);
    assert!(verbatim(&cp).contains("（中略 "));
    upgrade(&mut cp, &history);
    assert_eq!(verbatim(&cp), "- 続けて\n");
    // 長さは同じでも中身が違えば、写しとみなさない。
    let other = [logged(long(3), "続けて")];
    let mut cp = old_compacted(&history, 600);
    let before = cp.clone();
    upgrade(&mut cp, &other);
    assert_eq!(cp, before);
}

#[test]
fn user_words_around_a_log_survive() {
    // 印についての質問・別の発言・別の記録の全文の引用が、本物の記録の前に並ぶ。
    let question = format!("{} とは何ですか", llm_gateway::WORK_LOG_MARK);
    let quoted = log(3);
    let history = [
        user(vec![text("依頼")]),
        answer(),
        user(vec![text(question.clone())]),
        answer(),
        user(vec![text("別の発言")]),
        answer(),
        user(vec![text(quoted.clone())]),
        answer(),
        logged(log(1), "続けて"),
        answer(),
    ];
    let mut cp = old_compacted(&history, 10_000);
    upgrade(&mut cp, &history);
    assert_eq!(
        verbatim(&cp),
        format!("- {question}\n- 別の発言\n- {quoted}\n- 続けて\n")
    );
}

#[test]
fn a_full_quote_of_a_real_log_is_kept() {
    // 本物の記録と同じ全文を貼り、次の発話も同じ文。どちらの写しか決められないので、どちらも残す。
    let history = [
        user(vec![text("依頼")]),
        answer(),
        logged(log(1), "続けて"),
        answer(),
        user(vec![text(log(1))]),
        answer(),
        user(vec![text("続けて")]),
        answer(),
    ];
    let mut cp = old_compacted(&history, 10_000);
    let before = cp.clone();
    upgrade(&mut cp, &history);
    assert_eq!(cp, before);
}

#[test]
fn checkpoints_of_this_version_are_unchanged() {
    let history = [
        user(vec![text("依頼")]),
        answer(),
        logged(log(1), "続けて"),
        answer(),
    ];
    let mut cp = Checkpoint::start(history.to_vec());
    upgrade(&mut cp, &history);
    assert_eq!(cp.messages, history);
    // JSON に保存して読み戻しても種別が残る。
    let json = serde_json::to_value(&cp).expect("保存");
    let back: Checkpoint = serde_json::from_value(json).expect("復元");
    assert_eq!(back, cp);
}
