//! 数値のカード（`stat-value`）とグラフの値の、単位（`span.unit`）の書き方の検査。
//!
//! 描画は `stat-value` の数字を大きく、`unit` を小さく組む。`unit` の無い `stat-value`（「4時間30分」を素の文字で
//! 書くなど）は単位まで数字の大きさで組まれ、カードの幅を越えて 2 行に折れ、隣のカードと高さがずれる。
//! 「万」「億」だけの `unit` は、何を数えた数か（件・人・円）が読めない。どちらも AI の出力を差し戻すのに使う。

use crate::slide_templates::classed_tags;

/// 数える単位を付けずに書いてはいけない、桁だけの単位。
const BARE_MAGNITUDES: &[&str] = &["万", "億", "兆", "百万", "千万"];

/// 単位を `span.unit` で書く値の部品。`stat-value` だけは単位を省けない（数字だけのカードは描画が崩れる）。
const VALUE_CLASSES: &[&str] = &[
    "stat-value",
    "chart-value",
    "hbar-value",
    "line-value",
    "donut-value",
];

/// 値の単位の書き方の誤り。中身は値の文字（タグを除いたもの）。
#[derive(Debug, PartialEq, Eq)]
pub enum ValueUnitProblem {
    /// `stat-value` に `span.unit` が無い（または空）。
    NoUnit(String),
    /// `unit` の 1 つが「万」「億」「兆」などの桁だけ（`unit` はその中身）。
    BareMagnitude { value: String, unit: String },
}

fn has_class(class: &str, want: &str) -> bool {
    class
        .split(|c: char| c.is_ascii_whitespace())
        .any(|c| c == want)
}

/// 開始タグの後ろ（`from`）から、同じ名前の最初の閉じタグの前までを返す（閉じなければ終わりまで）。
/// 値の部品と `unit` は同じ名前のタグを入れ子にしないので、最初の閉じタグで足りる。
fn inner<'a>(html: &'a str, name: &str, from: usize) -> &'a str {
    let rest = &html[from..];
    let close = format!("</{}", name.to_ascii_lowercase());
    // ASCII だけを小文字にした写しは、元と同じ位置に同じ文字の境目を持つ。
    match rest.to_ascii_lowercase().find(&close) {
        Some(at) => &rest[..at],
        None => rest,
    }
}

/// タグを除いた文字（前後の空白を落とす）。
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
    // 空白だけの unit（&nbsp; を含む）は、無いのと同じに読む。
    out.replace("&nbsp;", " ").trim().to_string()
}

/// HTML の値の部品のうち、単位の書き方が誤っているものを出てきた順に返す。
pub fn value_unit_problems(html: &str) -> Vec<ValueUnitProblem> {
    let mut out = Vec::new();
    for tag in classed_tags(html) {
        let Some(kind) = VALUE_CLASSES.iter().find(|c| has_class(tag.class, c)) else {
            continue;
        };
        let body = inner(html, tag.name, tag.end);
        let units: Vec<String> = classed_tags(body)
            .into_iter()
            .filter(|unit| has_class(unit.class, "unit"))
            .map(|unit| text_of(inner(body, unit.name, unit.end)))
            .filter(|unit| !unit.is_empty())
            .collect();
        if units.is_empty() {
            if *kind == "stat-value" {
                out.push(ValueUnitProblem::NoUnit(text_of(body)));
            }
        } else if let Some(unit) = units
            .into_iter()
            .find(|u| BARE_MAGNITUDES.contains(&u.as_str()))
        {
            out.push(ValueUnitProblem::BareMagnitude {
                value: text_of(body),
                unit,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ValueUnitProblem::NoUnit;

    fn bare(value: &str, unit: &str) -> ValueUnitProblem {
        ValueUnitProblem::BareMagnitude {
            value: value.into(),
            unit: unit.into(),
        }
    }

    #[test]
    fn 数字と単位で書いた値は通す() {
        let html = r#"<div class="card"><p class="stat-value">3.9<span class="unit">点</span></p><p class="stat-label">満足度</p></div>
            <div class="card"><p class="stat-value">2<span class="unit">分</span>30<span class="unit">秒</span></p></div>
            <div class="chart-col"><p class="chart-value">4.2<span class="unit">万件</span></p></div>
            <p class="chart-value">4.2万件</p>
            <div class="donut-item"><p class="donut-value">38<span class="unit">%</span></p></div>"#;
        assert_eq!(value_unit_problems(html), []);
    }

    #[test]
    fn 単位の無い数値のカードを返す() {
        let html = r#"<p class="stat-value">4時間35分</p><p class="stat-value">完了</p><p class="stat-value">12<span class="unit"> </span></p><p class="stat-value">5<span class="unit">件</span></p>"#;
        assert_eq!(
            value_unit_problems(html),
            [
                NoUnit("4時間35分".into()),
                NoUnit("完了".into()),
                NoUnit("12".into())
            ]
        );
    }

    #[test]
    fn 桁だけの単位を返す() {
        let html = r#"<p class="stat-value">8.2<span class="unit">万</span></p><div class="hbar"><p class="hbar-value">12<span class="unit">億</span></p></div><p class="stat-value">8.2<span class="unit">万件</span></p><p class="stat-value">3<span class="unit">兆円</span></p>"#;
        assert_eq!(
            value_unit_problems(html),
            [bare("8.2万", "万"), bare("12億", "億")]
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
    }
}
