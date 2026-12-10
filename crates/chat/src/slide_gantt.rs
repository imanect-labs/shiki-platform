//! 工程表（`gantt`）の目盛りの検査。
//!
//! 目盛りの行（`gantt-scale`）の時期のセルの長さ（`span-N`）が混ざると（3カ月の列の隣に 4カ月の列など）、
//! 列の幅は同じなのに表す期間が違い、棒の長さで期間を比べられなくなる。AI の出力を差し戻すのに使う。

use std::collections::HashMap;

use crate::slide_templates::classed_tags;
use crate::slide_values::{close_of, has_class, strip_comments, text_of};

/// 目盛りのセルの長さ（`span-N`。無ければ 1）。
fn span_of(class: &str) -> Option<u32> {
    let mut span = None;
    let mut placed = false;
    for token in class.split(|c: char| c.is_ascii_whitespace()) {
        if let Some(n) = token.strip_prefix("span-") {
            span = n.parse().ok();
            placed = true;
        } else if token.starts_with("from-") {
            placed = true;
        }
    }
    // from/span の無いセルは目盛りの時期ではない（年の行の外の字など）ので数えない。
    placed.then_some(span.unwrap_or(1))
}

/// 時期の字が表す月数（「4月」は 1、「11〜2月」は 4）。「2026年」の前置きは読み飛ばし、月で書いていない字
/// （Q1・上期など）は読まない。
fn months_of(text: &str) -> Option<u32> {
    let month = |s: &str| -> Option<u32> {
        let s = s.trim();
        let s = s.strip_suffix('月').unwrap_or(s).trim();
        let ascii: String = s.chars().map(half_width_digit).collect();
        ascii.parse().ok().filter(|m| (1..=12).contains(m))
    };
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let text = match text.split_once('年') {
        Some((year, rest)) if is_number(year) => rest.strip_prefix('度').unwrap_or(rest),
        _ => &text,
    };
    let body = text.strip_suffix('月')?;
    match body.split_once(['〜', '～', '~', '-', '–', '−', '－']) {
        Some((from, to)) => Some((month(to)? + 12 - month(from)?) % 12 + 1),
        None => month(body).map(|_| 1),
    }
}

fn half_width_digit(c: char) -> char {
    match c {
        '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32).unwrap_or(c),
        _ => c,
    }
}

/// 空でない数字だけの字か（全角の数字を含む）。
fn is_number(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| half_width_digit(c).is_ascii_digit())
}

/// 年だけを書いた字か（「2026年」「2026年度」「FY2026」「令和8年度」「2026」）。
fn is_year(text: &str) -> bool {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let text = text.as_str();
    let (text, era) = match ["FY", "ＦＹ", "令和", "平成"]
        .iter()
        .find_map(|p| text.strip_prefix(p))
    {
        Some(rest) => (rest, true),
        None => (text, false),
    };
    match text
        .strip_suffix("年度")
        .or_else(|| text.strip_suffix('年'))
    {
        Some(year) => is_number(year),
        // 単位の無い数字は 4 桁（西暦）か、年号・FY の後だけを年とみなす。
        None => is_number(text) && (era || text.chars().count() == 4),
    }
}

/// 年だけの目盛りの行か。年の行のセルは、その年の列だけを覆うので長さが違ってよい。
fn is_year_row(cells: &[(String, u32)]) -> bool {
    !cells.is_empty() && cells.iter().all(|(text, _)| is_year(text))
}

/// 検査する時期の行。月で書いたセルのある最後の行、無ければ年だけの行を除いた最後の行。
fn period_row(rows: Vec<Vec<(String, u32)>>) -> Option<Vec<(String, u32)>> {
    let monthly = rows
        .iter()
        .rposition(|row| row.iter().any(|(text, _)| months_of(text).is_some()));
    match monthly {
        Some(at) => rows.into_iter().nth(at),
        None => rows.into_iter().rfind(|row| !is_year_row(row)),
    }
}

/// セルの長さがそろっていないか、月で読めるセルどうしの 1 列あたりの月数がそろっていないか。
fn uneven(cells: &[(String, u32)]) -> bool {
    if cells.windows(2).any(|w| w[0].1 != w[1].1) {
        return true;
    }
    let months: Vec<u32> = cells
        .iter()
        .filter_map(|(text, _)| months_of(text))
        .collect();
    months.windows(2).any(|w| w[0] != w[1])
}

/// 工程表ごとに、年だけの行を除いた最後の目盛りの行（時期の行）のセルの長さか、字の表す月数が
/// そろっていなければ、そのセルを「字（列の数・月数）」の並びで返す。
pub fn gantt_scale_problems(html: &str) -> Vec<String> {
    let html = strip_comments(html);
    let html = html.as_ref();
    let lower = html.to_ascii_lowercase();
    let lower = lower.as_bytes();
    // 工程表ごとの、目盛りの行ごとのセル（字・長さ）。
    let mut gantts: Vec<Vec<Vec<(String, u32)>>> = Vec::new();
    let mut in_scale = false;
    for tag in classed_tags(html) {
        if has_class(tag.class, "gantt") {
            gantts.push(Vec::new());
            in_scale = false;
        } else if has_class(tag.class, "gantt-scale") {
            if let Some(gantt) = gantts.last_mut() {
                gantt.push(Vec::new());
                in_scale = true;
            }
        } else if has_class(tag.class, "gantt-row") {
            in_scale = false;
        } else if in_scale
            && tag.name.eq_ignore_ascii_case("p")
            && !has_class(tag.class, "gantt-label")
            && !has_class(tag.class, "gantt-bar")
            && !has_class(tag.class, "gantt-mark")
        {
            let Some(span) = span_of(tag.class) else {
                continue;
            };
            if let Some(row) = gantts.last_mut().and_then(|g| g.last_mut()) {
                let (close, _) = close_of(lower, tag.name, tag.end, html.len());
                row.push((text_of(&html[tag.end..close]), span));
            }
        }
    }
    gantts
        .into_iter()
        .filter_map(period_row)
        .filter(|cells| uneven(cells))
        .map(|cells| {
            cells
                .iter()
                .map(|(text, span)| match months_of(text) {
                    Some(months) => format!("{text}（{span}列・{months}カ月）"),
                    None => format!("{text}（{span}列）"),
                })
                .collect::<Vec<_>>()
                .join("・")
        })
        .collect()
}

/// ツールに渡された HTML を描画と同じくサニタイズしてから検査する（閉じ忘れた p は次の p で閉じる）。
pub(crate) fn gantt_problems<'a>(htmls: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    htmls
        .into_iter()
        .flat_map(|html| gantt_scale_problems(&collab::slide::sanitize_html(html)))
        .collect()
}

/// 編集の誤りのうち、編集前のデッキ（正規化 JSON・サニタイズ済み）に無かったものだけを残す。人がエディタで
/// 組んだ目盛りを置換で書き戻す・移すときは差し戻さない。同じ目盛りの字ごとに数え、デッキにある数を越えた分を
/// 新しい誤りとする。デッキが読めなければ見つけた誤りをすべて残す。
pub(crate) fn new_gantt_problems(found: Vec<String>, deck_json: &str) -> Vec<String> {
    let deck: serde_json::Value = serde_json::from_str(deck_json).unwrap_or_default();
    let mut existing: HashMap<String, usize> = HashMap::new();
    for html in deck["slides"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|slide| slide["html"].as_str())
    {
        for problem in gantt_scale_problems(html) {
            *existing.entry(problem).or_default() += 1;
        }
    }
    found
        .into_iter()
        .filter(|problem| match existing.get_mut(problem) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gantt(scales: &[&str]) -> String {
        let rows: String = scales
            .iter()
            .map(|cells| {
                format!(
                    r#"<div class="gantt-row gantt-scale"><p class="gantt-label"></p>{cells}</div>"#
                )
            })
            .collect();
        format!(
            r#"<div class="gantt">{rows}<div class="gantt-row"><p class="gantt-label">設計</p><p class="gantt-bar from-1 span-2">設計</p></div></div>"#
        )
    }

    #[test]
    fn 同じ長さの目盛りは通す() {
        let quarters =
            gantt(&[r#"<p class="from-1 span-3">1〜3月</p><p class="from-4 span-3">4〜6月</p>"#]);
        let months = gantt(&[
            r#"<p class="from-1 span-2">2026年</p><p class="from-3 span-4">2027年</p>"#,
            r#"<p class="from-1">11月</p><p class="from-2 span-1">12月</p><p class="from-3">1月</p>"#,
        ]);
        assert_eq!(gantt_scale_problems(&quarters), Vec::<String>::new());
        assert_eq!(gantt_scale_problems(&months), Vec::<String>::new());
    }

    #[test]
    fn 長さの混ざる時期の目盛りを返す() {
        let html = gantt(&[
            r#"<p class="from-1 span-3">2025年</p><p class="from-4 span-3">2026年</p>"#,
            r#"<p class="from-1 span-2">10〜11月</p><p class="from-3">12月</p><p class="from-4 span-3">1〜3月</p>"#,
        ]);
        assert_eq!(
            gantt_scale_problems(&html),
            ["10〜11月（2列・2カ月）・12月（1列・1カ月）・1〜3月（3列・3カ月）"]
        );
    }

    /// span をそろえても、字の表す月数が混ざれば返す（4〜6月と 7〜10月を 1 列ずつに置くなど）。
    #[test]
    fn 月数の混ざる時期の字を返す() {
        let html = gantt(&[
            r#"<p class="from-1">4〜6月</p><p class="from-2">7〜10月</p><p class="from-3">2027年1月</p>"#,
        ]);
        assert_eq!(
            gantt_scale_problems(&html),
            ["4〜6月（1列・3カ月）・7〜10月（1列・4カ月）・2027年1月（1列・1カ月）"]
        );
        let even = gantt(&[
            r#"<p class="from-1">11〜1月</p><p class="from-2">2～4月</p><p class="from-3">５-７月</p>"#,
        ]);
        let other = gantt(&[r#"<p class="from-1">Q1</p><p class="from-2">1〜6月</p>"#]);
        assert_eq!(gantt_scale_problems(&even), Vec::<String>::new());
        assert_eq!(gantt_scale_problems(&other), Vec::<String>::new());
    }

    /// 年の行は時期の行の下に置いても、年度で書いても、年だけの目盛りでも長さを問わない。目盛りの行の中の
    /// 棒は目盛りのセルに数えない。
    #[test]
    fn 年の行と目盛りの行の中の棒は数えない() {
        let below = gantt(&[
            r#"<p class="from-1">11月</p><p class="from-2">12月</p><p class="from-3">1月</p>"#,
            r#"<p class="from-1 span-2">2026年</p><p class="from-3">２０２７年度</p>"#,
        ]);
        let years =
            gantt(&[r#"<p class="from-1 span-2">2026年</p><p class="from-3 span-4">2027年</p>"#]);
        let bar = gantt(&[
            r#"<p class="from-1 span-3">1〜3月</p><p class="from-4 span-3">4〜6月</p><p class="gantt-bar from-2">▲</p><span class="from-1 span-9">x</span>"#,
        ]);
        for html in [below, years, bar] {
            assert_eq!(gantt_scale_problems(&html), Vec::<String>::new(), "{html}");
        }
    }

    #[test]
    fn 時期の字の月数を読む() {
        assert_eq!(months_of("4月"), Some(1));
        assert_eq!(months_of("10〜12月"), Some(3));
        assert_eq!(months_of("11〜2月"), Some(4));
        assert_eq!(months_of("2026年4〜6月"), Some(3));
        assert_eq!(months_of("１２月"), Some(1));
        assert_eq!(months_of("13月"), None);
        assert_eq!(months_of("上期"), None);
        assert_eq!(months_of("1〜3カ月目"), None);
        assert_eq!(months_of("10月〜12月"), Some(3));
        assert_eq!(months_of("4 ~ 6月"), Some(3));
        assert_eq!(months_of("4－7月"), Some(4));
        assert_eq!(months_of("２０２６年4月"), Some(1));
        assert_eq!(months_of("2026年度4〜6月"), Some(3));
    }

    /// 月の行の下の年の行は、FY・年号・数字だけで書いても長さを問わない。
    #[test]
    fn 月の行の下の年の行は書き方を問わない() {
        let months =
            r#"<p class="from-1">1月</p><p class="from-2">2月</p><p class="from-3">3月</p>"#;
        for years in [
            r#"<p class="from-1">FY2025</p><p class="from-2 span-2">FY2026</p>"#,
            r#"<p class="from-1">令和7年度</p><p class="from-2 span-2">令和8年度</p>"#,
            r#"<p class="from-1">2025</p><p class="from-2 span-2">2026</p>"#,
        ] {
            let html = gantt(&[months, years]);
            assert_eq!(gantt_scale_problems(&html), Vec::<String>::new(), "{html}");
        }
        assert!(is_year("ＦＹ26"));
        assert!(!is_year("26"));
        assert!(!is_year("Q1"));
    }

    /// 月で読めないセルが混ざっても、読めるセルどうしの月数を比べる。
    #[test]
    fn 読めるセルどうしの月数を比べる() {
        let html = gantt(&[
            r#"<p class="from-1">4〜6月</p><p class="from-2">7〜10月</p><p class="from-3">Q4</p>"#,
        ]);
        assert_eq!(gantt_scale_problems(&html).len(), 1);
    }

    #[test]
    fn 工程表ごとに見て_目盛りの外の字は数えない() {
        let ok = gantt(&[r#"<p class="from-1 span-2">上期</p><p class="from-3 span-2">下期</p>"#]);
        let bad = gantt(&[r#"<p class="from-1 span-2">上期</p><p class="from-3 span-4">下期</p>"#]);
        let html = format!(r#"{ok}<p class="takeaway">x</p>{bad}<p class="footnote">注</p>"#);
        assert_eq!(gantt_scale_problems(&html), ["上期（2列）・下期（4列）"]);
    }
}
