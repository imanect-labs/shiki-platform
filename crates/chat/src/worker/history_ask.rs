//! 質問のカード（```ui の `ask`）への回答を、モデルへ送る履歴の中でだけ縮める。
//!
//! カードから送った回答の本文（[`crate::yui_actions::chat_text`]）は質問文を値ごとに添えるので、
//! すぐ上のカードと同じ文が並ぶ。ここでは回答の側を
//! `[質問 2 問に回答] 地域=東日本だけ / 時期=来年` の形にする。保存した本文・画面・段階の判定
//! （`gate.rs`）には触れない。
//!
//! - **カードはそのまま残す。** 選ばなかった選択肢はカードから読める。カードを外す・見出しだけにすると、
//!   モデルが次の回答で同じ欠けた形を書き、質問が画面に出なくなることがある（実際のモデルで確かめた）。
//! - **形は後から変わらない。** 見るのは、その発話と、それより前の回答の本文だけ。どちらも
//!   発話が最初に履歴へ入る時点で決まっているので、以後どの回に組み直しても同じ文になる
//!   （既に送った部分が書き換わると、プロンプトキャッシュが効かなくなる）。押した記録
//!   （`invoked_actions`）は後から増えるので見ない。
//! - **読み方が 1 通りに決まる答えだけを短くする。** 本文は文字だけなので、自由記述が後ろの質問文を
//!   引用したときや、過去の別のカードの答えとも読めるときは、どの質問に何と答えたかを決められない。
//!   決められない答えと、カードの答えでない発話は、そのまま渡す。
//! - **元の本文に無いことは足さない。** 短い形は質問文を呼び名に替えるだけなので、同じ書式を手で
//!   入力した発話や、別の枝のカードから送った答えに当てはめても、読める内容は変わらない。

use std::collections::{BTreeMap, HashMap, HashSet};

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
    let mut cards = Cards::default();
    let mut last = None;
    let mut prev: Option<usize> = None;
    for i in 0..msgs.len() {
        if msgs[i].id == skip {
            continue;
        }
        last = None;
        let Some(card) = prev.replace(i).filter(|p| covered.is_none_or(|at| *p > at)) else {
            continue;
        };
        if msgs[card].role != Role::Assistant || msgs[i].role != Role::User {
            continue;
        }
        let [ContentBlock::Text { text }] = msgs[i].content.as_slice() else {
            continue;
        };
        // カードの回答に必ずある印。普通の発話のたびに、過去の回答を読み直さない。
        if !text.contains(ANSWER_MARK) {
            continue;
        }
        cards.read_until(msgs, i);
        if let Some(short) = cards.short_answer(card, text) {
            last = Some(text.clone());
            msgs[i].content = vec![ContentBlock::Text { text: short }];
        }
    }
    last
}

/// 会話に出た質問のカード。要るときに、回答ごとに 1 回だけ読む。
#[derive(Default)]
struct Cards {
    found: Vec<Card>,
    /// 答えの本文の 1 行目になりうる質問文 → `found` の位置（合わないカードは調べない）。
    by_first_line: HashMap<String, Vec<usize>>,
    read: usize,
}

struct Card {
    /// どの回答のカードか。
    message: usize,
    questions: Vec<AskQuestion>,
    /// 質問ごとの見出し（回答の本文での、値の前の部分）。
    headings: Vec<String>,
}

impl Cards {
    fn read_until(&mut self, msgs: &[Message], end: usize) {
        for (message, m) in msgs.iter().enumerate().take(end).skip(self.read) {
            if m.role != Role::Assistant {
                continue;
            }
            for block in crate::yui_actions::action_blocks(&m.content) {
                if let Figure::Ask { questions, .. } = block.figure {
                    self.add(message, questions);
                }
            }
        }
        self.read = end;
    }

    fn add(&mut self, message: usize, questions: Vec<AskQuestion>) {
        for q in &questions {
            let same = self.by_first_line.entry(q.text.clone()).or_default();
            if same.last() != Some(&self.found.len()) {
                same.push(self.found.len());
            }
            if q.required {
                break; // 必ず答える質問は飛ばせない。
            }
        }
        let headings = questions
            .iter()
            .map(|q| format!("{}{ANSWER_MARK}", q.text))
            .collect();
        self.found.push(Card {
            message,
            questions,
            headings,
        });
    }

    /// `text` が、回答 `at` のカードへの答えとしか読めないときだけ、その短い形。
    ///
    /// 会話が進んだ後でも過去のカードは押せるので、`at` より前のカードの答えとも読めるなら
    /// 決められない（要約が覆ったカードも数える）。同じ回答に 2 つあるカードも同じ。
    fn short_answer(&self, at: usize, text: &str) -> Option<String> {
        let mut budget = Budget(MAX_STEPS);
        let mut only = None;
        for i in self.by_first_line.get(text.lines().next()?)? {
            let card = &self.found[*i];
            match read_answers(card, text, &mut budget) {
                Reading::No => {}
                Reading::One(answers) if only.is_none() && card.message == at => {
                    only = Some((card, answers));
                }
                _ => return None,
            }
        }
        let (card, answers) = only?;
        render(&card.questions, &answers)
    }
}

/// 質問文と答えの間の印（[`crate::yui_actions::chat_text`] の形）。
const ANSWER_MARK: &str = "\n→ ";

/// 1 つの発話の読み方を探す手数の上限。超えたら決められないとみなす。
const MAX_STEPS: usize = 1_000;

/// 残りの手数。カード・区切りの候補・選択肢を 1 つ調べるたびに 1 減らす。
struct Budget(usize);

impl Budget {
    fn spend(&mut self) -> Result<(), Unsure> {
        self.0 = self.0.checked_sub(1).ok_or(Unsure)?;
        Ok(())
    }
}

/// 何通りにも読める（自由記述が後ろの質問文を引用していることがある）か、調べきれない。
struct Unsure;

/// 質問ごとの値（答えなかった任意の質問は `None`）。
type Answers<'a> = Vec<Option<&'a str>>;

/// カードの答えとしての本文の読み方。
enum Reading<'a> {
    /// このカードの答えではない。
    No,
    One(Answers<'a>),
    Unsure,
}

/// 送った回答の本文を、質問ごとの値に読み戻す。
fn read_answers<'a>(card: &Card, text: &'a str, budget: &mut Budget) -> Reading<'a> {
    let mut reader = Reader {
        card,
        budget,
        current: vec![None; card.questions.len()],
        found: None,
    };
    match reader.first(text) {
        Ok(()) => reader.found.map_or(Reading::No, Reading::One),
        Err(Unsure) => Reading::Unsure,
    }
}

struct Reader<'c, 'a> {
    card: &'c Card,
    budget: &'c mut Budget,
    current: Answers<'a>,
    found: Option<Answers<'a>>,
}

impl<'a> Reader<'_, 'a> {
    /// 本文の先頭が、最初に答えた質問の見出し。
    fn first(&mut self, text: &'a str) -> Result<(), Unsure> {
        let card = self.card;
        for (i, q) in card.questions.iter().enumerate() {
            self.budget.spend()?;
            if let Some(rest) = text.strip_prefix(card.headings[i].as_str()) {
                self.value_of(i, rest)?;
            }
            if q.required {
                break; // 必ず答える質問は飛ばせない。
            }
        }
        Ok(())
    }

    /// `rest` の先頭が質問 `at` の値だとして、あり得る読み方をすべて試す。
    fn value_of(&mut self, at: usize, rest: &'a str) -> Result<(), Unsure> {
        let card = self.card;
        for j in at + 1..card.questions.len() {
            self.budget.spend()?;
            let sep = format!("\n\n{}", card.headings[j]);
            for (p, _) in rest.match_indices(&sep) {
                self.budget.spend()?;
                if !accepts(&card.questions[at], &rest[..p], self.budget)? {
                    continue;
                }
                self.current[at] = Some(&rest[..p]);
                self.value_of(j, &rest[p + sep.len()..])?;
                self.current[at] = None;
            }
            if card.questions[j].required {
                return Ok(()); // 必ず答える質問は飛ばせない。
            }
        }
        if accepts(&card.questions[at], rest, self.budget)? {
            if self.found.is_some() {
                return Err(Unsure);
            }
            self.current[at] = Some(rest);
            self.found = Some(self.current.clone());
            self.current[at] = None;
        }
        Ok(())
    }
}

/// 質問が受ける値か（送るときの検証 `yui::validate_action_values` が通す値を、狭めない）。
fn accepts(q: &AskQuestion, value: &str, budget: &mut Budget) -> Result<bool, Unsure> {
    if value.trim().is_empty() {
        return Ok(false);
    }
    if takes_free_text(q) {
        return Ok(true);
    }
    if q.multi {
        return joins_options(q, value, budget);
    }
    Ok(q.options.iter().any(|o| o.label == value))
}

fn takes_free_text(q: &AskQuestion) -> bool {
    q.options.is_empty() || q.other
}

/// 選択肢の名前を `、` でつないだ値か。名前が `、` を含んでいて、選び方が何通りにも読めるなら
/// 決められない。
fn joins_options(q: &AskQuestion, value: &str, budget: &mut Budget) -> Result<bool, Unsure> {
    // 位置 → そこまでの分け方の数。後ろへしか進まないので、前から順に確定する。
    let mut ways = BTreeMap::from([(0, 1_usize)]);
    let mut whole = 0_usize;
    while let Some((at, count)) = ways.pop_first() {
        for o in &q.options {
            budget.spend()?;
            let Some(rest) = value[at..].strip_prefix(o.label.as_str()) else {
                continue;
            };
            if rest.is_empty() {
                whole = whole.saturating_add(count);
            } else if let Some(rest) = rest.strip_prefix('、') {
                let next = ways.entry(value.len() - rest.len()).or_default();
                *next = next.saturating_add(count);
            }
        }
    }
    if whole > 1 {
        return Err(Unsure);
    }
    Ok(whole == 1)
}

/// 短い形。答えた質問だけを `呼び名=値` で並べる。
///
/// 元の本文に無いことは書かない（答えなかった質問には触れない）。違う答えが同じ文にならないように、
/// 選択肢の名前と決まる値のほかは「」で括り、区切りと紛れる字があって書き分けられなければ `None`。
fn render(questions: &[AskQuestion], answers: &[Option<&str>]) -> Option<String> {
    let names = names(questions)?;
    let mut items = Vec::new();
    for ((q, answer), name) in questions.iter().zip(answers).zip(&names) {
        let Some(value) = answer else { continue };
        if !takes_free_text(q) && !has_delimiter(value) {
            items.push(format!("{name}={value}"));
        } else if value.contains(['「', '」']) {
            return None;
        } else {
            items.push(format!("{name}=「{value}」"));
        }
    }
    Some(format!(
        "[質問 {} 問に回答] {}",
        items.len(),
        items.join(" / ")
    ))
}

/// 短い形の区切りに使う字があるか。
fn has_delimiter(s: &str) -> bool {
    s.contains(['=', '/', '「', '」'])
}

/// 質問の呼び名。縮めると同じになる質問は全文で呼ぶ。それでも見分けられなければ `None`。
fn names(questions: &[AskQuestion]) -> Option<Vec<String>> {
    let short: Vec<String> = questions.iter().map(|q| label(&q.text)).collect();
    let names: Vec<String> = questions
        .iter()
        .zip(&short)
        .map(|(q, name)| {
            let unique = short.iter().filter(|s| *s == name).count() == 1;
            if unique { name } else { &q.text }.clone()
        })
        .collect();
    let distinct: HashSet<&String> = names.iter().collect();
    let clear = distinct.len() == names.len() && !names.iter().any(|n| has_delimiter(n));
    clear.then_some(names)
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
        short_text(card, &sent(card, values))
    }

    /// カードの直後の発話 `text` を履歴に入れたときの短い形。
    fn short_text(card: &str, text: &str) -> Option<String> {
        let mut msgs = vec![msg(Role::Assistant, card), msg(Role::User, text)];
        shorten_answers(&mut msgs, None, Uuid::nil())?;
        Some(text_of(&msgs[1]).to_string())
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
                &CARD.replace(" 任意", ""),
                &json!({ "q1": "東日本だけ", "q2": ["費用", "手間の少なさ"], "q3": "来期の計画に使う" })
            )
            .unwrap(),
            "[質問 3 問に回答] 地域=「東日本だけ」 / 重視する点=「費用、手間の少なさ」 / 目的を教えてください=「来期の計画に使う」"
        );
        // 「その他」の自由記述は、空行や区切りの記号が入っていても 1 文字も削らない。
        let free = "東アジア / 北米\n\n→ ただし次の点は除く\n- 島しょ部 = 対象外";
        assert_eq!(
            short(CARD, &json!({ "q1": free, "q3": "未定" })).unwrap(),
            format!("[質問 2 問に回答] 地域=「{free}」 / 目的を教えてください=「未定」")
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
            "[質問 1 問に回答] 補足=「引用例」"
        );
        let required = "```ui\nask 確認\n? 補足\n? 感想\n```";
        let quoted = json!({ "q1": "引用例\n\n感想\n→ 良い", "q2": "普通" });
        assert_eq!(short(required, &quoted), None);
        assert_eq!(
            short(required, &json!({ "q1": "引用例", "q2": "普通" })).unwrap(),
            "[質問 2 問に回答] 補足=「引用例」 / 感想=「普通」"
        );
    }

    /// 送る値が違うのに同じ本文になる組は短くしない（値の検証と本文の組み立ては本番の関数）。
    #[test]
    fn inputs_that_send_the_same_text_are_never_told_apart() {
        let card = "```ui\nask 確認\n? 地域\n- 東\n- 西\n- その他\n? 点 multi 任意\n- 費用\n- 速さ\n- その他\n? 時期 任意\n- 今年\n- 来年\n? 感想\n```";
        let free = [
            "東",
            "東\n\n時期\n→ 来年",
            "東\n\n点\n→ 費用",
            "他\n\n感想\n→ 良い",
        ];
        let points = [
            json!(null),
            json!(["費用"]),
            json!(["費用", "速さ"]),
            json!(["費用、速さ"]),
            json!(["費用\n\n時期\n→ 来年"]),
        ];
        let mut by_text: HashMap<String, Vec<Vec<Option<String>>>> = HashMap::new();
        for q1 in free {
            for q2 in &points {
                for q3 in [json!(null), json!("来年")] {
                    for q4 in ["良い", "東\n\n感想\n→ 良い"] {
                        let values = json!({ "q1": q1, "q2": q2, "q3": q3, "q4": q4 });
                        // 画面に出る値（複数選択は `、` でつないだ文字）で比べる。
                        let shown = [json!(q1), q2.clone(), q3.clone(), json!(q4)]
                            .iter()
                            .map(|v| match v {
                                serde_json::Value::Array(a) => Some(
                                    a.iter()
                                        .filter_map(|x| x.as_str())
                                        .collect::<Vec<_>>()
                                        .join("、"),
                                ),
                                v => v.as_str().map(str::to_string),
                            })
                            .collect::<Vec<_>>();
                        by_text.entry(sent(card, &values)).or_default().push(shown);
                    }
                }
            }
        }
        let (mut unsure, mut kept) = (0, 0);
        for (text, inputs) in &by_text {
            let short = short_text(card, text);
            if inputs.iter().any(|v| *v != inputs[0]) {
                unsure += 1;
                assert_eq!(short, None, "{text}");
            } else if let Some(short) = short {
                kept += 1;
                for v in inputs[0].iter().flatten() {
                    assert!(short.contains(v.as_str()), "{short}");
                }
            }
        }
        assert!(unsure > 0 && kept > 0, "{unsure} {kept}");
    }

    /// 過去のカードを後から押した答えを、直前の別のカードの答えにしない。
    #[test]
    fn an_answer_that_fits_an_older_card_is_left_whole() {
        let old = "```ui\nask 前\n? 時期\n- 今年\n- 来年\n```";
        let new = "```ui\nask 後\n? 時期\n- 今年\n- 来年\n? 予算 任意\n- 低\n- 高\n```";
        let mut msgs = vec![
            msg(Role::Assistant, old),
            msg(Role::User, "先に進めて"),
            msg(Role::Assistant, new),
            msg(Role::User, &sent(old, &json!({ "q1": "来年" }))),
        ];
        for covered in [None, Some(0)] {
            assert_eq!(shorten_answers(&mut msgs, covered, Uuid::nil()), None);
        }
        // 直前のカードにしか当てはまらない答えは短くする。
        msgs[3] = msg(Role::User, &sent(new, &json!({ "q1": "来年", "q2": "低" })));
        assert!(shorten_answers(&mut msgs, None, Uuid::nil()).is_some());
        assert_eq!(text_of(&msgs[3]), "[質問 2 問に回答] 時期=来年 / 予算=低");
        // 同じ回答に並んだカードのどちらにも当てはまる答えも、そのまま渡す。
        let both = format!("{old}\n\n{new}");
        assert_eq!(short_text(&both, "時期\n→ 来年"), None);
    }

    /// 選択肢の名前が `、` を含み、選び方が何通りにも読める複数選択は、決めつけない。
    #[test]
    fn ambiguous_multiple_choices_are_not_decided() {
        let card = "```ui\nask 確認\n? 点 multi\n- 費用\n- 速さ\n- 費用、速さ\n```";
        for picks in [json!(["費用", "速さ"]), json!(["費用、速さ"])] {
            assert_eq!(short(card, &json!({ "q1": picks })), None);
        }
        assert_eq!(
            short(card, &json!({ "q1": ["速さ"] })).unwrap(),
            "[質問 1 問に回答] 点=速さ"
        );
        // 自由記述も受けるなら、選択肢と同じ文でも括る。
        let other = card.replace("\n```", "\n- その他\n```");
        assert_eq!(
            short(&other, &json!({ "q1": ["費用、速さ"] })).unwrap(),
            "[質問 1 問に回答] 点=「費用、速さ」"
        );
    }

    /// 本文が違う答えは、短い形でも必ず違う（本文から読めることを、短い形で失わない）。
    #[test]
    fn different_answers_never_share_a_short_form() {
        let cards = [
            "```ui\nask 確認\n? 地域 任意\n- 回答なし\n- 国内\n? 時期 任意\n- 回答なし\n- 今年\n```",
            "```ui\nask 確認\n? 地域\n- 国内\n- 国内 / 時期=来年\n? 時期\n- 今年\n- 来年 / 時期=今年\n```",
            "```ui\nask 確認\n? 地域\n? 備考\n```",
            "```ui\nask 確認\n? a=「b」 / c\n- 甲\n- 乙\n? c\n- 甲\n- 乙\n```",
        ];
        let values = [
            json!(null),
            json!("回答なし"),
            json!("国内"),
            json!("今年"),
            json!("国内 / 時期=来年"),
            json!("来年 / 時期=今年"),
            json!("A"),
            json!("A」 / 備考=「B"),
            json!("B」 / 備考=「C"),
            json!("甲"),
        ];
        let mut kept = 0;
        for card in cards {
            let mut seen: HashMap<String, String> = HashMap::new();
            let content = [ContentBlock::Text { text: card.into() }];
            let block = crate::yui_actions::action_blocks(&content).remove(0);
            let action = yui::figure_actions(&block.figure).remove(0);
            for q1 in &values {
                for q2 in &values {
                    let input = json!({ "q1": q1, "q2": q2 });
                    let input = input.as_object().unwrap();
                    let check = yui::validate_action_values(&block.figure, "a1", input, "ja");
                    if !check.ok || check.values.is_empty() {
                        continue;
                    }
                    let text = crate::yui_actions::chat_text(&block.figure, &action, &check.values);
                    if let Some(short) = short_text(card, &text) {
                        kept += 1;
                        let before = seen.insert(short.clone(), text.clone());
                        assert!(before.is_none_or(|b| b == text), "{short}");
                    }
                }
            }
        }
        assert!(kept > 0);
    }

    /// 区切りの候補が多すぎる本文は、調べきらずにそのまま渡す。
    #[test]
    fn the_search_is_bounded() {
        let questions: Vec<String> = (0..7).map(|i| format!("? 問{i} 任意")).collect();
        let card = format!(
            "```ui\nask 確認\n{}\n? 最後\n- 甲\n- 乙\n```",
            questions.join("\n")
        );
        let quoted: Vec<String> = (0..300).map(|i| format!("問{}\n→ x", i % 7)).collect();
        let quoted = quoted.join("\n\n");
        assert_eq!(short_text(&card, &quoted), None);

        // 読み方が 1 通りでも、棄却した区切りの候補が多すぎれば調べきらない。
        let card = "```ui\nask 確認\n? 点 multi\n- 甲\n- 乙\n? 補足\n```";
        let answer = |n: usize| format!("点\n→ 甲\n\n補足\n→ 文{}", "\n\n補足\n→ 文".repeat(n));
        assert!(short_text(card, &answer(3)).is_some());
        assert_eq!(short_text(card, &answer(MAX_STEPS)), None);
    }

    /// 任意の質問だけのカードは、先頭や末尾を飛ばして答えられる。
    #[test]
    fn optional_questions_can_be_skipped_anywhere() {
        let card = "```ui\nask 確認\n? 時期 任意\n- 今年\n- 来年\n? 場所 任意\n- 東\n- 西\n? 予算 任意\n- 低\n- 高\n```";
        assert_eq!(
            short(card, &json!({ "q2": "西" })).unwrap(),
            "[質問 1 問に回答] 場所=西"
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

    /// 時刻や URL の `:` では切らず、自由記述を受ける複数選択の値は括る。
    #[test]
    fn colons_and_separators_do_not_change_the_meaning() {
        let card = "```ui\nask 確認\n? 会議は10:30開始でよいですか\n- はい\n- いいえ\n? 時期：いつ\n- 今年\n- 来年\n? 点 multi\n- 費用、手間\n- 速さ\n- その他\n```";
        let of = |q3: serde_json::Value| {
            short(card, &json!({ "q1": "はい", "q2": "今年", "q3": q3 })).unwrap()
        };
        let head = "[質問 3 問に回答] 会議は10:30開始でよいですか=はい / 時期=今年 / 点=";
        assert_eq!(
            of(json!(["費用、手間", "速さ"])),
            format!("{head}「費用、手間、速さ」")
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
            assert_eq!(short_text(card, text), None, "{text}");
        }
        let plan = "```ui\nplan 計画\n1. 調べる\n```";
        assert_eq!(short_text(plan, "この計画で進めてください。"), None);
        // 「その他」の無い複数選択に、選択肢に無い文は入らない。
        let multi = "```ui\nask 確認\n? 点 multi\n- 費用\n- 速さ\n```";
        assert_eq!(short_text(multi, "点\n→ 費用、安さ"), None);
        assert_eq!(
            short_text(multi, "点\n→ 費用、速さ").unwrap(),
            "[質問 1 問に回答] 点=費用、速さ"
        );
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
            assert!(texts[2].starts_with("[質問 2 問に回答] 地域=「東日本だけ」"));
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
