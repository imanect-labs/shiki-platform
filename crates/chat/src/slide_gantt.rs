//! 工程表（`gantt`）の目盛りと期限の印の検査。
//!
//! 目盛りの行（`gantt-scale`）の時期のセルの長さ（`span-N`）が混ざると（3カ月の列の隣に 4カ月の列など）、
//! 列の幅は同じなのに表す期間が違い、棒の長さで期間を比べられなくなる。期限の印（`gantt-mark`）を字の月と
//! 違う列に置くと、菱形が字と違う時期を指す。AI の出力を差し戻すのに使う。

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
    month_range(text).map(|(from, to)| (to + 12 - from) % 12 + 1)
}

/// 時期の字の最初と最後の月（「4月」は 4〜4、「11〜2月」は 11〜2）。月で書いていない字は読まない。
fn month_range(text: &str) -> Option<(u32, u32)> {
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
        Some((from, to)) => Some((month(from)?, month(to)?)),
        None => month(body).map(|m| (m, m)),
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

/// セルの置き場所（`from-N` と `span-N`。span が無ければ 1）。from の無いセルは空いた列に自動で
/// 置かれ、どの列に乗るかが HTML から決まらないので None。描画が受ける from-1〜12・span-1〜12 の外も
/// None（新しい入力は語彙の検査で弾くが、編集で読む保存済みのデッキには残りうる）。
fn place_of(class: &str) -> Option<(u32, u32)> {
    let span = span_of(class)?;
    let from = class
        .split(|c: char| c.is_ascii_whitespace())
        .find_map(|t| t.strip_prefix("from-"))?
        .parse()
        .ok()?;
    let columns = 1..=12;
    (columns.contains(&from) && columns.contains(&span)).then_some((from, span))
}

/// 期限の字が指す月（最後に書いた「数字＋月」）と、月の初め（「4月1日」「4月 01日」「4月初」）の期限か。
fn mark_month(text: &str) -> Option<(u32, bool)> {
    let chars: Vec<char> = text.chars().map(half_width_digit).collect();
    let at = (1..chars.len())
        .rev()
        .find(|&i| chars[i] == '月' && chars[i - 1].is_ascii_digit())?;
    let digits: String = chars[..at]
        .iter()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let month: u32 = digits.parse().ok().filter(|m| (1..=12).contains(m))?;
    let rest: String = chars[at + 1..]
        .iter()
        .skip_while(|c| c.is_whitespace())
        .collect();
    let day: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let early = rest.starts_with('初')
        || (rest[day.len()..].starts_with('日') && day.parse::<u32>() == Ok(1));
    Some((month, early))
}

/// 時期の行の列ごとの月の範囲（列の番号・最初の月・最後の月）。四半期のセルを span-3 で書くと 1 列は
/// 1 か月なので、セルの月数が span で割り切れるときは列ごとに割る（割り切れなければセル全体の範囲）。
fn column_months(cells: &[(String, u32, u32)]) -> Vec<(u32, u32, u32)> {
    let mut out = Vec::new();
    for (text, from, span) in cells {
        let Some((first, last)) = month_range(text) else {
            continue;
        };
        let months = (last + 12 - first) % 12 + 1;
        let span = (*span).max(1);
        for i in 0..span {
            if months % span == 0 {
                let k = months / span;
                let start = (first - 1 + i * k) % 12 + 1;
                out.push((from.saturating_add(i), start, (start - 1 + k - 1) % 12 + 1));
            } else {
                out.push((from.saturating_add(i), first, last));
            }
        }
    }
    out
}

/// 工程表ごとに、期限の印（`gantt-mark`）の菱形が乗る列（置いた列の最後）の時期が、印の字の月と
/// 合っていなければ、その印を「字（乗る列の時期の列。正しい列があれば from-N）」で返す。菱形は列の終わりに
/// 描くので、「3月末」を 4月の列に置くと 4月末を指し、字と図が食い違う。月の初めの期限（4月1日）は前の月の
/// 列に置く（期限の月の列のすぐ前に前の月の列が無ければ、期限の月の列でよい）。月で読める時期の行が
/// 無いか（Q1・1年目）、印の字に月が無いか、from の無い印は見ない。
pub fn gantt_mark_problems(html: &str) -> Vec<String> {
    let html = strip_comments(html);
    let html = html.as_ref();
    let lower = html.to_ascii_lowercase();
    let lower = lower.as_bytes();
    let inner = |name: &str, end: usize| {
        let (close, _) = close_of(lower, name, end, html.len());
        text_of(&html[end..close])
    };
    #[derive(Default)]
    struct Gantt {
        scales: Vec<Vec<(String, u32, u32)>>,
        marks: Vec<(String, u32, u32)>,
    }
    let mut gantts: Vec<Gantt> = Vec::new();
    let mut in_scale = false;
    for tag in classed_tags(html) {
        let para = tag.name.eq_ignore_ascii_case("p");
        if has_class(tag.class, "gantt") {
            gantts.push(Gantt::default());
            in_scale = false;
        } else if has_class(tag.class, "gantt-scale") {
            if let Some(gantt) = gantts.last_mut() {
                gantt.scales.push(Vec::new());
                in_scale = true;
            }
        } else if has_class(tag.class, "gantt-row") {
            in_scale = false;
        } else if para && has_class(tag.class, "gantt-mark") {
            if let (Some(gantt), Some((from, span))) = (gantts.last_mut(), place_of(tag.class)) {
                gantt.marks.push((inner(tag.name, tag.end), from, span));
            }
        } else if para
            && in_scale
            && !has_class(tag.class, "gantt-label")
            && !has_class(tag.class, "gantt-bar")
        {
            if let (Some(row), Some((from, span))) = (
                gantts.last_mut().and_then(|g| g.scales.last_mut()),
                place_of(tag.class),
            ) {
                row.push((inner(tag.name, tag.end), from, span));
            }
        }
    }
    let mut out = Vec::new();
    for gantt in gantts.into_iter().filter(|g| !g.marks.is_empty()) {
        // どのセルも月で読める最後の行（年の行・Q1 の行は読まない）。
        let Some(cells) = gantt
            .scales
            .into_iter()
            .rfind(|row| !row.is_empty() && row.iter().all(|(t, _, _)| month_range(t).is_some()))
        else {
            continue;
        };
        let columns = column_months(&cells);
        let covers = |(_, first, last): &(u32, u32, u32), m: u32| {
            (m + 12 - first) % 12 <= (last + 12 - first) % 12
        };
        for (text, from, span) in gantt.marks {
            let Some((month, early)) = mark_month(&text) else {
                continue;
            };
            let end = from.saturating_add(span.max(1) - 1);
            let Some(column) = columns.iter().find(|c| c.0 == end) else {
                continue;
            };
            let before = (month + 10) % 12 + 1;
            // 月の初めの期限は前の月の列に置く。ただし期限の月の列のすぐ前に前の月の列が無ければ
            // （年度の目盛りの 4月の列で「4月1日」）、期限の月の列でよい。
            let ok = if early {
                covers(column, before)
                    || (covers(column, month)
                        && !columns
                            .iter()
                            .any(|c| c.0 + 1 == column.0 && covers(c, before)))
            } else {
                covers(column, month)
            };
            if ok {
                continue;
            }
            let target = if early && columns.iter().any(|c| covers(c, before)) {
                before
            } else {
                month
            };
            let at = |c: &(u32, u32, u32)| {
                if c.1 == c.2 {
                    format!("{}月", c.1)
                } else {
                    format!("{}〜{}月", c.1, c.2)
                }
            };
            let fix = columns
                .iter()
                .find(|c| covers(c, target))
                .map(|c| format!("。{}の列は from-{} span-1", at(c), c.0))
                .unwrap_or_default();
            out.push(format!("「{text}」は{}の列{fix}", at(column)));
        }
    }
    out
}

/// ツールに渡された HTML を描画と同じくサニタイズしてから検査する（閉じ忘れた p は次の p で閉じる）。
pub(crate) fn gantt_problems<'a>(htmls: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    htmls
        .into_iter()
        .flat_map(|html| gantt_scale_problems(&collab::slide::sanitize_html(html)))
        .collect()
}

/// 期限の印も、描画と同じくサニタイズしてから検査する。
pub(crate) fn gantt_marks<'a>(htmls: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    htmls
        .into_iter()
        .flat_map(|html| gantt_mark_problems(&collab::slide::sanitize_html(html)))
        .collect()
}

/// 編集の誤りのうち、編集前のデッキ（正規化 JSON・サニタイズ済み）に無かったものだけを残す。人がエディタで
/// 組んだ目盛りを置換で書き戻す・移すときは差し戻さない。同じ目盛りの字ごとに数え、デッキにある数を越えた分を
/// 新しい誤りとする。デッキが読めなければ見つけた誤りをすべて残す。
pub(crate) fn new_gantt_problems(found: Vec<String>, deck_json: &str) -> Vec<String> {
    new_only(found, deck_json, gantt_scale_problems)
}

/// 期限の印の誤りのうち、編集前のデッキに無かったものだけを残す（目盛りと同じ数え方）。
pub(crate) fn new_gantt_mark_problems(found: Vec<String>, deck_json: &str) -> Vec<String> {
    new_only(found, deck_json, gantt_mark_problems)
}

fn new_only(found: Vec<String>, deck_json: &str, check: fn(&str) -> Vec<String>) -> Vec<String> {
    let deck: serde_json::Value = serde_json::from_str(deck_json).unwrap_or_default();
    let mut existing: HashMap<String, usize> = HashMap::new();
    for html in deck["slides"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|slide| slide["html"].as_str())
    {
        for problem in check(html) {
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

    fn marked(scale: &str, marks: &str) -> String {
        format!(
            r#"<div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p>{scale}</div><div class="gantt-row"><p class="gantt-label">設計</p><p class="gantt-bar from-1 span-2">設計</p></div><div class="gantt-row"><p class="gantt-label">期限</p>{marks}</div></div>"#
        )
    }

    const MONTHS: &str = r#"<p class="from-1 span-1">12月</p><p class="from-2 span-1">1月</p><p class="from-3 span-1">2月</p><p class="from-4 span-1">3月</p><p class="from-5 span-1">4月</p>"#;
    /// 四半期のセルを span-3 で書いた目盛り（1 列は 1 か月）。
    const QUARTER_CELLS: &str = r#"<p class="from-1 span-3">1〜3月</p><p class="from-4 span-3">4〜6月</p><p class="from-7 span-3">7〜9月</p>"#;
    /// 1 列が四半期の目盛り。
    const QUARTER_COLUMNS: &str = r#"<p class="from-1">10〜12月</p><p class="from-2">1〜3月</p>"#;
    /// 4月に始まる年度の 12 か月の目盛り。
    const FISCAL: &str = r#"<p class="from-1">4月</p><p class="from-2">5月</p><p class="from-3">6月</p><p class="from-4">7月</p><p class="from-5">8月</p><p class="from-6">9月</p><p class="from-7">10月</p><p class="from-8">11月</p><p class="from-9">12月</p><p class="from-10">1月</p><p class="from-11">2月</p><p class="from-12">3月</p>"#;
    /// 1 列が四半期の年度の目盛り。
    const FISCAL_QUARTERS: &str = r#"<p class="from-1">4〜6月</p><p class="from-2">7〜9月</p><p class="from-3">10〜12月</p><p class="from-4">1〜3月</p>"#;

    fn problems(scale: &str, mark: &str) -> Vec<String> {
        gantt_mark_problems(&marked(scale, mark))
    }

    /// 菱形は置いた列の終わりに乗るので、字の月とその列の時期が合っていれば通す。
    #[test]
    fn 期限の月の列に置いた印は通す() {
        let ok = [
            (
                MONTHS,
                r#"<p class="gantt-mark from-4 span-1">完了 3月末</p>"#,
            ),
            (
                MONTHS,
                r#"<p class="gantt-mark from-2 span-1">稼働 <span class="slide-date">2027年1月</span></p>"#,
            ),
            // 月の初めの期限は前の月の列（4月1日に始めるなら 3月の終わり）。年をまたいでも同じ。
            (MONTHS, r#"<p class="gantt-mark from-4">開始 4月1日</p>"#),
            (MONTHS, r#"<p class="gantt-mark from-4">開始 ４月 01日</p>"#),
            (MONTHS, r#"<p class="gantt-mark from-4">開始 4月初め</p>"#),
            (MONTHS, r#"<p class="gantt-mark from-1">開始 1月1日</p>"#),
            // 目盛りが期限の月から始まり、前の月の列が無ければ期限の月の列でよい。
            (
                r#"<p class="from-1">4月</p><p class="from-2">5月</p>"#,
                r#"<p class="gantt-mark from-1">開始 4月1日</p>"#,
            ),
            // 年度の目盛りでは前の月（3月）の列が右端にあっても、4月の列のすぐ前には無い。
            (FISCAL, r#"<p class="gantt-mark from-1">開始 4月1日</p>"#),
            (
                FISCAL_QUARTERS,
                r#"<p class="gantt-mark from-1">稼働 4月1日</p>"#,
            ),
            // 右端の 3月の列の終わり（翌年度の 4月1日）も、年を書かない目盛りでは区別できないので通す。
            (FISCAL, r#"<p class="gantt-mark from-12">稼働 4月1日</p>"#),
            // span を広げても、菱形の乗る最後の列が期限の月なら通す。
            (
                MONTHS,
                r#"<p class="gantt-mark from-2 span-3">承認 3月</p>"#,
            ),
            (
                QUARTER_CELLS,
                r#"<p class="gantt-mark from-6 span-1">節目 6月末</p>"#,
            ),
            (
                QUARTER_COLUMNS,
                r#"<p class="gantt-mark from-2">稼働 2月末</p>"#,
            ),
        ];
        for (scale, mark) in ok {
            assert_eq!(problems(scale, mark), Vec::<String>::new(), "{mark}");
        }
    }

    #[test]
    fn 期限の月と違う列に置いた印を返す() {
        let html = marked(
            MONTHS,
            r#"<p class="gantt-mark from-1 span-1">設計 12月末</p><p class="gantt-mark from-5 span-1">目標 3月末</p>"#,
        );
        assert_eq!(
            gantt_mark_problems(&html),
            ["「目標 3月末」は4月の列。3月の列は from-4 span-1"]
        );
        // 広げた span の終わりが期限の月を過ぎる（10月の期限が 12月の終わりに乗る）。
        let wide =
            r#"<p class="from-1">10月</p><p class="from-2">11月</p><p class="from-3">12月</p>"#;
        assert_eq!(
            problems(wide, r#"<p class="gantt-mark from-1 span-3">開始 10月</p>"#),
            ["「開始 10月」は12月の列。10月の列は from-1 span-1"]
        );
        // 月の初めの期限を期限の月の列に置くと、その月の終わりを指す。月の初めでない期限は前の月の列に置かない。
        assert_eq!(
            problems(MONTHS, r#"<p class="gantt-mark from-5">開始 4月1日</p>"#),
            ["「開始 4月1日」は4月の列。3月の列は from-4 span-1"]
        );
        assert_eq!(
            problems(MONTHS, r#"<p class="gantt-mark from-4">開始 4月15日</p>"#),
            ["「開始 4月15日」は3月の列。4月の列は from-5 span-1"]
        );
        // 四半期のセルを span-3 で書いた目盛りは、1 列ずつの月で見る。目盛りに無い月は直す列を示さない。
        assert_eq!(
            problems(
                QUARTER_CELLS,
                r#"<p class="gantt-mark from-4 span-1">節目 6月末</p>"#
            ),
            ["「節目 6月末」は4月の列。6月の列は from-6 span-1"]
        );
        assert_eq!(
            problems(
                QUARTER_COLUMNS,
                r#"<p class="gantt-mark from-1">稼働 1月</p>"#
            ),
            ["「稼働 1月」は10〜12月の列。1〜3月の列は from-2 span-1"]
        );
        assert_eq!(
            problems(MONTHS, r#"<p class="gantt-mark from-5">完了 6月</p>"#),
            ["「完了 6月」は4月の列"]
        );
    }

    /// 年の行と月で読めない行は時期の行として読まない。月で書いていない目盛り・月の無い印・目盛りの外の印・
    /// from の無い印（空いた列に自動で置かれる）は見ない。
    #[test]
    fn 月で読めない目盛りと印は見ない() {
        let rows = format!(
            r#"<div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-2">2026年</p><p class="from-3 span-3">2027年</p></div><div class="gantt-row gantt-scale"><p class="gantt-label"></p>{MONTHS}</div><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-5">Q4</p></div><div class="gantt-row"><p class="gantt-label">期限</p><p class="gantt-mark from-5">完了 3月末</p></div></div>"#
        );
        assert_eq!(
            gantt_mark_problems(&rows),
            ["「完了 3月末」は4月の列。3月の列は from-4 span-1"]
        );
        let other = [
            marked(
                r#"<p class="from-1 span-3">Q1</p><p class="from-4 span-3">Q2</p>"#,
                r#"<p class="gantt-mark from-4 span-3">稼働 1月</p>"#,
            ),
            marked(MONTHS, r#"<p class="gantt-mark from-5">本番稼働</p>"#),
            marked(MONTHS, r#"<p class="gantt-mark from-9">完了 3月末</p>"#),
            marked(MONTHS, r#"<p class="gantt-mark span-1">完了 3月末</p>"#),
            marked(r#"<p>12月</p><p class="span-1">1月</p>"#, r#"<p class="gantt-mark from-2">完了 3月末</p>"#),
            r#"<div class="gantt"><div class="gantt-row"><p class="gantt-label">期限</p><p class="gantt-mark from-2">完了 3月末</p></div></div>"#.to_owned(),
        ];
        for html in other {
            assert_eq!(gantt_mark_problems(&html), Vec::<String>::new(), "{html}");
        }
    }

    /// 1 枚に工程表が 2 つあれば、それぞれの目盛りで見る。
    #[test]
    fn 工程表ごとに印を見る() {
        let first = marked(MONTHS, r#"<p class="gantt-mark from-4">完了 3月末</p>"#);
        let second = marked(
            QUARTER_COLUMNS,
            r#"<p class="gantt-mark from-2">完了 3月末</p>"#,
        );
        let wrong = marked(
            QUARTER_COLUMNS,
            r#"<p class="gantt-mark from-1">完了 3月末</p>"#,
        );
        assert_eq!(
            gantt_mark_problems(&format!("{first}{second}")),
            Vec::<String>::new()
        );
        assert_eq!(
            gantt_mark_problems(&format!("{first}{wrong}")),
            ["「完了 3月末」は10〜12月の列。1〜3月の列は from-2 span-1"]
        );
    }

    #[test]
    fn 期限の字の月を読む() {
        assert_eq!(mark_month("完了 3月末"), Some((3, false)));
        assert_eq!(mark_month("2027年１２月"), Some((12, false)));
        assert_eq!(mark_month("開始 4月1日"), Some((4, true)));
        assert_eq!(mark_month("開始 4月 01日"), Some((4, true)));
        assert_eq!(mark_month("開始 4月11日"), Some((4, false)));
        assert_eq!(mark_month("開始 4月1"), Some((4, false)));
        assert_eq!(mark_month("開始 4月初旬"), Some((4, true)));
        assert_eq!(mark_month("1〜3月"), Some((3, false)));
        assert_eq!(mark_month("3月 月次締め"), Some((3, false)));
        assert_eq!(mark_month("13月"), None);
        assert_eq!(mark_month("6ヶ月"), None);
        assert_eq!(mark_month("本番稼働"), None);
        assert_eq!(month_range("11〜2月"), Some((11, 2)));
        assert_eq!(month_range("2026年4月"), Some((4, 4)));
    }

    #[test]
    fn 列ごとの月を割り出す() {
        let cells = |c: &[(&str, u32, u32)]| -> Vec<(String, u32, u32)> {
            c.iter()
                .map(|(t, f, s)| ((*t).to_owned(), *f, *s))
                .collect()
        };
        assert_eq!(
            column_months(&cells(&[("11〜1月", 1, 3), ("2〜4月", 4, 1)])),
            [(1, 11, 11), (2, 12, 12), (3, 1, 1), (4, 2, 4)]
        );
        // 月数が span で割り切れなければ、セル全体の範囲を各列に当てる。
        assert_eq!(
            column_months(&cells(&[("4〜5月", 1, 3), ("Q1", 4, 1)])),
            [(1, 4, 5), (2, 4, 5), (3, 4, 5)]
        );
    }

    /// 保存済みのデッキに残った描画の範囲（1〜12）の外の from・span は読まない（列を大量に作らない）。
    #[test]
    fn 描画の範囲の外の置き場所は読まない() {
        assert_eq!(place_of("from-12 span-12"), Some((12, 12)));
        assert_eq!(place_of("from-1 span-4294967295"), None);
        assert_eq!(place_of("from-4294967295"), None);
        assert_eq!(place_of("from-0"), None);
        let huge = r#"<p class="from-1 span-4294967295">4月</p>"#;
        let mark = r#"<p class="gantt-mark from-1">開始 4月1日</p>"#;
        assert!(problems(huge, mark).is_empty());
    }
}
