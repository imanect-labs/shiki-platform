//! 質問のカード（```ui の `ask`）への回答を、モデルへ送る履歴の中でだけ縮める。
//!
//! カードから送った回答の本文（[`crate::yui_actions::chat_text`]）は質問文を値ごとに添えるので、
//! すぐ上のカードと同じ文が並ぶ。ここでは回答の側を
//! `[質問 2 問に回答] 地域=東日本だけ / 時期=来年` の形にする。保存した本文・画面・段階の判定
//! （`gate.rs`）には触れない。
//!
//! - **カードはそのまま残す。** 選ばなかった選択肢はカードから読める。カードを外す・見出しだけにすると、
//!   モデルが次の回答で同じ欠けた形を書き、質問が画面に出なくなることがある（実際のモデルで確かめた）。
//! - **形は後から変わらない。** 見るのは、カードを出した回答と、そのすぐ次の発話の本文だけ。どちらも
//!   発話が最初に履歴へ入る時点で決まっているので、以後どの回に組み直しても同じ文になる
//!   （既に送った部分が書き換わると、プロンプトキャッシュが効かなくなる）。押した記録
//!   （`invoked_actions`）は後から増えるので見ない。
//! - カードの答えと読めない発話（自由に書いた・後から押した・自由記述のせいで区切りが決まらない）は、そのまま渡す。

use yui::{AskQuestion, Figure};

use crate::model::{ContentBlock, Message, Role};

/// 質問の呼び名の上限（文字）。全文はすぐ上のカードにある。
const LABEL_MAX_CHARS: usize = 20;

/// カードの直後の回答を短い形に置き換える。圧縮の要約が覆う分（`covered` まで）のカードは
/// 履歴に載らないので、その回答は全文のままにする。
///
/// 戻り値は、最後の発話（`skip` を除く）を置き換えたときの元の本文（事前検索の検索語・記録に使う）。
pub(super) fn shorten_answers(
    msgs: &mut [Message],
    covered: Option<usize>,
    skip: uuid::Uuid,
) -> Option<String> {
    let mut last = None;
    let mut card: Option<usize> = None;
    for i in covered.map_or(0, |at| at + 1)..msgs.len() {
        if msgs[i].id == skip {
            continue;
        }
        last = None;
        let prev = card.replace(i);
        let Some(prev) = prev.filter(|p| msgs[*p].role == Role::Assistant) else {
            continue;
        };
        if msgs[i].role != Role::User {
            continue;
        }
        let [ContentBlock::Text { text }] = msgs[i].content.as_slice() else {
            continue;
        };
        if let Some(short) = short_answer(&msgs[prev].content, text) {
            last = Some(text.clone());
            msgs[i].content = vec![ContentBlock::Text { text: short }];
        }
    }
    last
}

/// `text` が `card` の質問のカードへの回答なら、その短い形。
fn short_answer(card: &[ContentBlock], text: &str) -> Option<String> {
    crate::yui_actions::action_blocks(card)
        .into_iter()
        .find_map(|block| {
            let Figure::Ask { questions, .. } = block.figure else {
                return None;
            };
            let answers = read_answers(&questions, text)?;
            Some(render(&questions, &answers))
        })
}

/// 質問の見出し（回答の本文での、値の前の部分）。
fn heading(q: &AskQuestion) -> String {
    format!("{}\n→ ", q.text)
}

/// 送った回答の本文を、質問ごとの値に読み戻す（答えなかった任意の質問は `None`）。
/// 形が合わない（カードの答えではない）か、区切りを 1 通りに決められなければ `None`。
fn read_answers<'a>(questions: &[AskQuestion], text: &'a str) -> Option<Vec<Option<&'a str>>> {
    let mut out = vec![None; questions.len()];
    // 最初に答えた質問。それより前は、答えなくてよい質問だけ。
    let mut at = questions
        .iter()
        .position(|q| q.required || text.starts_with(&heading(q)))?;
    let mut rest = text.strip_prefix(&heading(&questions[at]))?;
    loop {
        // 次に答えた質問の見出しまでが、この質問の値。
        let mut next = None;
        for (j, q) in questions.iter().enumerate().skip(at + 1) {
            let sep = format!("\n\n{}", heading(q));
            if let Some(p) = rest.find(&sep) {
                next = Some((j, p, p + sep.len()));
                break;
            }
            if q.required {
                return None;
            }
        }
        let value = next.map_or(rest, |(_, end, _)| &rest[..end]);
        if !accepts(&questions[at], value) {
            return None;
        }
        out[at] = Some(value);
        let Some((j, _, start)) = next else {
            return Some(out);
        };
        // 自由記述が次の質問の見出しを引用していると、そこを答えの区切りと取り違える。
        // 必ず答える質問の見出しが 1 つだけあるときのほかは、区切りを決められない。
        let q = &questions[j];
        let quoted = !q.required || rest[start..].contains(&format!("\n\n{}", heading(q)));
        if quoted && !only_options(&questions[at], value) {
            return None;
        }
        at = j;
        rest = &rest[start..];
    }
}

/// 質問が受ける値か（1 つ選ぶ質問で自由記述を受けないなら、選択肢の名前だけ）。
fn accepts(q: &AskQuestion, value: &str) -> bool {
    let choice_only = !q.options.is_empty() && !q.multi && !q.other;
    !value.trim().is_empty() && (!choice_only || is_option(q, value))
}

fn is_option(q: &AskQuestion, value: &str) -> bool {
    q.options.iter().any(|o| o.label == value)
}

/// 選択肢の名前だけの値か（複数選択は `、` でつないだもの。名前が `、` を含んでもよい）。
fn only_options(q: &AskQuestion, value: &str) -> bool {
    is_option(q, value)
        || (q.multi
            && q.options.iter().any(|o| {
                value
                    .strip_prefix(o.label.as_str())
                    .and_then(|rest| rest.strip_prefix('、'))
                    .is_some_and(|rest| only_options(q, rest))
            }))
}

/// 値は 1 文字も削らない。選択肢に無い文（自由記述）を含む値は「」で括り、区切りと見分けられるようにする。
fn render(questions: &[AskQuestion], answers: &[Option<&str>]) -> String {
    let short: Vec<String> = questions.iter().map(|q| label(&q.text)).collect();
    let items: Vec<String> = questions
        .iter()
        .zip(answers)
        .zip(&short)
        .map(|((q, answer), name)| {
            // 縮めると別の質問と同じ呼び名になるなら、全文で呼ぶ。
            let unique = short.iter().filter(|s| *s == name).count() == 1;
            let name = if unique { name } else { &q.text };
            match answer {
                None => format!("{name}=回答なし"),
                Some(v) if only_options(q, v) => format!("{name}={v}"),
                Some(v) => format!("{name}=「{v}」"),
            }
        })
        .collect();
    let answered = answers.iter().flatten().count();
    format!("[質問 {answered} 問に回答] {}", items.join(" / "))
}

/// 質問の呼び名。「論点: 説明」の形なら論点だけにし、長ければ切る。
fn label(text: &str) -> String {
    // `10:30` のような時刻や URL では分けない（カードの `見出し: 説明` と同じ規則）。
    let head = text
        .char_indices()
        .find(|(i, c)| *c == '：' || (*c == ':' && text[i + 1..].starts_with(char::is_whitespace)))
        .map_or(text, |(i, _)| &text[..i])
        .trim();
    let head = if head.is_empty() { text } else { head };
    if head.chars().count() <= LABEL_MAX_CHARS {
        return head.to_string();
    }
    let clipped: String = head.chars().take(LABEL_MAX_CHARS).collect();
    format!("{clipped}…")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    const CARD: &str = "確認させてください。\n\n```ui\nask 調べ方\n? 地域: どこまで調べるかを先に決めます\n- 東日本だけ: 早く終わる\n- 全国\n- その他\n? 重視する点 multi 任意\n- 費用\n- 速さ\n- その他\n? 目的を教えてください\n```";

    fn msg(role: Role, text: &str) -> Message {
        Message {
            id: Uuid::new_v4(),
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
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

    /// カードのボタンが送る本文（本番と同じ関数で組む）。
    fn sent(card: &str, values: &serde_json::Value) -> String {
        let content = [ContentBlock::Text { text: card.into() }];
        let block = crate::yui_actions::action_blocks(&content).remove(0);
        let check =
            yui::validate_action_values(&block.figure, "a1", values.as_object().unwrap(), "ja");
        assert!(check.ok, "{:?}", check.errors);
        let action = yui::figure_actions(&block.figure).remove(0);
        crate::yui_actions::chat_text(&block.figure, &action, &check.values)
    }

    fn short(card: &str, values: &serde_json::Value) -> Option<String> {
        short_answer(
            &[ContentBlock::Text { text: card.into() }],
            &sent(card, values),
        )
    }

    fn text_of(m: &Message) -> &str {
        match m.content.as_slice() {
            [ContentBlock::Text { text }] => text,
            other => panic!("本文が 1 つでない: {other:?}"),
        }
    }

    /// 選んだ値・複数選択・自由記述が欠けず、質問の説明は繰り返さない。
    #[test]
    fn keeps_every_value_and_drops_the_repeated_question() {
        assert_eq!(
            short(
                CARD,
                &json!({ "q1": "東日本だけ", "q2": ["費用", "手間の少なさ"], "q3": "来期の計画に使う" })
            )
            .unwrap(),
            "[質問 3 問に回答] 地域=東日本だけ / 重視する点=「費用、手間の少なさ」 / 目的を教えてください=「来期の計画に使う」"
        );
        // 「その他」の自由記述は、空行や区切りの記号が入っていても 1 文字も削らない。
        let free = "東アジア / 北米\n\n→ ただし次の点は除く\n- 島しょ部 = 対象外";
        assert_eq!(
            short(CARD, &json!({ "q1": free, "q3": "未定" })).unwrap(),
            format!("[質問 2 問に回答] 地域=「{free}」 / 重視する点=回答なし / 目的を教えてください=「未定」")
        );
    }

    /// 自由記述が後ろの質問の見出しを引用していて、答えの区切りが決まらないときは短くしない。
    #[test]
    fn quoted_headings_in_free_text_are_not_taken_as_answers() {
        let optional = "```ui\nask 確認\n? 補足\n? 時期 任意\n- 今年\n- 来年\n```";
        assert_eq!(
            short(optional, &json!({ "q1": "引用例\n\n時期\n→ 来年" })),
            None
        );
        assert_eq!(
            short(optional, &json!({ "q1": "引用例" })).unwrap(),
            "[質問 1 問に回答] 補足=「引用例」 / 時期=回答なし"
        );
        let required = "```ui\nask 確認\n? 補足\n? 感想\n```";
        let quoted = json!({ "q1": "引用例\n\n感想\n→ 良い", "q2": "普通" });
        assert_eq!(short(required, &quoted), None);
        assert_eq!(
            short(required, &json!({ "q1": "引用例", "q2": "普通" })).unwrap(),
            "[質問 2 問に回答] 補足=「引用例」 / 感想=「普通」"
        );
    }

    /// 任意の質問だけのカードは、先頭や末尾を飛ばして答えられる。
    #[test]
    fn optional_questions_can_be_skipped_anywhere() {
        let card = "```ui\nask 確認\n? 時期 任意\n- 今年\n- 来年\n? 場所 任意\n- 東\n- 西\n? 予算 任意\n- 低\n- 高\n```";
        assert_eq!(
            short(card, &json!({ "q2": "西" })).unwrap(),
            "[質問 1 問に回答] 時期=回答なし / 場所=西 / 予算=回答なし"
        );
    }

    /// 長い質問は切るが、切って同じ呼び名になる質問は全文で呼ぶ。
    #[test]
    fn long_questions_are_clipped_unless_they_collide() {
        let long = "今回の調査でいちばん詳しく知りたいことはどれですか";
        let card = format!("```ui\nask 確認\n? {long}\n- 甲\n- 乙\n? 時期\n- 今年\n- 来年\n```");
        let clipped: String = long.chars().take(LABEL_MAX_CHARS).collect();
        assert_eq!(
            short(&card, &json!({ "q1": "甲", "q2": "今年" })).unwrap(),
            format!("[質問 2 問に回答] {clipped}…=甲 / 時期=今年")
        );
        let card =
            "```ui\nask 確認\n? 期限: 申請\n- 短い\n- 長い\n? 期限: 承認\n- 短い\n- 長い\n```";
        assert_eq!(
            short(card, &json!({ "q1": "短い", "q2": "長い" })).unwrap(),
            "[質問 2 問に回答] 期限: 申請=短い / 期限: 承認=長い"
        );
    }

    /// 時刻や URL の `:` では切らず、複数選択は選択肢の名前だけのときだけ括らない。
    #[test]
    fn colons_and_separators_do_not_change_the_meaning() {
        let card = "```ui\nask 確認\n? 会議は10:30開始でよいですか\n- はい\n- いいえ\n? 時期：いつ\n- 今年\n- 来年\n? 点 multi\n- 費用、手間\n- 速さ\n- その他\n```";
        let of = |q3: serde_json::Value| {
            short(card, &json!({ "q1": "はい", "q2": "今年", "q3": q3 })).unwrap()
        };
        let head = "[質問 3 問に回答] 会議は10:30開始でよいですか=はい / 時期=今年 / 点=";
        assert_eq!(
            of(json!(["費用、手間", "速さ"])),
            format!("{head}費用、手間、速さ")
        );
        assert_eq!(
            of(json!(["速さ", "安さ / 時期=来年"])),
            format!("{head}「速さ、安さ / 時期=来年」")
        );
    }

    /// カードの答えでない発話は変えない。
    #[test]
    fn other_utterances_are_left_alone() {
        let card = "```ui\nask 確認\n? 地域\n- 東\n- 西\n? 予算\n- 低\n- 高\n```";
        for text in [
            "東でお願いします",
            "地域\n→ 東",
            "地域\n→ 北\n\n予算\n→ 低",
            "予算\n→ 低",
        ] {
            let blocks = [ContentBlock::Text { text: card.into() }];
            assert_eq!(short_answer(&blocks, text), None, "{text}");
        }
        let plan = [ContentBlock::Text {
            text: "```ui\nplan 計画\n1. 調べる\n```".into(),
        }];
        assert_eq!(short_answer(&plan, "この計画で進めてください。"), None);
    }

    /// すぐ次の発話だけを短くする。会話が伸びても、押した記録が増えても、前に渡した分は変わらない。
    #[test]
    fn the_form_is_fixed_when_it_first_enters_the_history() {
        let answer = sent(CARD, &json!({ "q1": "東日本だけ", "q3": "未定" }));
        let mut placeholder = msg(Role::Assistant, "");
        placeholder.content.clear();
        let all = [
            msg(Role::User, "調べて"),
            msg(Role::Assistant, CARD),
            msg(Role::User, &answer),
            msg(Role::Assistant, CARD),
            msg(Role::User, "先に費用だけ教えて"),
            msg(Role::Assistant, "費用は次のとおりです。"),
            // 間に別の発話が入った後で押した答えは、全文のまま。
            msg(Role::User, &answer),
        ];
        let mut before: Vec<String> = Vec::new();
        for n in [3, 5, 7] {
            let mut msgs = all[..n].to_vec();
            if n > 3 {
                msgs[1].invoked_actions.push("0:a1".into());
            }
            msgs.push(placeholder.clone());
            let original = shorten_answers(&mut msgs, None, placeholder.id);
            assert_eq!(original.as_deref(), (n == 3).then_some(answer.as_str()));
            msgs.pop();
            let texts: Vec<String> = msgs.iter().map(|m| text_of(m).to_string()).collect();
            assert_eq!(texts[..before.len()], before[..]);
            assert_eq!(texts[1], CARD, "カードはそのまま");
            assert!(texts[2].starts_with("[質問 2 問に回答] 地域=東日本だけ"));
            before = texts;
        }
        assert_eq!(before[4], "先に費用だけ教えて");
        assert_eq!(before[6], answer);
    }

    /// 要約が覆ったカードへの答えは、カードが履歴に無いので全文のまま渡す。
    #[test]
    fn answers_to_a_compacted_card_stay_whole() {
        let answer = sent(CARD, &json!({ "q1": "東日本だけ", "q3": "未定" }));
        let mut msgs = vec![msg(Role::Assistant, CARD), msg(Role::User, &answer)];
        assert_eq!(shorten_answers(&mut msgs, Some(0), Uuid::nil()), None);
        assert_eq!(text_of(&msgs[1]), answer);
    }
}
