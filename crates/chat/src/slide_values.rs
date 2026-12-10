//! 数値のカード（`stat-value`）とグラフの値の、単位（`span.unit`）の書き方の検査。
//!
//! 描画は `stat-value` の数字を大きく、`unit` を小さく組む。`unit` の無い `stat-value`（「4時間30分」を素の文字で
//! 書くなど）は単位まで数字の大きさで組まれ、カードの幅を越えて 2 行に折れ、隣のカードと高さがずれる。
//! 「万」「億」だけの単位は、何を数えた数か（件・人・円）が読めない。どちらも AI の出力を差し戻すのに使う。

use std::borrow::Cow;

use crate::slide_templates::classed_tags;

/// 数える単位を付けずに書いてはいけない、桁だけの単位（長いものから並べる）。
const BARE_MAGNITUDES: &[&str] = &[
    "十万", "百万", "千万", "百億", "千億", "万", "億", "兆", "千", "百",
];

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
    /// 1 つの値に中身のある `unit` が 2 つ以上ある（「4時間30分」を分けて書いた）。
    SplitUnit(String),
    /// 単位が「万」「億」「兆」などの桁だけ（`unit` はその桁）。
    BareMagnitude { value: String, unit: String },
}

fn has_class(class: &str, want: &str) -> bool {
    class
        .split(|c: char| c.is_ascii_whitespace())
        .any(|c| c == want)
}

/// コメントを除く（コメントの中のタグや閉じタグを読まない）。閉じないコメントは終わりまでを除く。
fn strip_comments(html: &str) -> Cow<'_, str> {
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
fn close_of(lower: &[u8], name: &str, from: usize, to: usize) -> (usize, usize) {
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

/// 空白の文字参照（`&nbsp;`・`&#160;` など）を空白の字に読み替える（空白だけの `unit` を空と見なすため）。
fn decode_spaces(text: &str) -> Cow<'_, str> {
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
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .map(|hex| u32::from_str_radix(hex, 16))
                    .or_else(|| name.strip_prefix('#').map(str::parse::<u32>))
                    .and_then(Result::ok)
                    .and_then(char::from_u32)
                    .filter(|c| c.is_whitespace()),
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

/// タグを除いた文字（空白の文字参照を空白に読み、前後の空白を落とす）。
fn text_of(html: &str) -> String {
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
    decode_spaces(&out).trim().to_string()
}

/// `unit` の外で、数字の後ろに数の字（桁区切り・小数点・範囲や比の記号）でない字があるか（「4時間」＋unit「35分」）。
/// 数字の前の字（「約」「+」「▲」など）は読まない。
fn word_after_number(text: &str) -> bool {
    text.chars()
        .skip_while(|c| !c.is_ascii_digit() && !('０'..='９').contains(c))
        .any(|c| {
            !(c.is_ascii_digit()
                || ('０'..='９').contains(&c)
                || c.is_whitespace()
                || ".,，．:：/／~〜～-−–".contains(c))
        })
}

fn has_digit(text: &str) -> bool {
    text.chars()
        .any(|c| c.is_ascii_digit() || ('０'..='９').contains(&c))
}

/// 値の部品 1 つの中身（`body`）を読む。`lower` は `body` の ASCII だけを小文字にした写し（同じ位置に同じ境目を持つ）。
fn check_value(kind: &str, body: &str, lower: &[u8]) -> Option<ValueUnitProblem> {
    let value = text_of(body);
    let mut units = Vec::new();
    let mut outside = String::new();
    let mut cut = 0;
    for unit in classed_tags(body) {
        // unit の中の unit は外側の unit の中身として読む。
        if unit.start < cut || !has_class(unit.class, "unit") {
            continue;
        }
        let (close, after) = close_of(lower, unit.name, unit.end, body.len());
        outside.push_str(&body[cut..unit.start]);
        let text = text_of(&body[unit.end..close]);
        if !text.is_empty() {
            units.push(text);
        }
        cut = after;
    }
    outside.push_str(&body[cut..]);

    if let Some(unit) = units.iter().find(|u| BARE_MAGNITUDES.contains(&u.as_str())) {
        return Some(ValueUnitProblem::BareMagnitude {
            unit: unit.clone(),
            value,
        });
    }
    match units.len() {
        0 if kind == "stat-value" => Some(ValueUnitProblem::NoUnit(value)),
        // 単位を span に分けずに書いたグラフの値も、桁で止めていれば返す（「12億」）。
        0 => BARE_MAGNITUDES
            .iter()
            .find(|m| has_digit(&value) && value.ends_with(*m))
            .map(|m| ValueUnitProblem::BareMagnitude {
                unit: (*m).to_string(),
                value,
            }),
        _ if kind == "stat-value" && !has_digit(&text_of(&outside)) => {
            Some(ValueUnitProblem::NoNumber(value))
        }
        1 if !word_after_number(&text_of(&outside)) => None,
        _ => Some(ValueUnitProblem::SplitUnit(value)),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use ValueUnitProblem::{NoNumber, NoUnit, SplitUnit};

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
        let html = r#"<p class="stat-value">4時間35分</p><p class="stat-value">完了</p><p class="stat-value">12<span class="unit"> </span></p><p class="stat-value">5<span class="unit">件</span></p><p class="stat-value">7<span class="unit">&#160;&ensp;&#x3000;</span></p>"#;
        assert_eq!(
            value_unit_problems(html),
            [
                NoUnit("4時間35分".into()),
                NoUnit("完了".into()),
                NoUnit("12".into()),
                NoUnit("7".into())
            ]
        );
    }

    /// 数で表せない内容を unit で包んでも、時間を 2 つの unit に分けても返す。
    #[test]
    fn 数の無い値と分けた単位を返す() {
        let html = r#"<p class="stat-value"><span class="unit">完了</span></p><p class="stat-value">4時間<span class="unit">35分</span></p><p class="stat-value">2<span class="unit">分</span>30<span class="unit">秒</span></p><p class="chart-value">1<span class="unit">時間</span>30<span class="unit">分</span></p><p class="stat-value">約1,250.5<span class="unit">件</span></p><p class="stat-value">+12 / 15<span class="unit">点</span></p>"#;
        assert_eq!(
            value_unit_problems(html),
            [
                NoNumber("完了".into()),
                SplitUnit("4時間35分".into()),
                SplitUnit("2分30秒".into()),
                SplitUnit("1時間30分".into())
            ]
        );
    }

    #[test]
    fn 桁だけの単位を返す() {
        let html = r#"<p class="stat-value">8.2<span class="unit">万</span></p><div class="hbar"><p class="hbar-value">12<span class="unit">億</span></p></div><p class="stat-value">8.2<span class="unit">万件</span></p><p class="stat-value">3<span class="unit">兆円</span></p><p class="stat-value">9<span class="unit">千</span></p><p class="hbar-value">12億</p><p class="chart-value">3千万</p>"#;
        assert_eq!(
            value_unit_problems(html),
            [
                bare("8.2万", "万"),
                bare("12億", "億"),
                bare("9千", "千"),
                bare("12億", "億"),
                bare("3千万", "千万")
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
}
