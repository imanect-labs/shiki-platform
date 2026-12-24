//! 数値のカード（`stat-value`）とグラフの値の、単位（`span.unit`）の書き方の検査。
//!
//! 描画は `stat-value` の数字を大きく、`unit` を小さく組む。`unit` の無い `stat-value`（「4時間30分」を素の文字で
//! 書くなど）は単位まで数字の大きさで組まれ、カードの幅を越えて 2 行に折れ、隣のカードと高さがずれる。
//! 「万」「億」だけの単位は、何を数えた数か（件・人・円）が読めない。どちらも AI の出力を差し戻すのに使う。

use std::borrow::Cow;
use std::collections::HashMap;

use agent_core::ToolError;

use crate::slide_templates::classed_tags;

/// 数える単位を付けずに書いてはいけない、桁だけの単位（長いものから並べる）。
const BARE_MAGNITUDES: &[&str] = &[
    "十万", "百万", "千万", "百億", "千億", "万", "億", "兆", "千", "百",
];

/// 万・億・兆に直す桁（「3.5百万円」は「350万円」、「1千億円」は「1,000億円」と書く）。
const ODD_MAGNITUDES: &[&str] = &["十万", "百万", "千万", "百億", "千億"];

/// 量ではなく番号を表す単位（「1201号室」「内線4410」）。番号は大小を比べる量ではないので、数値のカードにしない。
/// 「ロット」「階」「号」「番」は数える単位や大きさ・順位にもなる（8 ロット・3 階建て・500 号の絵・1 番）ので含めない。
const ID_UNITS: &[&str] = &[
    "号室", "号館", "号棟", "号機", "号車", "号線", "番線", "番地", "内線",
];

/// 幅の無い字（空の unit に紛れても見えない）。
const ZERO_WIDTH: &[char] = &['\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}'];

/// 単位を `span.unit` で書く値の部品。`stat-value` だけは単位を省けない（数字だけのカードは描画が崩れる）。
const VALUE_CLASSES: &[&str] = &[
    "stat-value",
    "chart-value",
    "hbar-value",
    "line-value",
    "donut-value",
];

/// 値の単位の書き方の誤り。中身は値の文字（タグを除いたもの）。
#[derive(Debug, PartialEq, Eq, Hash, Clone)]
pub enum ValueUnitProblem {
    /// `stat-value` に `span.unit` が無い（または空）。
    NoUnit(String),
    /// `stat-value` の `unit` の外に数字が無い（数で表せない内容を `unit` で包んだ）。
    NoNumber(String),
    /// `unit` の中に数字がある（「2」＋unit「分30秒」）。
    NumberInUnit(String),
    /// 1 つの値に中身のある `unit` が 2 つ以上あるか、`unit` の後ろにも数字がある（「4時間30分」を分けて書いた）。
    SplitUnit(String),
    /// `unit` の外で、数字の後ろに単位や語がある（「4時間」＋unit「35分」・「98」＋unit「%」＋「※」）。
    WordOutside(String),
    /// 単位が「万」「億」「兆」などの桁だけ（`unit` はその桁）。桁を `unit` の外に書いた値（「4.2万」＋unit「件」）も含む。
    BareMagnitude { value: String, unit: String },
    /// 単位に百万・千万などの桁がある（`unit` はその桁）。
    OddMagnitude { value: String, unit: String },
    /// `stat-value` の単位が部屋・内線などの番号の単位（`unit` はその単位）。
    IdUnit { value: String, unit: String },
}

pub(crate) fn has_class(class: &str, want: &str) -> bool {
    class
        .split(|c: char| c.is_ascii_whitespace())
        .any(|c| c == want)
}

/// コメントを除く（コメントの中のタグや閉じタグを読まない）。閉じないコメントは終わりまでを除く。
pub(crate) fn strip_comments(html: &str) -> Cow<'_, str> {
    if !html.contains("<!--") {
        return Cow::Borrowed(html);
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find("<!--") {
        out.push_str(&rest[..at]);
        rest = rest[at + 4..]
            .find("-->")
            .map_or("", |end| &rest[at + 4 + end + 3..]);
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// `lower[at..]` が名前 `name` で始まり、その直後で名前が終わるか（`</p` が `</pre>` に当たらない）。
fn names_tag(lower: &[u8], at: usize, name: &[u8]) -> bool {
    lower.get(at..).is_some_and(|rest| rest.starts_with(name))
        && lower
            .get(at + name.len())
            .is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))
}

/// `from` から `to` までで、開始タグ（名前 `name`）に対応する閉じタグの `<` の位置と、閉じタグの次の位置を返す。
/// 同じ名前のタグの入れ子は深さを数えて飛ばす。閉じなければ `to` で打ち切る。
pub(crate) fn close_of(lower: &[u8], name: &str, from: usize, to: usize) -> (usize, usize) {
    let name = name.to_ascii_lowercase();
    let name = name.as_bytes();
    let mut depth = 0usize;
    for i in from..to {
        if lower[i] != b'<' {
            continue;
        }
        if lower.get(i + 1) == Some(&b'/') && names_tag(lower, i + 2, name) {
            if depth == 0 {
                let after = lower[i..to]
                    .iter()
                    .position(|&b| b == b'>')
                    .map_or(to, |gt| i + gt + 1);
                return (i, after);
            }
            depth -= 1;
        } else if names_tag(lower, i + 1, name) {
            depth += 1;
        }
    }
    (to, to)
}

/// 空白・幅の無い字の文字参照（`&nbsp;`・`&#160;`・`&#8203;` など）を字に読み替える（空白だけの `unit` を空と見なすため）。
fn decode_blanks(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let entity = rest
            .char_indices()
            .take(12)
            .find(|&(_, c)| c == ';')
            .map(|(semi, _)| (&rest[1..semi], semi));
        let decoded = entity.and_then(|(name, semi)| {
            let c = match name {
                "nbsp" => Some('\u{a0}'),
                "ensp" => Some('\u{2002}'),
                "emsp" => Some('\u{2003}'),
                "thinsp" => Some('\u{2009}'),
                "zwnj" => Some('\u{200c}'),
                "zwj" => Some('\u{200d}'),
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .map(|hex| u32::from_str_radix(hex, 16))
                    .or_else(|| name.strip_prefix('#').map(str::parse::<u32>))
                    .and_then(Result::ok)
                    .and_then(char::from_u32)
                    .filter(|c| c.is_whitespace() || ZERO_WIDTH.contains(c)),
            };
            c.map(|c| (c, semi))
        });
        if let Some((c, semi)) = decoded {
            out.push(c);
            rest = &rest[semi + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// タグを除いた文字（空白の文字参照を空白に読み、幅の無い字と前後の空白を落とす）。
pub(crate) fn text_of(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    decode_blanks(&out)
        .chars()
        .filter(|c| !ZERO_WIDTH.contains(c))
        .collect::<String>()
        .trim()
        .to_string()
}

/// `unit` の外で、数字の後ろに数の字（桁区切り・小数点・範囲や比の記号）でない字があるか（「4時間」＋unit「35分」）。
/// 数字の前の字（「約」「+」「▲」など）は読まない。
fn word_after_number(text: &str) -> bool {
    text.chars()
        .skip_while(|c| !is_digit(*c))
        .any(|c| !(is_digit(c) || c.is_whitespace() || ".,，．:：/／~〜～-−–‐—ー".contains(c)))
}

fn has_digit(text: &str) -> bool {
    text.chars().any(is_digit)
}

/// 数字の後ろに百万・千万などの桁がある（「1千万円」）。
fn odd_magnitude(text: &str) -> Option<&'static str> {
    ODD_MAGNITUDES.iter().copied().find(|m| {
        text.match_indices(m)
            .any(|(at, _)| text[..at].chars().next_back().is_some_and(is_digit))
    })
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

/// 値の部品 1 つの中身（`body`）を読む。`lower` は `body` の ASCII だけを小文字にした写し（同じ位置に同じ境目を持つ）。
fn check_value(kind: &str, body: &str, lower: &[u8]) -> Option<ValueUnitProblem> {
    use ValueUnitProblem as P;
    let value = text_of(body);
    let mut units: Vec<String> = Vec::new();
    // unit の外の文字。最初の中身のある unit の前と後ろに分ける。
    let (mut before, mut after) = (String::new(), String::new());
    let mut cut = 0;
    for unit in classed_tags(body) {
        // unit の中の unit は外側の unit の中身として読む。
        if unit.start < cut || !has_class(unit.class, "unit") {
            continue;
        }
        let (close, next) = close_of(lower, unit.name, unit.end, body.len());
        let outside = if units.is_empty() {
            &mut before
        } else {
            &mut after
        };
        outside.push_str(&body[cut..unit.start]);
        let text = text_of(&body[unit.end..close]);
        if !text.is_empty() {
            units.push(text);
        }
        cut = next;
    }
    if units.is_empty() {
        &mut before
    } else {
        &mut after
    }
    .push_str(&body[cut..]);
    let (before, after) = (text_of(&before), text_of(&after));

    if let Some(unit) = units.iter().find(|u| BARE_MAGNITUDES.contains(&u.as_str())) {
        let unit = unit.clone();
        return Some(P::BareMagnitude { value, unit });
    }
    if let Some(m) = units
        .iter()
        .find_map(|u| ODD_MAGNITUDES.iter().find(|m| u.starts_with(**m)))
    {
        let unit = (*m).to_string();
        return Some(P::OddMagnitude { value, unit });
    }
    if units.iter().any(|u| has_digit(u)) {
        return Some(P::NumberInUnit(value));
    }
    if units.is_empty() {
        if kind == "stat-value" {
            return Some(P::NoUnit(value));
        }
        // 単位を span に分けずに書いたグラフの値も、桁で止めたり百万・千万で書いたりしていれば返す（「12億」）。
        if !has_digit(&value) {
            return None;
        }
        if let Some(m) = BARE_MAGNITUDES.iter().find(|m| value.ends_with(**m)) {
            let unit = (*m).to_string();
            return Some(P::BareMagnitude { value, unit });
        }
        return odd_magnitude(&value).map(|m| P::OddMagnitude {
            unit: m.to_string(),
            value,
        });
    }
    // 番号の単位は、数字の前に書いた形（unit「内線」＋4410）も数字の無い値ではなく番号として返す。
    if let Some(unit) = units
        .first()
        .filter(|u| kind == "stat-value" && units.len() == 1 && ID_UNITS.contains(&u.as_str()))
    {
        let unit = unit.clone();
        return Some(P::IdUnit { value, unit });
    }
    if kind == "stat-value" && !has_digit(&before) {
        return Some(P::NoNumber(value));
    }
    if units.len() > 1 || has_digit(&after) {
        return Some(P::SplitUnit(value));
    }
    // 「4.2万」＋unit「件」は、桁を unit の外に書いた値として返す（直し方は桁だけの unit と同じ）。
    if let Some(m) = BARE_MAGNITUDES
        .iter()
        .find(|m| has_digit(&before) && before.ends_with(**m))
    {
        let unit = (*m).to_string();
        return Some(P::BareMagnitude { value, unit });
    }
    (word_after_number(&before) || !after.is_empty()).then_some(P::WordOutside(value))
}

/// HTML の値の部品のうち、単位の書き方が誤っているものを出てきた順に返す。
pub fn value_unit_problems(html: &str) -> Vec<ValueUnitProblem> {
    let html = strip_comments(html);
    let html = html.as_ref();
    let lower = html.to_ascii_lowercase();
    let lower = lower.as_bytes();
    let tags = classed_tags(html);
    let values: Vec<_> = tags
        .iter()
        .filter_map(|tag| {
            VALUE_CLASSES
                .iter()
                .find(|c| has_class(tag.class, c))
                .map(|kind| (*kind, tag))
        })
        .collect();
    let mut out = Vec::new();
    for (i, (kind, tag)) in values.iter().enumerate() {
        // 値の部品は入れ子にしないので、閉じない値も次の値の部品の手前で打ち切る（全体を何度も読まない）。
        let limit = values
            .get(i + 1)
            .map_or(html.len(), |(_, next)| next.start)
            .max(tag.end);
        let (close, _) = close_of(lower, tag.name, tag.end, limit);
        if let Some(problem) = check_value(kind, &html[tag.end..close], &lower[tag.end..close]) {
            out.push(problem);
        }
    }
    out
}

/// スライドごとの単位の書き方の誤り。左はどのスライドか（「slides の 2 枚目」など、差し戻しの文言に添える）。
pub(crate) type LabeledProblems = Vec<(String, ValueUnitProblem)>;

/// ツールに渡された HTML を描画と同じくサニタイズしてから検査する（閉じ忘れた p は次の p で閉じ、消える要素は読まない）。
pub(crate) fn value_problems<'a>(
    htmls: impl IntoIterator<Item = (String, &'a str)>,
) -> LabeledProblems {
    htmls
        .into_iter()
        .flat_map(|(label, html)| {
            value_unit_problems(&collab::slide::sanitize_html(html))
                .into_iter()
                .map(move |problem| (label.clone(), problem))
        })
        .collect()
}

/// 編集の誤りのうち、編集前のデッキ（正規化 JSON・サニタイズ済み）に無かったものだけを残す。人が作ったスライドの
/// 移動（削除と挿入）・複製・書き戻しは、エディタで置いた単位の無い値をそのまま運ぶので差し戻さない。
/// 誤りの種類と値の文字ごとに数え、デッキにある数を越えた分だけを新しい誤りとする（AI が人のカードの数値を
/// 書き換えた値は新しい誤りになる）。デッキが読めなければ見つけた誤りをすべて残す。
pub(crate) fn new_problems(found: LabeledProblems, deck_json: &str) -> LabeledProblems {
    let deck: serde_json::Value = serde_json::from_str(deck_json).unwrap_or_default();
    let mut existing: HashMap<ValueUnitProblem, usize> = HashMap::new();
    for html in deck["slides"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|slide| slide["html"].as_str())
    {
        for problem in value_unit_problems(html) {
            *existing.entry(problem).or_default() += 1;
        }
    }
    found
        .into_iter()
        .filter(|(_, problem)| match existing.get_mut(problem) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

/// 誤りの種類ごとの差し戻しの文言（`{}` に該当する値を並べる）。
const MESSAGES: [&str; 8] = [
    "単位（span.unit）が無いか空の stat-value があります: {}。数字と <span class=\"unit\">単位</span> で書いてください\
     （数で表せない内容は stat-value にせず、見出しや本文に書きます）。",
    "数字の無い stat-value があります: {}。数で表せない内容は stat-value にせず、見出しや本文に書きます。",
    "unit の中に数字がある値があります: {}。数字は unit の外に書き、unit には単位だけを入れます\
     （時間は 1 つの単位にまとめる。1時間30分 なら 90<span class=\"unit\">分</span>）。",
    "数字か unit を 2 つ以上に分けた値があります: {}。1 つの数字と 1 つの unit にまとめてください\
     （1時間30分 なら 90<span class=\"unit\">分</span>）。",
    "unit の外の数字の後ろに字がある値があります: {}。unit の外には数字だけを書き、単位は 1 つの unit に入れ、\
     注記や語は stat-label か本文に書きます。",
    "単位が桁だけの値があります（桁を unit の外に書いた値を含む）: {}。桁と何を数えた数かを 1 つの unit に入れてください\
     （4.2<span class=\"unit\">万件</span>・3<span class=\"unit\">億円</span>。億と万を混ぜない）。",
    "百万・千万などの桁で書いた値があります: {}。万・億に直してください\
     （3.5百万円 なら 350<span class=\"unit\">万円</span>、1千億円 なら 1,000<span class=\"unit\">億円</span>）。",
    "部屋・内線などの番号を数値のカードにした値があります: {}。番号は比べる量ではないので stat-value にせず、\
     本文・箇条・表に依頼の書き方のまま書きます（1201号室・内線4410。桁区切りのカンマを入れない）。",
];

/// 数値のカードとグラフの値の単位の書き方が誤っていれば差し戻す。`unit` の無い `stat-value` は単位まで数字の
/// 大きさで組まれてカードの幅を越えて折れ、「万」「億」だけの単位は何を数えた数かが読めない。
pub(crate) fn reject_value_units(problems: LabeledProblems) -> Result<(), ToolError> {
    const MAX_SHOWN: usize = 5;
    const MAX_CHARS: usize = 20;
    let short = |label: &str, text: &str| match text.char_indices().nth(MAX_CHARS) {
        Some((at, _)) => format!("{label}の「{}…」", &text[..at]),
        None => format!("{label}の「{text}」"),
    };
    let mut groups: [Vec<String>; 8] = Default::default();
    for (label, problem) in problems {
        let (group, item) = match problem {
            ValueUnitProblem::NoUnit(text) => (0, short(&label, &text)),
            ValueUnitProblem::NoNumber(text) => (1, short(&label, &text)),
            ValueUnitProblem::NumberInUnit(text) => (2, short(&label, &text)),
            ValueUnitProblem::SplitUnit(text) => (3, short(&label, &text)),
            ValueUnitProblem::WordOutside(text) => (4, short(&label, &text)),
            ValueUnitProblem::BareMagnitude { value, unit } => {
                (5, format!("{}（桁が「{unit}」）", short(&label, &value)))
            }
            ValueUnitProblem::OddMagnitude { value, unit } => {
                (6, format!("{}（桁が「{unit}」）", short(&label, &value)))
            }
            ValueUnitProblem::IdUnit { value, unit } => {
                (7, format!("{}（単位が「{unit}」）", short(&label, &value)))
            }
        };
        groups[group].push(item);
    }
    let msgs: Vec<String> = groups
        .iter()
        .zip(MESSAGES)
        .filter(|(items, _)| !items.is_empty())
        .map(|(items, message)| {
            let mut shown = items[..items.len().min(MAX_SHOWN)].join("・");
            if items.len() > MAX_SHOWN {
                shown = format!("{shown} ほか {} 個", items.len() - MAX_SHOWN);
            }
            message.replacen("{}", &shown, 1)
        })
        .collect();
    if msgs.is_empty() {
        Ok(())
    } else {
        Err(ToolError::Invalid(msgs.concat()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ValueUnitProblem::{NoNumber, NoUnit, NumberInUnit, SplitUnit, WordOutside};

    fn odd(value: &str, unit: &str) -> ValueUnitProblem {
        ValueUnitProblem::OddMagnitude {
            value: value.into(),
            unit: unit.into(),
        }
    }

    fn bare(value: &str, unit: &str) -> ValueUnitProblem {
        ValueUnitProblem::BareMagnitude {
            value: value.into(),
            unit: unit.into(),
        }
    }

    #[test]
    fn 数字と単位で書いた値は通す() {
        let html = r#"<div class="card"><p class="stat-value">3.9<span class="unit">点</span></p><p class="stat-label">満足度</p></div>
            <div class="card"><p class="stat-value">１２<span class="unit">&nbsp;件</span></p></div>
            <div class="chart-col"><p class="chart-value">4.2<span class="unit">万件</span></p></div>
            <p class="chart-value">4.2万件</p><p class="hbar-value">35</p><p class="line-value">A&amp;B</p>
            <div class="donut-item"><p class="donut-value">38<span class="unit">%</span></p></div>"#;
        assert_eq!(value_unit_problems(html), []);
    }

    #[test]
    fn 単位の無い数値のカードを返す() {
        let html = r#"<p class="stat-value">4時間35分</p><p class="stat-value">完了</p><p class="stat-value">12<span class="unit"> </span></p><p class="stat-value">5<span class="unit">件</span></p><p class="stat-value">7<span class="unit">&#160;&ensp;&#x3000;</span></p><p class="stat-value">8<span class="unit">&#8203;&zwnj;</span></p>"#;
        assert_eq!(
            value_unit_problems(html),
            [
                NoUnit("4時間35分".into()),
                NoUnit("完了".into()),
                NoUnit("12".into()),
                NoUnit("7".into()),
                NoUnit("8".into())
            ]
        );
        assert_eq!(
            value_unit_problems(
                "<p class=\"stat-value\">9<span class=\"unit\">\u{200b}</span></p>"
            ),
            [NoUnit("9".into())]
        );
    }

    /// 数で表せない内容を unit で包んだ値・unit の中の数字・2 つに分けた数字や unit・unit の外の語を返す。
    #[test]
    fn 数の無い値と分けた単位を返す() {
        let html = r#"<p class="stat-value"><span class="unit">完了</span></p><p class="stat-value"><span class="unit">98%</span></p><p class="stat-value">4時間<span class="unit">35分</span></p><p class="stat-value">2<span class="unit">分30秒</span></p><p class="stat-value">2<span class="unit">分</span>30<span class="unit">秒</span></p><p class="chart-value">1<span class="unit">時間</span>30<span class="unit">分</span></p><p class="stat-value">2<span class="unit">分</span>30<span class="unit"></span></p><p class="stat-value">98<span class="unit">%</span>※</p><p class="stat-value">3億4,560<span class="unit">万円</span></p><p class="stat-value">42→17<span class="unit">時間</span></p>"#;
        assert_eq!(
            value_unit_problems(html),
            [
                NoNumber("完了".into()),
                NumberInUnit("98%".into()),
                NumberInUnit("4時間35分".into()),
                NumberInUnit("2分30秒".into()),
                SplitUnit("2分30秒".into()),
                SplitUnit("1時間30分".into()),
                SplitUnit("2分30".into()),
                WordOutside("98%※".into()),
                WordOutside("3億4,560万円".into()),
                WordOutside("42→17時間".into())
            ]
        );
        let ok = r#"<p class="stat-value">約1,250.5<span class="unit">件</span></p><p class="stat-value">+12 / 15<span class="unit">点</span></p><p class="stat-value">3ー5<span class="unit">年</span></p><p class="stat-value">▲0.8<span class="unit">pt</span></p>"#;
        assert_eq!(value_unit_problems(ok), []);
    }

    #[test]
    fn 桁だけの単位を返す() {
        let html = r#"<p class="stat-value">8.2<span class="unit">万</span></p><div class="hbar"><p class="hbar-value">12<span class="unit">億</span></p></div><p class="stat-value">8.2<span class="unit">万件</span></p><p class="stat-value">3<span class="unit">兆円</span></p><p class="stat-value">9<span class="unit">千</span></p><p class="hbar-value">12億</p><p class="chart-value">3千万</p><p class="stat-value">4.2万<span class="unit">件</span></p><p class="stat-value">3.5<span class="unit">百万円</span></p><p class="chart-value">1千万円</p><p class="hbar-value">2,000万円</p>"#;
        assert_eq!(
            value_unit_problems(html),
            [
                bare("8.2万", "万"),
                bare("12億", "億"),
                bare("9千", "千"),
                bare("12億", "億"),
                bare("3千万", "千万"),
                bare("4.2万件", "万"),
                odd("3.5百万円", "百万"),
                odd("1千万円", "千万")
            ]
        );
    }

    /// 数える単位を unit の外や別の unit に書いても、桁だけの unit として返す（unit の中身を添える）。
    #[test]
    fn 桁と数える単位を分けた値も返す() {
        let html = r#"<p class="stat-value">5<span class="unit">万</span>人</p><p class="stat-value">5<span class="unit">万</span><span class="unit">件</span></p><p class="chart-value">2<span class="unit">千万</span></p><p class="stat-value">5<span class="unit">&nbsp;</span></p>"#;
        assert_eq!(
            value_unit_problems(html),
            [
                bare("5万人", "万"),
                bare("5万件", "万"),
                bare("2千万", "千万"),
                NoUnit("5".into())
            ]
        );
    }

    /// 1 つのタグに class が 2 つあれば、描画（サニタイズ）と同じく先の値を読む。
    #[test]
    fn 重ねたclass属性は先の値を読む() {
        let html = r#"<p class="stat-label" class="stat-value">7</p><p class="stat-value" class="x">7</p>"#;
        assert_eq!(value_unit_problems(html), [NoUnit("7".into())]);
    }

    #[test]
    fn クラスの並びや大文字のタグでも読む() {
        let html = r#"<P CLASS="stat-value dim">7</P><p class='stat-value'>7<SPAN class="unit">万</SPAN></p>"#;
        assert_eq!(
            value_unit_problems(html),
            [NoUnit("7".into()), bare("7万", "万")]
        );
    }

    #[test]
    fn 値の部品の外の_unit_と本文の文字は読まない() {
        let html = r#"<p class="stat-label">単位は<span class="unit">万</span></p><p>class="stat-value" と書く</p><p class="stat-values">x</p>"#;
        assert_eq!(value_unit_problems(html), []);
    }

    /// 閉じタグは名前の切れ目まで見て（`</p` は `</pre>` ではない）、同じ名前の入れ子は深さを数える。
    #[test]
    fn 閉じタグを名前の切れ目と入れ子で探す() {
        let ok = [
            r#"<p class="stat-value">9<pre></pre><span class="unit">件</span></p>"#,
            r#"<p class="stat-value">9<u class="unit">万<ul></ul>件</u></p>"#,
            r#"<span class="stat-value"><span>9</span><span class="unit">件</span></span>"#,
            r#"<div class="stat-value"><div>9</div><span class="unit">件</span></div>"#,
            r#"<p class="stat-value">9<span class="unit"><span>万</span>件</span></p>"#,
        ];
        for html in ok {
            assert_eq!(value_unit_problems(html), [], "{html}");
        }
    }

    #[test]
    fn コメントの中は読まない() {
        assert_eq!(
            value_unit_problems(
                r#"<p class="stat-value">9<!-- </p> --><span class="unit">件</span></p>"#
            ),
            []
        );
        assert_eq!(
            value_unit_problems(
                r#"<p class="stat-value">9<!-- <span class="unit">件</span> --></p><!-- 閉じない"#
            ),
            [NoUnit("9".into())]
        );
    }

    #[test]
    fn 閉じないタグでも落ちない() {
        assert_eq!(
            value_unit_problems(r#"<p class="stat-value">12<span class="unit">万"#),
            [bare("12万", "万")]
        );
        assert_eq!(
            value_unit_problems(r#"<p class="stat-value">"#),
            [NoUnit(String::new())]
        );
        // 閉じない引用符は本文の終わりまでを値として読む（中身は空）。
        assert_eq!(
            value_unit_problems(r#"<p class="stat-value"#),
            [NoUnit(String::new())]
        );
        // 閉じない値は次の値の部品の手前で打ち切る。
        let many = r#"<p class="stat-value">1"#.repeat(3);
        assert_eq!(value_unit_problems(&many), vec![NoUnit("1".into()); 3]);
    }

    /// 閉じない値の部品が続いても、全体を値ごとに読み直さない（二乗にならない）。
    #[test]
    fn 閉じない値が多くても速い() {
        let many = r#"<p class="stat-value">1"#.repeat(20_000);
        let started = std::time::Instant::now();
        assert_eq!(value_unit_problems(&many).len(), 20_000);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    fn labeled(htmls: &[&str]) -> LabeledProblems {
        value_problems(
            htmls
                .iter()
                .enumerate()
                .map(|(i, html)| (format!("slides の {} 枚目", i + 1), *html)),
        )
    }

    /// 誤りを種類ごとの文言にまとめ、何枚目かを添えて差し戻す。
    #[test]
    fn 数値の単位の誤りを差し戻す() {
        let ok = r#"<p class="stat-value">90<span class="unit">分</span></p><p class="hbar-value">3<span class="unit">億円</span></p>"#;
        assert!(reject_value_units(labeled(&[ok])).is_ok());

        let no_unit = r#"<p class="stat-value">1時間30分</p>"#;
        let bare = r#"<p class="chart-value">7.5<span class="unit">万</span></p>"#;
        let other = r#"<p class="stat-value"><span class="unit">完了</span></p><p class="stat-value">2<span class="unit">分</span>30<span class="unit">秒</span></p><p class="stat-value">3.5<span class="unit">百万円</span></p>"#;
        let Err(ToolError::Invalid(m)) = reject_value_units(labeled(&[no_unit, bare, other]))
        else {
            panic!("差し戻されない");
        };
        for part in [
            "slides の 1 枚目の「1時間30分」",
            "slides の 2 枚目の「7.5万」（桁が「万」）",
            "<span class=\"unit\">万件</span>",
            "数字の無い stat-value があります: slides の 3 枚目の「完了」",
            "2 つ以上に分けた値があります: slides の 3 枚目の「2分30秒」",
            "百万・千万などの桁で書いた値があります: slides の 3 枚目の「3.5百万円」（桁が「百万」）",
        ] {
            assert!(m.contains(part), "{part}: {m}");
        }

        let many: String = (0..7)
            .map(|n| format!("<p class=\"stat-value\">{n}</p>"))
            .collect();
        let long = format!("<p class=\"stat-value\">{}</p>", "あ".repeat(30));
        let Err(ToolError::Invalid(m)) =
            reject_value_units(labeled(&[many.as_str(), long.as_str()]))
        else {
            panic!("差し戻されない");
        };
        assert!(m.contains("slides の 1 枚目の「4」 ほか 3 個"), "{m}");
        assert!(!m.contains("「5」"), "{m}");
        let Err(ToolError::Invalid(m)) = reject_value_units(labeled(&[long.as_str()])) else {
            panic!("差し戻されない");
        };
        assert!(m.contains(&format!("「{}…」", "あ".repeat(20))), "{m}");
        assert!(!m.contains(&"あ".repeat(21)), "{m}");
    }

    /// 部屋・内線などの番号を単位にした数値のカードは差し戻す（単位を数字の前に書いた形も）。数える単位や大きさ・順位
    /// （ロット・階建て・号・番）とグラフの値は通す。
    #[test]
    fn 番号を数値のカードにした値を差し戻す() {
        let id = |value: &str, unit: &str| ValueUnitProblem::IdUnit {
            value: value.into(),
            unit: unit.into(),
        };
        let html = r#"<div class="card"><p class="stat-value">1201<span class="unit">号室</span></p></div>
            <div class="card"><p class="stat-value">4,410<span class="unit"> 内線 </span></p></div>
            <div class="card"><p class="stat-value">3<span class="unit">号機</span></p></div>
            <div class="card"><p class="stat-value"><span class="unit">内線</span>2275</p></div>"#;
        assert_eq!(
            value_unit_problems(html),
            [
                id("1201号室", "号室"),
                id("4,410 内線", "内線"),
                id("3号機", "号機"),
                id("内線2275", "内線")
            ]
        );
        let counts = r#"<p class="stat-value">8<span class="unit">ロット</span></p>
            <p class="stat-value">3<span class="unit">階建て</span></p>
            <p class="stat-value">12<span class="unit">番目</span></p>
            <p class="stat-value">500<span class="unit">号</span></p>
            <p class="stat-value">1<span class="unit">番</span></p>
            <p class="chart-value">2<span class="unit">号</span></p>"#;
        assert!(value_unit_problems(counts).is_empty());

        let Err(ToolError::Invalid(m)) = reject_value_units(labeled(&[html])) else {
            panic!("差し戻されない");
        };
        assert!(
            m.contains("番号を数値のカードにした値があります: slides の 1 枚目の「1201号室」（単位が「号室」）"),
            "{m}"
        );
        assert!(m.contains("カンマを入れない"), "{m}");
    }

    /// 検査はサニタイズした HTML に掛ける（閉じ忘れた p は次の p で閉じ、消える要素の中は読まない）。
    #[test]
    fn サニタイズした形で検査する() {
        let html = r#"<p class="stat-value">98<span class="unit">%</span><p class="stat-label">顧客満足度</p><script><p class="stat-value">x</p></script>"#;
        assert!(labeled(&[html]).is_empty());
    }

    /// 編集は、編集前のデッキに無かった誤りだけを差し戻す。人が置いた単位の無い値を運ぶ移動・複製・書き戻しは通す。
    #[test]
    fn 編集はデッキに無かった単位の誤りだけを差し戻す() {
        let human = r#"<section class="layout-content"><div class="cols"><div class="card"><p class="stat-value">100%</p></div></div></section>"#;
        let deck = serde_json::json!({
            "version": 1,
            "meta": {},
            "slides": [
                { "id": "s1", "html": collab::slide::sanitize_html(human) },
                { "id": "s2", "html": "<p>x</p>" }
            ]
        })
        .to_string();
        let found = labeled(&[human]);
        assert_eq!(found.len(), 1);
        assert!(new_problems(found, &deck).is_empty());

        // 置換で新しく書いた誤りは差し戻し、人のスライドの複製は通す。2 枚目の複製は元の数を越えるので差し戻す。
        let rewritten =
            r#"<section class="layout-content"><p class="stat-value">4時間35分</p></section>"#;
        let left = new_problems(labeled(&[rewritten, human, human]), &deck);
        assert_eq!(
            left,
            [
                (
                    "slides の 1 枚目".to_string(),
                    ValueUnitProblem::NoUnit("4時間35分".into())
                ),
                (
                    "slides の 3 枚目".to_string(),
                    ValueUnitProblem::NoUnit("100%".into())
                )
            ]
        );

        // デッキが読めない形でも、見つけた誤りはそのまま差し戻す（fail-closed）。
        assert_eq!(new_problems(labeled(&[human]), "not json").len(), 1);
    }
}
