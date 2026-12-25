//! 表の数値の列に `num` を付け忘れた書き方の検査。
//!
//! 描画は `num` の付いたセルを右に寄せ、桁をそろえる。数値を並べた列の見出しと本文のどこにも `num` が無いと、
//! その列だけ左に寄り、隣の右寄せの数値の列から離れて、どの見出しの値か読みにくい（「目標との差」の列の
//! 「▲2ポイント」が、右寄せの「90%」の列の右で左端に寄った）。指針で付けるように書いても付け忘れが残るので、
//! AI の出力を差し戻して付けさせる。

use std::collections::HashMap;

use agent_core::ToolError;

use crate::slide_values::{close_of, has_class, strip_comments, text_of};

/// 差し戻すのに要る、数値と読めるセルの数（1 つだけの列は、数値か名前か決めにくい）。
const MIN_NUMBERS: usize = 2;

/// 数値の後ろに付けてよい単位の長さ（字数）。長いものは語として扱う（「6名増員」は列の名前の文）。
const MAX_SUFFIX: usize = 6;

/// 値が無いことを表すセル（数えない）。
const PLACEHOLDERS: &[&str] = &["—", "―", "-", "－", "–", "‐", "ー", "−"];

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

/// セルの文字が、数値（前に「約」・符号・通貨の印、後ろに短い単位を付けてよい）だけか。日付（4月・2025年）と
/// 範囲（10〜20%）・2 つの値（3.3年／4.9年）・単位の無い西暦（2025）・0 で始まる番号（001）は数値と読まない
/// （右に寄せる量ではないか、1 つの値ではない）。
fn numeric_like(text: &str) -> bool {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let mut rest = compact.strip_prefix('約').unwrap_or(&compact);
    for marks in ["▲△▼+＋-−－±", "¥￥$"] {
        if let Some(c) = rest.chars().next().filter(|c| marks.contains(*c)) {
            rest = &rest[c.len_utf8()..];
        }
    }
    let end = rest
        .char_indices()
        .find(|&(_, c)| !(is_digit(c) || ",.，．".contains(c)))
        .map_or(rest.len(), |(i, _)| i);
    let (number, suffix) = rest.split_at(end);
    if !number.chars().next().is_some_and(is_digit) {
        return false;
    }
    if suffix.chars().count() > MAX_SUFFIX
        || suffix
            .chars()
            .any(|c| is_digit(c) || "〜~～、。（）()／".contains(c))
    {
        return false;
    }
    let digits: Vec<char> = number.chars().collect();
    let year = digits.len() == 4 && digits.iter().all(|&c| is_digit(c));
    let western = year
        && matches!(
            digits[..2],
            ['1', '9'] | ['2', '0'] | ['１', '９'] | ['２', '０']
        );
    let code = digits.len() > 1 && matches!(digits[0], '0' | '０') && is_digit(digits[1]);
    !(suffix.starts_with('月')
        || (western && suffix.is_empty())
        || code
        || suffix.starts_with('日')
        || suffix == "時"
        || (year && suffix.starts_with('年')))
}

/// `lower[from..]` で最初に出てくる名前 `name` の開始タグの位置（`<th` が `<thead` に当たらない）。
fn find_tag(lower: &[u8], name: &str, from: usize) -> Option<usize> {
    let open = format!("<{name}");
    let mut at = from;
    while let Some(i) = lower
        .get(at..)?
        .windows(open.len())
        .position(|w| w == open.as_bytes())
    {
        let start = at + i;
        let next = lower.get(start + open.len());
        if next.is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/')) {
            return Some(start);
        }
        at = start + open.len();
    }
    None
}

/// 開始タグの終わり（`>` の次）。
fn open_end(lower: &[u8], at: usize) -> usize {
    lower[at..]
        .iter()
        .position(|&b| b == b'>')
        .map_or(lower.len(), |gt| at + gt + 1)
}

/// 開始タグの class の値。
fn class_of(tag: &str) -> &str {
    let lower = tag.to_ascii_lowercase();
    let Some(at) = lower.find("class=") else {
        return "";
    };
    let rest = &tag[at + "class=".len()..];
    match rest.chars().next() {
        Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
        _ => rest
            .split(|c: char| c.is_ascii_whitespace() || c == '>')
            .next()
            .unwrap_or(""),
    }
}

struct Cell {
    num: bool,
    text: String,
}

struct Row {
    head: bool,
    cells: Vec<Cell>,
}

/// 表の中身（`<table>` と `</table>` の間）の行とセル。セルは th と td を並びの順に読む。
fn rows_of(html: &str, lower: &[u8]) -> Vec<Row> {
    let thead = find_tag(lower, "thead", 0).map(|at| {
        let (close, _) = close_of(lower, "thead", open_end(lower, at), lower.len());
        at..close
    });
    let mut rows = Vec::new();
    let mut from = 0;
    while let Some(at) = find_tag(lower, "tr", from) {
        let start = open_end(lower, at);
        let (close, after) = close_of(lower, "tr", start, lower.len());
        let mut cells = Vec::new();
        let mut all_th = true;
        let mut pos = start;
        loop {
            // 行の中だけを探す（表の残りまで読むと、大きな表でセルごとに表の終わりまで走る）。
            let row = &lower[..close];
            let next = [
                ("th", find_tag(row, "th", pos)),
                ("td", find_tag(row, "td", pos)),
            ]
            .into_iter()
            .filter_map(|(name, at)| at.filter(|&a| a < close).map(|a| (name, a)))
            .min_by_key(|&(_, a)| a);
            let Some((name, cell)) = next else {
                break;
            };
            let end = open_end(lower, cell);
            let (cell_close, cell_after) = close_of(lower, name, end, close);
            all_th &= name == "th";
            cells.push(Cell {
                num: has_class(class_of(&html[cell..end]), "num"),
                text: text_of(&html[end..cell_close]),
            });
            pos = cell_after.max(end);
        }
        let in_thead = thead.as_ref().is_some_and(|r| r.contains(&at));
        rows.push(Row {
            head: in_thead || (all_th && !cells.is_empty()),
            cells,
        });
        from = after.max(start);
    }
    rows
}

/// 1 つの表で、数値を並べたのに描画で左に寄る列（見出しの文字、無ければ何列目か、と最初の値）。描画は、見出しに
/// `num` が無く、本文に `num` の無い空でないセル（「—」も含む）が 1 つでもある列を左に寄せるので、それと同じ条件で見る。
fn table_problems(html: &str, lower: &[u8], out: &mut Vec<String>) {
    let rows = rows_of(html, lower);
    let header = rows.iter().find(|r| r.head);
    let body: Vec<&Row> = rows.iter().filter(|r| !r.head).collect();
    let width = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    // 1 列目は行の見出し（項目名）なので見ない。
    for col in 1..width {
        let head = header.and_then(|r| r.cells.get(col));
        if head.is_some_and(|c| c.num) {
            continue;
        }
        let cells: Vec<&Cell> = body.iter().filter_map(|r| r.cells.get(col)).collect();
        if cells.iter().all(|c| c.num || c.text.is_empty()) {
            continue;
        }
        let values: Vec<&str> = cells
            .iter()
            .map(|c| c.text.as_str())
            .filter(|t| !t.is_empty() && !PLACEHOLDERS.contains(t))
            .collect();
        if values.len() < MIN_NUMBERS || !values.iter().all(|t| numeric_like(t)) {
            continue;
        }
        let name = head
            .map(|c| c.text.as_str())
            .filter(|t| !t.is_empty())
            .map_or_else(|| format!("{} 列目", col + 1), |t| format!("「{t}」の列"));
        out.push(format!("{name}（{} など）", values[0]));
    }
}

/// サニタイズ済みの HTML の表から、数値を並べたのに `num` の無い列を出てきた順に返す。行や列をまたぐセル
/// （rowspan・colspan）のある表と、表の中の表は、列を数え違えるので見ない。
pub fn table_num_problems(html: &str) -> Vec<String> {
    let html = strip_comments(html);
    let html = html.as_ref();
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = find_tag(bytes, "table", from) {
        let start = open_end(bytes, at);
        let (close, after) = close_of(bytes, "table", start, bytes.len());
        let inner = &lower[start..close];
        if !(inner.contains("rowspan") || inner.contains("colspan") || inner.contains("<table")) {
            table_problems(&html[start..close], inner.as_bytes(), &mut out);
        }
        from = after.max(start);
    }
    out
}

/// `num` の無い数値の列（どこの、どの列か）。
pub(crate) type TableNumProblems = Vec<(String, String)>;

/// 書く HTML（場所の名前と本文）をサニタイズしてから検査する（保存されるのはサニタイズ後の HTML）。
pub(crate) fn table_num_problems_of<'a>(
    htmls: impl IntoIterator<Item = (String, &'a str)>,
) -> TableNumProblems {
    htmls
        .into_iter()
        .flat_map(|(label, html)| {
            table_num_problems(&collab::slide::sanitize_html(html))
                .into_iter()
                .map(move |column| (label.clone(), column))
        })
        .collect()
}

/// 編集前のデッキに元からあった列を除く（人が作った表を直さない編集を差し戻さない）。同じ列は、デッキにあった
/// 数だけ除く。デッキが読めなければ見つけた列をすべて残す。
pub(crate) fn new_table_num_problems(found: TableNumProblems, deck_json: &str) -> TableNumProblems {
    let deck: serde_json::Value = serde_json::from_str(deck_json).unwrap_or_default();
    let mut existing: HashMap<String, usize> = HashMap::new();
    for html in deck["slides"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|slide| slide["html"].as_str())
    {
        for column in table_num_problems(html) {
            *existing.entry(column).or_default() += 1;
        }
    }
    found
        .into_iter()
        .filter(|(_, column)| match existing.get_mut(column) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

/// 数値を並べたのに `num` の無い表の列があれば差し戻す。
pub(crate) fn reject_table_num(problems: &[(String, String)]) -> Result<(), ToolError> {
    const MAX_SHOWN: usize = 3;
    if problems.is_empty() {
        return Ok(());
    }
    let mut shown: Vec<String> = problems
        .iter()
        .take(MAX_SHOWN)
        .map(|(label, column)| format!("{label}の{column}"))
        .collect();
    if problems.len() > MAX_SHOWN {
        shown.push(format!("ほか {} 列", problems.len() - MAX_SHOWN));
    }
    Err(ToolError::Invalid(format!(
        "数値を並べた表の列に num が付いていません: {}。金額・率・件数・差（▲2ポイントなど）のように数値を並べた列は、\
         見出しの th と各行の td のすべてに class=\"num\" を付けてください（付けないとその列だけ左に寄り、\
         隣の数値の列と離れて読みにくい）。1 列目（行の見出し）には付けません。",
        shown.join("、")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 実 LLM の出力（r640 の 7 枚目）。差の列だけ num が無い。
    const R640: &str = r#"<section class="layout-content"><h2>増員を加えると目標を1ポイント超える</h2><table><thead><tr><th>施策の組み合わせ</th><th class="num">年度末応答率</th><th>目標92%との差</th></tr></thead><tbody><tr><td>FAQ刷新のみ</td><td class="num">90%</td><td>▲2ポイント</td></tr><tr><td>FAQ刷新＋6名増員</td><td class="num">93%</td><td>＋1ポイント</td></tr></tbody></table></section>"#;

    #[test]
    fn rejects_numeric_column_without_num() {
        assert_eq!(
            table_num_problems(R640),
            vec!["「目標92%との差」の列（▲2ポイント など）".to_string()]
        );
        let Err(ToolError::Invalid(m)) = reject_table_num(&table_num_problems_of([(
            "slides の 7 枚目".to_string(),
            R640,
        )])) else {
            panic!("num の無い数値の列を差し戻す");
        };
        assert!(
            m.contains("slides の 7 枚目の「目標92%との差」の列（▲2ポイント など）"),
            "{m}"
        );
        assert!(m.contains("class=\"num\""), "{m}");
    }

    #[test]
    fn reads_common_numbers_and_skips_dates_ranges_and_words() {
        for t in [
            "90%",
            "▲2ポイント",
            "＋1ポイント",
            "2,800万円",
            "約933万円",
            "572万円/年",
            "4.9年",
            "¥1,200",
            "−3.5%",
            "12 件",
            "１２０人",
            "210秒",
            "3年",
            "0.5%",
            "0",
            "1500",
        ] {
            assert!(numeric_like(t), "{t}");
        }
        for t in [
            "4月",
            "12日",
            "2025年",
            "2025年度",
            "10〜20%",
            "約3.3年／約4.9年",
            "あり",
            "FAQ刷新のみ",
            "6名増員の採用費",
            "第1期",
            "1,200万円（税込）",
            "2025",
            "２０２６",
            "001",
            "",
        ] {
            assert!(!numeric_like(t), "{t}");
        }
    }

    #[test]
    fn leaves_tables_that_are_fine_or_ambiguous() {
        // 見出しに num があるか、本文の空でないセルがすべて num なら、描画が右に寄せる。
        let head = r#"<table><tr><th>案</th><th class="num">費用</th></tr><tr><td>A</td><td>100万円</td></tr><tr><td>B</td><td>200万円</td></tr></table>"#;
        assert!(table_num_problems(head).is_empty(), "{head}");
        let body = r#"<table><tr><th>案</th><th>費用</th></tr><tr><td>A</td><td class="num">100万円</td></tr><tr><td>B</td><td></td></tr><tr><td>C</td><td class="num">200万円</td></tr></table>"#;
        assert!(table_num_problems(body).is_empty(), "{body}");
        // 一部のセルにだけ num がある列（num の無い「—」を含む）は、描画が列ごと左に寄せるので差し戻す。
        let some = r#"<table><tr><th>案</th><th>費用</th></tr><tr><td>A</td><td class="num">100万円</td></tr><tr><td>B</td><td>200万円</td></tr></table>"#;
        assert_eq!(
            table_num_problems(some),
            vec!["「費用」の列（100万円 など）".to_string()]
        );
        let dash = r#"<table><tr><th>案</th><th>差</th></tr><tr><td>A</td><td class="num">▲2ポイント</td></tr><tr><td>B</td><td class="num">＋1ポイント</td></tr><tr><td>C</td><td>—</td></tr></table>"#;
        assert_eq!(
            table_num_problems(dash),
            vec!["「差」の列（▲2ポイント など）".to_string()]
        );
        // 文の混ざる列・値の 1 つしか無い列・日付の列・1 列目は見ない。
        let words = r#"<table><thead><tr><th>項目</th><th>状況</th><th>時期</th><th>費用</th></tr></thead><tbody><tr><td>12</td><td>あり</td><td>4月</td><td>100万円</td></tr><tr><td>34</td><td>80%</td><td>6月</td><td>—</td></tr></tbody></table>"#;
        assert!(table_num_problems(words).is_empty(), "{words}");
        // 行や列をまたぐセルのある表は列を数え違えるので見ない。
        let span = r#"<table><tr><th>年</th><th>売上</th></tr><tr><td colspan="2">計</td></tr><tr><td>A</td><td>10億円</td></tr><tr><td>B</td><td>20億円</td></tr></table>"#;
        assert!(table_num_problems(span).is_empty(), "{span}");
    }

    #[test]
    fn handles_tables_without_thead_and_placeholders() {
        // thead の無い表は、th だけの先頭の行を見出しにする。値の無いセル（—）は数えない。
        let plain = r#"<table><tr><th>指標</th><th>前年差</th></tr><tr><td>前年度</td><td>—</td></tr><tr><td>今年度</td><td>▲550MWh</td></tr><tr><td>来年度</td><td>▲260MWh</td></tr></table>"#;
        assert_eq!(
            table_num_problems(plain),
            vec!["「前年差」の列（▲550MWh など）".to_string()]
        );
        // 見出しの行が無い表は、何列目かで示す。th で始まる行の見出しの行も本文として数える。
        let rows = r#"<table><tbody><tr><th>A</th><td>1,000円</td></tr><tr><th>B</th><td>2,000円</td></tr></tbody></table>"#;
        assert_eq!(
            table_num_problems(rows),
            vec!["2 列目（1,000円 など）".to_string()]
        );
        // コメントの中の表は読まない。
        let comment = format!("<!-- {R640} -->");
        assert!(table_num_problems(&comment).is_empty());
    }

    #[test]
    fn keeps_only_new_problems_and_caps_the_message() {
        let found = table_num_problems_of([("ops の 1 番目".to_string(), R640)]);
        let deck = serde_json::json!({ "slides": [{ "html": R640 }] }).to_string();
        assert!(new_table_num_problems(found.clone(), &deck).is_empty());
        assert_eq!(new_table_num_problems(found.clone(), "not json").len(), 1);
        let empty = serde_json::json!({ "slides": [] }).to_string();
        assert_eq!(new_table_num_problems(found, &empty).len(), 1);
        let many: Vec<(String, String)> = (0..5)
            .map(|i| {
                (
                    format!("slides の {} 枚目", i + 1),
                    "「差」の列（1% など）".to_string(),
                )
            })
            .collect();
        let Err(ToolError::Invalid(m)) = reject_table_num(&many) else {
            panic!("差し戻す");
        };
        assert!(m.contains("ほか 2 列"), "{m}");
        assert!(reject_table_num(&[]).is_ok());
    }
}
