//! 本文スライドのコード（`pre`）が切れずに収まるかを、保存・編集の前に確かめる。
//!
//! 描画（design.ts）は、本文が下端を越えるとき `pre` を先に縮め、`overflow: hidden` で下の行を切る（帯や注記を
//! 下端の内側に保つため）。切れた行は見る人にも書いた AI にも分からないので、コードの後ろに部品を置いたスライドと、
//! 見出し・導入文・帯と合わせて下端に収まらない長さのコードを差し戻す。行の長さが本文の幅を越えて右が切れるものも
//! 差し戻す。高さと幅は描いて測った値（1280×720・本文スライド）から見積もる。

use std::collections::HashMap;

use agent_core::ToolError;
use unicode_width::UnicodeWidthChar;

use crate::slide_values::{close_of, has_class, strip_comments};

/// 本文スライドの中身の高さ（720 − 上の余白 80 − 下の余白 72）。注記があると下の余白は 104。
const CONTENT: f64 = 720.0 - 80.0 - 72.0;
const FOOTNOTE_BOTTOM: f64 = 104.0 - 72.0;
/// 本文の幅（1280 − 左右の余白 96×2）。
const WIDTH: f64 = 1280.0 - 192.0;
/// 見出し（h2・32px・行の高さ 1.4）と下の間 32px。
const TITLE_LINE: f64 = 32.0 * 1.4;
const TITLE_GAP: f64 = 32.0;
/// 見出しの直後の導入文（h2 + p.lead・18px・行の高さ 1.8）と、上の −12px・下の 32px を合わせた間。
const BODY_LINE: f64 = 18.0 * 1.8;
const LEAD_GAP: f64 = 20.0;
/// 見出しの直後でない導入文（20px・行の高さ 1.7）と下の間 16px。
const LEAD_LINE: f64 = 20.0 * 1.7;
const LEAD_BOTTOM: f64 = 16.0;
/// 章ラベル（p.eyebrow・14px 太字・字の間 0.06em・行の高さ 1.8）と下の間 16px。先頭か見出しの直後のラベルは見出しの上に
/// 浮かせて描くので高さを取らない。
const EYEBROW_LINE: f64 = 14.0 * 1.8;
const EYEBROW_GAP: f64 = 16.0;
/// 素の段落（18px）の下の間と、小見出し（h3・22px 太字・行の高さ 1.45）の下の間。小見出しの上の間は、
/// 段落・箇条の直後だけ付く（本文は縦の flex で間を畳まないので、段落の後の小見出しには 10px と 24px の両方が付く）。
const P_GAP: f64 = 10.0;
const H3_LINE: f64 = 22.0 * 1.45;
const H3_GAP: f64 = 8.0;
const H3_TOP: f64 = 24.0;
/// コード（15px・行の高さ 1.6）の上下の内側の余白 16×2 と下の間 16px。左右の内側の余白は 20×2。
const CODE_LINE: f64 = 15.0 * 1.6;
const CODE_PAD: f64 = 32.0;
const CODE_GAP: f64 = 16.0;
/// コードの行の幅（px・本文の幅から左右の内側の余白を除く）。
const CODE_WIDTH: usize = 1280 - 192 - 40;
/// 結論の帯（p.takeaway・18px 太字・行の高さ 1.6）の上下の余白と、1 行の幅。
const BAND_LINE: f64 = 18.0 * 1.6;
const BAND_PAD: f64 = 36.0;
const BAND_WIDTH: f64 = WIDTH - 64.0;
/// 1 本目の帯の前に置く空き（コードの後ろ）と、最後に置いた帯の下の空き。どちらもコードより縮みにくい。
const BAND_BEFORE: f64 = 32.0;
const BAND_AFTER: f64 = 28.0;
/// 縮められたコードは、下の内側の余白（16px）までなら字が切れない。コードが複数あると、縮む高さは各コードの行の高さに
/// 比べて分かれる（flex-shrink の重み）。
const CODE_BOTTOM_PAD: f64 = 16.0;
/// 見積もりの余裕（描いて測った切れと見積もりの差は 1px 未満）。
const SLACK: f64 = 1.0;

/// `section` の直下の子（タグ名・class・中身）。
struct Child<'a> {
    name: String,
    class: String,
    inner: &'a str,
}

/// 開始タグ（`<tag …>`）の class の値。
fn class_of(tag: &str) -> String {
    let lower = tag.to_ascii_lowercase();
    lower
        .find("class=\"")
        .and_then(|at| {
            let rest = &tag[at + 7..];
            rest.find('"').map(|end| rest[..end].to_string())
        })
        .unwrap_or_default()
}

/// 開始タグの `>` の後ろの位置。引用符の中の `>`（`style="--k:'>'"`）では終わらない。
fn tag_end(bytes: &[u8], from: usize, limit: usize) -> usize {
    let mut quote = None;
    for (j, &b) in bytes.iter().enumerate().take(limit).skip(from) {
        match quote {
            Some(q) if b == q => quote = None,
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return j + 1,
            _ => {}
        }
    }
    limit
}

/// 最初の `section` の class と、直下の子。
fn section_children(html: &str) -> Option<(String, Vec<Child<'_>>)> {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let start = lower.find("<section")?;
    let open_end = tag_end(bytes, start, bytes.len());
    let section_class = class_of(&html[start..open_end]);
    let (close, _) = close_of(bytes, "section", open_end, bytes.len());
    let mut children = Vec::new();
    let mut i = open_end;
    while i < close {
        if bytes[i] != b'<' || !bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic) {
            i += 1;
            continue;
        }
        let name_end = (i + 1..close)
            .find(|&j| !bytes[j].is_ascii_alphanumeric())
            .unwrap_or(close);
        let name = lower[i + 1..name_end].to_string();
        let tag_end = tag_end(bytes, name_end, close);
        let class = class_of(&html[i..tag_end]);
        if matches!(name.as_str(), "br" | "img" | "hr" | "wbr") {
            children.push(Child {
                name,
                class,
                inner: "",
            });
            i = tag_end;
            continue;
        }
        let (inner_end, after) = close_of(bytes, &name, tag_end, close);
        children.push(Child {
            name,
            class,
            inner: &html[tag_end..inner_end],
        });
        i = after.max(tag_end);
    }
    Some((section_class, children))
}

/// タグを除き、文字参照を 1 字に読んだ文字。`<br>` は改行にする。ソースの改行は、コード（`pre`）では残し、
/// ほかの文では空白にする（描画で空白に畳まれる）。
fn plain_text(html: &str, keep_newlines: bool) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut chars = html.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => {
                in_tag = true;
                // `<br>` は改行（見出し・導入文・コードの行を分ける）。
                let name: String = chars
                    .clone()
                    .take(3)
                    .collect::<String>()
                    .to_ascii_lowercase();
                if name.starts_with("br")
                    && !name[2..].starts_with(|c: char| c.is_ascii_alphanumeric())
                {
                    out.push('\n');
                }
            }
            '>' if in_tag => in_tag = false,
            _ if in_tag => {}
            '&' => {
                // `&lt;`・`&#39;` などを 1 字に読む（8 字以内で `;` が来なければ字のまま）。
                let entity: String = chars.clone().take(8).collect();
                match entity.find(';') {
                    Some(semi) if semi > 0 => {
                        for _ in 0..=semi {
                            chars.next();
                        }
                        out.push('x');
                    }
                    _ => out.push('&'),
                }
            }
            '\n' | '\r' if !keep_newlines => out.push(' '),
            _ => out.push(c),
        }
    }
    out
}

/// 字の幅（em）。web/src/lib/slides/fit.ts の charWidth と同じ表（和文・全角は 1、欧文は字の種類ごとに書体による差を
/// 見込んで広めに取る）。
fn char_em(c: char) -> f64 {
    match c {
        ' ' | '\u{a0}' => 0.34,
        'W' | 'M' | 'm' | 'w' => 0.92,
        'A'..='Z' => 0.72,
        '0'..='9' => 0.62,
        'a'..='z' => 0.6,
        c if c.is_ascii() => 0.5,
        c if c < '\u{2000}' => 0.72,
        c if u32::from(c) > 0xffff => 1.25,
        _ => 1.0,
    }
}

/// 文の幅（em）。fit.ts の textEm と同じく、和文と欧文の境目に表示側で入る間隔（0.25em）を足し、太字は欧文を 1.08 倍に取る。
fn text_em(text: &str, bold: bool) -> f64 {
    let mut em = 0.0;
    let mut prev_wide: Option<bool> = None;
    for c in text.chars() {
        let wide = u32::from(c) >= 0x2e80;
        let w = char_em(c);
        em += if bold && !wide { w * 1.08 } else { w };
        if c != ' ' {
            if prev_wide.is_some_and(|p| p != wide) {
                em += 0.25;
            }
            prev_wide = Some(wide);
        }
    }
    em
}

/// 等幅の行の幅（em の 100 分の 1）。欧字（アクセント付き・ギリシャ・キリルなど U+2000 より前の半角の字）は書体による差を
/// 見込んで少し広めに 0.62em、和文・全角と、U+2000 から後ろの記号（矢印・罫線・丸数字など。等幅の書体に無く和文の書体で
/// 1em に描かれる）は 1em、結合文字は 0。タブは次のタブ位置（欧字 8 字ごと。pre は tab-size を変えていない）まで進む。
/// 検出にも編集の前後の比べにも使う。
fn mono_width(line: &str) -> usize {
    const NARROW: usize = 62;
    const TAB_STOP: usize = 8 * NARROW;
    line.chars()
        .fold(0, |at, c| match (c, UnicodeWidthChar::width(c)) {
            ('\t', _) => (at / TAB_STOP + 1) * TAB_STOP,
            (_, Some(0)) => at,
            (c, Some(1) | None) if c < '\u{2000}' => at + NARROW,
            _ => at + 100,
        })
}

/// 幅 `width` px・字の大きさ `px` で折り返したときの行の数（1 行以上）。改行（`<br>`）で分けた行ごとに数え、続く空白・タブは
/// 描画と同じく 1 つに畳む。幅に収まれば 1 行。収まらなければ、fit.ts の lines と同じく幅を 1.04 倍に取り、文節で折り返す
/// 1 行あたり 2.5 字の空きを見込んで数える。描いて測った導入文・見出し・小見出し・帯 1,630 通り（和文と欧文の製品名・数の
/// 混ざる文）で、行を少なく数えたものは無かった。
fn wrapped(text: &str, width: f64, px: f64, bold: bool) -> f64 {
    let lines: f64 = text
        .trim()
        .lines()
        .map(|line| {
            let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
            let line_px = text_em(&line, bold) * px;
            if line_px <= width {
                1.0
            } else {
                (line_px * 1.04 / (width - px * 2.5)).ceil()
            }
        })
        .sum();
    lines.max(1.0)
}

/// コードの行。描画と同じく、`pre` の開始タグの直後の改行 1 つと、終わりの改行 1 つは行にしない。それより
/// 前後の空の行（`<code>` の直後の改行など）は 1 行の高さを取るので数える。
fn code_lines(inner: &str) -> Vec<String> {
    let inner = inner
        .strip_prefix("\r\n")
        .or_else(|| inner.strip_prefix('\n'))
        .unwrap_or(inner);
    let text = plain_text(inner, true).replace("\r\n", "\n");
    let text = text.strip_suffix('\n').unwrap_or(&text);
    if text.is_empty() {
        return Vec::new();
    }
    text.split('\n').map(str::to_string).collect()
}

/// 差し戻す理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PreProblem {
    /// コードの後ろに、結論の帯と注記のほかの部品（`name`）がある。
    After { first: String, name: String },
    /// コードが下端に収まらない（`lines` 行・収まるのは `fit` 行まで）。
    Tall {
        first: String,
        lines: usize,
        fit: usize,
    },
    /// 行が本文の幅を越える（最も長い行の字の数）。
    Wide {
        first: String,
        chars: usize,
        width: usize,
    },
}

impl PreProblem {
    /// 同じコードの同じ種類の問題か見分ける鍵と、はみ出しの大きさ（後ろの部品は 0・高さは越えた行・幅は字の数）。
    fn key(&self) -> ((u8, &str), usize) {
        match self {
            Self::After { first, .. } => ((0, first), 0),
            Self::Tall { first, lines, fit } => ((1, first), lines.saturating_sub(*fit)),
            Self::Wide { first, width, .. } => ((2, first), *width),
        }
    }
}

/// 本文スライドの HTML（サニタイズ済み）のコードの問題。本文スライドの直下に置いたコードだけを見る。
pub(crate) fn pre_problems(html: &str) -> Vec<PreProblem> {
    let html = strip_comments(html);
    let Some((section_class, children)) = section_children(&html) else {
        return Vec::new();
    };
    if !has_class(&section_class, "layout-content") {
        return Vec::new();
    }
    let Some(first_pre) = children.iter().position(|c| c.name == "pre") else {
        return Vec::new();
    };
    let first = code_lines(children[first_pre].inner)
        .into_iter()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
        .unwrap_or_default();
    let mut problems = Vec::new();
    let band = |c: &Child<'_>| c.name == "p" && has_class(&c.class, "takeaway");
    let footnote = |c: &Child<'_>| has_class(&c.class, "footnote");
    if let Some(other) = children[first_pre + 1..]
        .iter()
        .find(|c| c.name != "pre" && !band(c) && !footnote(c))
    {
        let class = other.class.split_whitespace().next().unwrap_or("");
        let name = if class.is_empty() {
            other.name.clone()
        } else {
            format!("{}.{class}", other.name)
        };
        problems.push(PreProblem::After {
            first: first.clone(),
            name,
        });
    }
    let pres: Vec<Vec<String>> = children
        .iter()
        .filter(|c| c.name == "pre")
        .map(|c| code_lines(c.inner))
        .collect();
    let widest = pres.iter().flatten().max_by_key(|line| mono_width(line));
    if let Some(line) = widest {
        // 15px の字で、幅（em の 100 分の 1）× 15 ÷ 100 が px。
        if mono_width(line) * 15 > CODE_WIDTH * 100 {
            problems.push(PreProblem::Wide {
                first: first.clone(),
                chars: line.trim_end().chars().count(),
                width: mono_width(line),
            });
        }
    }
    // 高さは、ほかの問題があっても測る（幅の問題が元からあるスライドで、行を足して下端で切れる編集を通さない）。
    // 後ろに見積もれない部品のあるスライドは fit_lines が None を返す。
    let lines: usize = pres.iter().map(Vec::len).sum();
    let longest = pres.iter().map(Vec::len).max().unwrap_or(0);
    if let Some(fit) = fit_lines(&children, lines, longest) {
        if lines > fit {
            problems.push(PreProblem::Tall { first, lines, fit });
        }
    }
    problems
}

/// コードの行が合わせて何行まで下端に収まるか。コードのほかの部品の高さを見積もれないときは None。縮む高さは各コードの
/// 行の数に比べて分かれるので、最も長いコード（`longest` 行）の縮みが下の内側の余白に収まるかで決める（合わせて `lines` 行）。
fn fit_lines(children: &[Child<'_>], lines: usize, longest: usize) -> Option<usize> {
    let mut used = 0.0;
    let mut pres = 0.0;
    let mut bottom = CONTENT;
    let mut seen_pre = false;
    let mut bands = 0;
    // 最後の部品（注記を除く）。帯がそれなら、帯の下に空きが入る。
    let last = children
        .iter()
        .rposition(|c| !has_class(&c.class, "footnote"));
    for (i, child) in children.iter().enumerate() {
        let class = child.class.as_str();
        let text = || plain_text(child.inner, false);
        let after_title = i > 0 && children[i - 1].name == "h2";
        match child.name.as_str() {
            _ if has_class(class, "eyebrow") && (i == 0 || after_title) => {}
            _ if has_class(class, "eyebrow") => {
                used += wrapped(&text(), WIDTH, 14.0 * 1.06, true) * EYEBROW_LINE + EYEBROW_GAP;
            }
            _ if has_class(class, "footnote") => bottom = CONTENT - FOOTNOTE_BOTTOM,
            "h2" => used += wrapped(&text(), WIDTH, 32.0, true) * TITLE_LINE + TITLE_GAP,
            "p" if has_class(class, "lead") && after_title => {
                used += wrapped(&text(), WIDTH, 18.0, false) * BODY_LINE + LEAD_GAP;
            }
            "p" if has_class(class, "lead") => {
                used += wrapped(&text(), WIDTH, 20.0, false) * LEAD_LINE + LEAD_BOTTOM;
            }
            // コードの後ろの 1 本の帯だけを見積もる（コードの前の帯は描画で後ろへ回り、2 本目の帯は間が変わる）。
            "p" if has_class(class, "takeaway") => {
                bands += 1;
                if !seen_pre || bands > 1 {
                    return None;
                }
                used +=
                    wrapped(&text(), BAND_WIDTH, 18.0, true) * BAND_LINE + BAND_PAD + BAND_BEFORE;
                if last == Some(i) {
                    used += BAND_AFTER;
                }
            }
            "p" if class.is_empty() => {
                used += wrapped(&text(), WIDTH, 18.0, false) * BODY_LINE + P_GAP;
            }
            "h3" if class.is_empty() => {
                used += wrapped(&text(), WIDTH, 22.0, true) * H3_LINE + H3_GAP;
                if i > 0 && matches!(children[i - 1].name.as_str(), "p" | "ul" | "ol") {
                    used += H3_TOP;
                }
            }
            "pre" => {
                seen_pre = true;
                pres += CODE_PAD + CODE_GAP;
            }
            _ => return None,
        }
    }
    // 最も長いコードの縮みは、はみ出し全体 × 最も長いコードの行 ÷ 全部の行。
    #[allow(clippy::cast_precision_loss)]
    let share = if longest == 0 {
        1.0
    } else {
        lines as f64 / longest as f64
    };
    let room = bottom - used - pres + CODE_BOTTOM_PAD * share - SLACK;
    // 収まる行の数（スライド 1 枚のコードは数百行に届かないので、そこで打ち切る）。
    let fit = (0u16..500)
        .take_while(|n| f64::from(n + 1) * CODE_LINE <= room)
        .count();
    Some(fit)
}

/// 場所の名前とコードの問題。
pub(crate) type LabeledPreProblems = Vec<(String, PreProblem)>;

/// 書く HTML（場所の名前と本文）をサニタイズしてから検査する（保存されるのはサニタイズ後の HTML）。
pub(crate) fn pre_problems_of<'a>(
    htmls: impl IntoIterator<Item = (String, &'a str)>,
) -> LabeledPreProblems {
    htmls
        .into_iter()
        .flat_map(|(label, html)| {
            pre_problems(&collab::slide::sanitize_html(html))
                .into_iter()
                .map(move |p| (label.clone(), p))
        })
        .collect()
}

/// 問題の種類とコードの最初の行ごとの、元の問題のはみ出し（小さい順）。
type Sizes = HashMap<(u8, String), Vec<usize>>;

/// 編集前のデッキに元からあった問題を除く（人が書いたスライドを直さない編集を差し戻さない）。比べるのは、置き換える操作
/// （`replaced`: 場所の名前 → 置き換えるスライドの id）の、そのスライドの元の問題だけ。足す操作は元の問題と比べない
/// （デッキのどこかにある問題と同じコードを持つスライドを、足すたびに通してしまう）。同じコードの同じ種類の問題は、
/// はみ出しが元より大きくなったときだけ新しい問題と数える（減らす編集は差し戻さない）。
pub(crate) fn new_pre_problems(
    found: LabeledPreProblems,
    replaced: &HashMap<String, String>,
    deck_json: &str,
) -> LabeledPreProblems {
    let deck: serde_json::Value = serde_json::from_str(deck_json).unwrap_or_default();
    let old_of = |id: &str| {
        let mut existing: Sizes = HashMap::new();
        // 同じ id のスライドが並ぶときも、置き換えるのは最初の 1 枚だけ（ai_edit の find_index）。
        let html = deck["slides"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|slide| slide["id"].as_str() == Some(id))
            .and_then(|slide| slide["html"].as_str());
        for p in html.into_iter().flat_map(pre_problems) {
            let ((kind, first), size) = p.key();
            existing
                .entry((kind, first.to_string()))
                .or_default()
                .push(size);
        }
        for sizes in existing.values_mut() {
            sizes.sort_unstable();
        }
        existing
    };
    // 操作ごとの元の問題（同じ操作の問題どうしで、元の 1 つを二度使わない）。
    let mut pools: HashMap<String, Sizes> = HashMap::new();
    let mut fresh = Vec::new();
    for (label, p) in found {
        let Some(id) = replaced.get(&label) else {
            fresh.push((label, p));
            continue;
        };
        let existing = pools.entry(label.clone()).or_insert_with(|| old_of(id));
        let ((kind, first), size) = p.key();
        // 元の問題のうち、はみ出しがこれ以上で最も小さいものと組にする。
        let matched = existing
            .get_mut(&(kind, first.to_string()))
            .and_then(|sizes| {
                let at = sizes.iter().position(|&s| s >= size)?;
                Some(sizes.remove(at))
            });
        if matched.is_none() {
            fresh.push((label, p));
        }
    }
    fresh
}

/// コードの最初の行を短く引く。
fn quote(first: &str) -> String {
    let short: String = first.chars().take(30).collect();
    if short.chars().count() < first.chars().count() {
        format!("「{short}…」")
    } else {
        format!("「{short}」")
    }
}

/// 問題があれば、直し方を添えて差し戻す。
pub(crate) fn reject_pre_problems(problems: &[(String, PreProblem)]) -> Result<(), ToolError> {
    let Some((label, problem)) = problems.first() else {
        return Ok(());
    };
    let more = if problems.len() > 1 {
        format!("（ほか {} 件）", problems.len() - 1)
    } else {
        String::new()
    };
    let detail = match problem {
        PreProblem::After { first, name } => format!(
            "{label}のコード{}の後ろに {name} を置いています。コードの後ろの部品が場所を取ると、コードが縮められて下の行が切れます。コードの後ろには結論の帯（p.takeaway）と注記（p.footnote）だけを置き、説明はコードの前の導入文（p.lead）に書くか、次のスライドに分けてください。",
            quote(first)
        ),
        PreProblem::Tall { first, lines, fit } => format!(
            "{label}のコード{}が {lines} 行あり、見出し・導入文・帯と合わせると下端に収まらず、下の行が切れます。このスライドに収まるのは {fit} 行くらいまでです。要点の行だけに絞るか、導入文・帯を短くするか、コードを 2 枚に分けてください。",
            quote(first)
        ),
        PreProblem::Wide { first, chars, .. } => format!(
            "{label}のコード{}に {chars} 字の行があり、右端が切れます。1 行は半角で 100 字・全角で 65 字くらいまでにし、長い行は途中で改行して字下げしてください。",
            quote(first)
        ),
    };
    Err(ToolError::Invalid(format!("{detail}{more}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slide(body: &str) -> String {
        format!(r#"<section class="layout-content">{body}</section>"#)
    }

    const HEAD: &str = r#"<p class="eyebrow">TypeScript 例 2/2</p><h2>決済の再送は冪等性キーで同じ操作に束ねる</h2><p class="lead">タイムアウト時、決済が完了していて応答だけ失われた可能性があります。同じ論理操作には同じキーを再利用し、再試行ごとに新しいキーを作らないのが要点です。</p>"#;

    fn code(lines: usize) -> String {
        let body: Vec<String> = (0..lines)
            .map(|i| format!("  const v{i} = await step({i});"))
            .collect();
        format!("<pre><code>{}</code></pre>", body.join("\n"))
    }

    #[test]
    fn rejects_blocks_after_the_code() {
        let html = slide(&format!(
            r#"{HEAD}{}<div class="cols"><div><h3>サーバー側</h3><p>キーを保存する。</p></div><div><h3>境界条件</h3><p>有効期間を決める。</p></div></div><p class="takeaway">キーは再試行をまたいで保持する。</p>"#,
            code(9)
        ));
        let problems = pre_problems(&html);
        assert_eq!(
            problems,
            vec![PreProblem::After {
                first: "const v0 = await step(0);".into(),
                name: "div.cols".into()
            }]
        );
        let Err(ToolError::Invalid(m)) =
            reject_pre_problems(&[("slides の 6 枚目".into(), problems[0].clone())])
        else {
            panic!("差し戻すはず");
        };
        assert!(
            m.contains("slides の 6 枚目のコード「const v0 = await step(0);」の後ろに div.cols"),
            "{m}"
        );
        assert!(
            m.contains("結論の帯（p.takeaway）と注記（p.footnote）だけ"),
            "{m}"
        );
    }

    #[test]
    fn keeps_code_with_only_a_band_and_footnote_after_it() {
        let html = slide(&format!(
            r#"{HEAD}{}<p class="takeaway">キーは再試行をまたいで保持する。</p><p class="footnote">request は説明用。</p>"#,
            code(8)
        ));
        assert!(pre_problems(&html).is_empty(), "{:?}", pre_problems(&html));
    }

    #[test]
    fn rejects_code_taller_than_the_room_left() {
        // 見出し 1 行・導入文 2 行・帯 1 行で、収まるのは 10 行まで。描いて測ると、縮められたコードの切れ
        // （scrollHeight − clientHeight）は 10 行で 6px（下の内側の余白 16px の中）、11 行で 30px（11 行目が切れる）。
        // 帯の前の 32px と下の 28px の空きはコードより縮みにくい。
        let band = |n| {
            slide(&format!(
                r#"{HEAD}{}<p class="takeaway">再試行をまたいで保持する。</p>"#,
                code(n)
            ))
        };
        let problems = pre_problems(&band(11));
        let [PreProblem::Tall { lines, fit, .. }] = problems.as_slice() else {
            panic!("{problems:?}");
        };
        assert_eq!((*lines, *fit), (11, 10));
        assert!(pre_problems(&band(10)).is_empty());
        // 帯が無ければ 15 行まで（15 行で 2px・16 行で 26px）、注記があれば 14 行まで（14 行で 10px）。
        assert!(pre_problems(&slide(&format!("{HEAD}{}", code(15)))).is_empty());
        assert!(matches!(
            pre_problems(&slide(&format!("{HEAD}{}", code(16)))).as_slice(),
            [PreProblem::Tall { fit: 15, .. }]
        ));
        let note = |n| {
            slide(&format!(
                r#"{HEAD}{}<p class="footnote">説明用。</p>"#,
                code(n)
            ))
        };
        assert!(pre_problems(&note(14)).is_empty());
        assert!(matches!(
            pre_problems(&note(15)).as_slice(),
            [PreProblem::Tall { fit: 14, .. }]
        ));
        // 帯と注記の両方なら 9 行まで（9 行で 14px・10 行で 38px）。
        let both = |n| {
            slide(&format!(
                r#"{HEAD}{}<p class="takeaway">再試行をまたいで保持する。</p><p class="footnote">注</p>"#,
                code(n)
            ))
        };
        assert!(pre_problems(&both(9)).is_empty());
        assert!(matches!(
            pre_problems(&both(10)).as_slice(),
            [PreProblem::Tall { fit: 9, .. }]
        ));
        // 見出しを <br> で 2 行にすると、その分減る（15 行で 14px・16 行で 38px）。
        let two = |n| {
            slide(&format!(
                r#"<h2>前半<br>後半</h2><p class="lead">導入。</p>{}"#,
                code(n)
            ))
        };
        assert!(
            pre_problems(&two(15)).is_empty(),
            "{:?}",
            pre_problems(&two(15))
        );
        assert!(
            matches!(
                pre_problems(&two(16)).as_slice(),
                [PreProblem::Tall { fit: 15, .. }]
            ),
            "{:?}",
            pre_problems(&two(16))
        );
    }

    #[test]
    fn rejects_lines_wider_than_the_slide() {
        let long = format!(
            "<pre><code>const x = {};\nok();</code></pre>",
            "a".repeat(120)
        );
        let problems = pre_problems(&slide(&format!("<h2>例</h2>{long}")));
        assert!(
            matches!(problems.as_slice(), [PreProblem::Wide { chars: 131, .. }]),
            "{problems:?}"
        );
        // 和文のコメントは全角の幅で数える。
        let ja = format!("<pre><code>x = 1  # {}</code></pre>", "説明".repeat(36));
        assert!(matches!(
            pre_problems(&slide(&format!("<h2>例</h2>{ja}"))).as_slice(),
            [PreProblem::Wide { .. }]
        ));
        let ok = format!("<pre><code>x = 1  # {}</code></pre>", "説明".repeat(20));
        assert!(pre_problems(&slide(&format!("<h2>例</h2>{ok}"))).is_empty());
    }

    #[test]
    fn ignores_other_layouts_unknown_blocks_and_entities() {
        let split = format!(
            r#"<section class="layout-split"><div>{}</div></section>"#,
            code(30)
        );
        assert!(pre_problems(&split).is_empty());
        // 高さを見積もれない部品が前にあるときは、高さでは差し戻さない（後ろの部品は差し戻す）。
        let table = slide(&format!(
            "<h2>例</h2><table><tr><td>a</td></tr></table>{}",
            code(30)
        ));
        assert!(pre_problems(&table).is_empty());
        // 文字参照は 1 字に数え、前後の空の行は数えない。
        let entities = slide(&format!(
            "<h2>例</h2><pre><code>\nif (a &lt; b &amp;&amp; c) {{\n{}\n}}\n</code></pre>",
            "x".repeat(100)
        ));
        assert!(
            pre_problems(&entities).is_empty(),
            "{:?}",
            pre_problems(&entities)
        );
        assert_eq!(
            code_lines("\nif (a &lt; b) {\n}\n"),
            vec!["if (a x b) {", "}"]
        );
    }

    #[test]
    fn new_problems_skip_ones_already_in_the_deck() {
        let bad = slide(&format!(r#"<h2>例</h2>{}<ul><li>説明</li></ul>"#, code(3)));
        let deck = serde_json::json!({ "slides": [{ "id": "s1", "html": bad }] }).to_string();
        let found = pre_problems_of([("ops の 1 番目".to_string(), bad.as_str())]);
        assert_eq!(found.len(), 1);
        let replace_s1: HashMap<String, String> =
            HashMap::from([("ops の 1 番目".to_string(), "s1".to_string())]);
        assert!(new_pre_problems(found.clone(), &replace_s1, &deck).is_empty());
        let empty = serde_json::json!({ "slides": [] }).to_string();
        assert_eq!(
            new_pre_problems(found.clone(), &replace_s1, &empty).len(),
            1
        );
        // 足す操作は、デッキに同じコードの問題があっても差し戻す（足すたびに通さない）。
        assert_eq!(
            new_pre_problems(found.clone(), &HashMap::new(), &deck).len(),
            1
        );
        // 別のスライドを置き換えるときも、そのスライドの元の問題とだけ比べる。
        let deck2 = serde_json::json!({ "slides": [
            { "id": "s1", "html": bad },
            { "id": "s2", "html": slide("<h2>例</h2><p>説明</p>") }
        ] })
        .to_string();
        let replace_s2: HashMap<String, String> =
            HashMap::from([("ops の 1 番目".to_string(), "s2".to_string())]);
        assert_eq!(
            new_pre_problems(found.clone(), &replace_s2, &deck2).len(),
            1
        );
        // 同じ id のスライドが 2 枚あれば、置き換える最初の 1 枚の元の問題とだけ比べる。
        let dup = serde_json::json!({ "slides": [
            { "id": "s1", "html": slide("<h2>例</h2><p>説明</p>") },
            { "id": "s1", "html": bad }
        ] })
        .to_string();
        assert_eq!(new_pre_problems(found.clone(), &replace_s1, &dup).len(), 1);
        // 同じ操作の 2 つの問題を、元の 1 つで両方は通さない。
        let twice = vec![found[0].clone(), found[0].clone()];
        assert_eq!(new_pre_problems(twice, &replace_s1, &deck).len(), 1);
        // 元から高すぎるコードは、はみ出しを減らす編集なら通し、増やす編集なら差し戻す。
        let tall = |n| slide(&format!("{HEAD}{}", code(n)));
        let deck = serde_json::json!({ "slides": [{ "id": "s1", "html": tall(20) }] }).to_string();
        let edit = |n| {
            let html = tall(n);
            new_pre_problems(
                pre_problems_of([("ops の 1 番目".to_string(), html.as_str())]),
                &replace_s1,
                &deck,
            )
        };
        assert!(edit(18).is_empty());
        assert!(edit(20).is_empty());
        assert_eq!(edit(22).len(), 1);
    }

    #[test]
    fn counts_blank_lines_h3_spacing_and_folds_source_newlines() {
        // `<code>` の直後の改行は 1 行の高さを取る（`pre` の直後の改行 1 つと終わりの改行 1 つは取らない）。
        assert_eq!(code_lines("<code>\na\nb</code>").len(), 3);
        assert_eq!(code_lines("\na\nb\n").len(), 2);
        assert_eq!(code_lines("<code>a\nb\n\n</code>").len(), 3);
        let blank = slide(&format!(
            "<h2>例</h2><pre><code>{}visible();</code></pre>",
            "\n".repeat(30)
        ));
        assert!(
            matches!(
                pre_problems(&blank).as_slice(),
                [PreProblem::Tall { lines: 31, .. }]
            ),
            "{:?}",
            pre_problems(&blank)
        );
        // 見出しの直後の小見出しには上の間が付かない（17 行で切れ 5px・18 行で 29px）。段落の後なら付く
        // （14 行は収まり、15 行で 23px）。
        let h3 = |n| slide(&format!("<h2>例</h2><h3>小見出し</h3>{}", code(n)));
        assert!(
            pre_problems(&h3(17)).is_empty(),
            "{:?}",
            pre_problems(&h3(17))
        );
        assert!(matches!(
            pre_problems(&h3(18)).as_slice(),
            [PreProblem::Tall { fit: 17, .. }]
        ));
        let after_p = |n| {
            slide(&format!(
                "<h2>例</h2><p>説明。</p><h3>小見出し</h3>{}",
                code(n)
            ))
        };
        assert!(pre_problems(&after_p(14)).is_empty());
        assert!(matches!(
            pre_problems(&after_p(15)).as_slice(),
            [PreProblem::Tall { fit: 14, .. }]
        ));
        // 素の段落の下の間は 10px（見出し・導入文・段落の後の 15 行は切れ 12px で収まり、16 行で 36px 切れる）。
        let lead_p = |n| {
            slide(&format!(
                "<h2>例</h2><p class=\"lead\">導入。</p><p>説明。</p>{}",
                code(n)
            ))
        };
        assert!(
            pre_problems(&lead_p(15)).is_empty(),
            "{:?}",
            pre_problems(&lead_p(15))
        );
        assert!(matches!(
            pre_problems(&lead_p(16)).as_slice(),
            [PreProblem::Tall { fit: 15, .. }]
        ));
        // 導入文のソースの改行は空白に畳まれる（行を増やさない）。
        let folded = slide(&format!(
            "<h2>例</h2><p class=\"lead\">短い説明。\n続き。</p>{}",
            code(16)
        ));
        let spaced = slide(&format!(
            "<h2>例</h2><p class=\"lead\">短い説明。 続き。</p>{}",
            code(16)
        ));
        assert_eq!(pre_problems(&folded), pre_problems(&spaced));
    }

    #[test]
    fn edits_compare_widths_not_character_counts() {
        let wide = |line: &str| {
            slide(&format!(
                "<h2>例</h2><pre><code>const x = 1;\n{line}</code></pre>"
            ))
        };
        let deck =
            serde_json::json!({ "slides": [{ "id": "s1", "html": wide(&"a".repeat(120)) }] })
                .to_string();
        let replace_s1: HashMap<String, String> =
            HashMap::from([("ops の 1 番目".to_string(), "s1".to_string())]);
        let edit = |line: String| {
            let html = wide(&line);
            new_pre_problems(
                pre_problems_of([("ops の 1 番目".to_string(), html.as_str())]),
                &replace_s1,
                &deck,
            )
        };
        assert!(edit("a".repeat(115)).is_empty());
        // 字の数は減っても、全角にして幅が増えたら差し戻す。
        assert_eq!(edit("あ".repeat(80)).len(), 1);
    }

    #[test]
    fn tabs_advance_to_the_next_tab_stop() {
        // タブは次の 8 字ごとの位置まで進む（描いて測ると、`1234567\t` を 12 回と `x` の行は欧字 97 字分）。
        assert_eq!(mono_width("1234567\t"), 8 * 62);
        assert_eq!(mono_width("\t\t"), 16 * 62);
        assert_eq!(mono_width("あ\tx"), 9 * 62);
        let tabs = slide(&format!(
            "<h2>例</h2><pre><code>{}x</code></pre>",
            "1234567\t".repeat(12)
        ));
        assert!(pre_problems(&tabs).is_empty(), "{:?}", pre_problems(&tabs));
    }

    #[test]
    fn splits_the_shrink_between_blocks_and_reads_labels_and_lone_leads() {
        // コードが 2 つあると、縮む高さは行の数に比べて分かれる。描いて測ると、見出し・小見出しの後の 8 行 2 つは
        // どちらも 14px の切れ（下の内側の余白の中）、9 行 2 つは 38px。2 行と 15 行では 15 行の方が 46px 切れる。
        let two = |a: usize, b: usize| {
            slide(&format!(
                "<h2>短い見出し</h2><h3>小見出し</h3>{}{}",
                code(a),
                code(b)
            ))
        };
        assert!(
            pre_problems(&two(8, 8)).is_empty(),
            "{:?}",
            pre_problems(&two(8, 8))
        );
        assert!(matches!(
            pre_problems(&two(9, 9)).as_slice(),
            [PreProblem::Tall {
                lines: 18,
                fit: 16,
                ..
            }]
        ));
        assert!(matches!(
            pre_problems(&two(2, 15)).as_slice(),
            [PreProblem::Tall { lines: 17, .. }]
        ));
        // 見出しの直後でない導入文は 20px（全角 55 字で 2 行）。描いて測ると 15 行で 1px、16 行で 25px 切れる。
        let lead = |n| {
            slide(&format!(
                r#"<h2>短い見出し</h2><p class="eyebrow">章</p><p class="lead">{}</p>{}"#,
                "あ".repeat(55),
                code(n)
            ))
        };
        assert!(
            pre_problems(&lead(15)).is_empty(),
            "{:?}",
            pre_problems(&lead(15))
        );
        assert!(matches!(
            pre_problems(&lead(16)).as_slice(),
            [PreProblem::Tall { fit: 15, .. }]
        ));
        // 見出しの直後でない章ラベルは高さを取る（15 行で 10px、16 行で 34px 切れる）。
        let label = |n| {
            slide(&format!(
                r#"<h2>短い見出し</h2><p class="lead">短い説明</p><p class="eyebrow">章</p>{}"#,
                code(n)
            ))
        };
        assert!(
            pre_problems(&label(15)).is_empty(),
            "{:?}",
            pre_problems(&label(15))
        );
        assert!(matches!(
            pre_problems(&label(16)).as_slice(),
            [PreProblem::Tall { fit: 15, .. }]
        ));
    }

    #[test]
    fn folds_runs_of_spaces_and_counts_wide_letters_in_text() {
        // 改行と字下げで整えた導入文は、空白が 1 つに畳まれて 1 行（描いて測ると、コード 16 行で切れ 0、17 行で 17px）。
        let indented = |n| {
            slide(&format!(
                "<h2>短い見出し</h2><p class=\"lead\">{}\n        {}</p>{}",
                "あ".repeat(30),
                "あ".repeat(29),
                code(n)
            ))
        };
        assert!(
            pre_problems(&indented(16)).is_empty(),
            "{:?}",
            pre_problems(&indented(16))
        );
        assert!(matches!(
            pre_problems(&indented(17)).as_slice(),
            [PreProblem::Tall { fit: 16, .. }]
        ));
        // 幅の広い欧字（W）の多い導入文は 2 行になる（15 行で 2px、16 行で 26px 切れる）。
        let wide = |n| {
            slide(&format!(
                "<h2>短い見出し</h2><p class=\"lead\">{}</p>{}",
                "WWW ".repeat(24),
                code(n)
            ))
        };
        assert!(
            pre_problems(&wide(15)).is_empty(),
            "{:?}",
            pre_problems(&wide(15))
        );
        assert!(matches!(
            pre_problems(&wide(16)).as_slice(),
            [PreProblem::Tall { fit: 15, .. }]
        ));
    }

    #[test]
    fn counts_accented_letters_as_narrow_and_symbols_as_wide() {
        // 描いて測ると、é の 110 字は 914px（a は 825px）で収まり、140 字は 1163px で切れる。結合文字は幅を取らない。
        // ① は 1em で、69 字は 1035px、70 字は 1050px（本文の幅 1048px を越える）。
        let line = |text: String| slide(&format!("<h2>例</h2><pre><code>{text}</code></pre>"));
        assert!(pre_problems(&line("é".repeat(110))).is_empty());
        assert!(pre_problems(&line("e\u{301}".repeat(110))).is_empty());
        assert!(matches!(
            pre_problems(&line("é".repeat(140))).as_slice(),
            [PreProblem::Wide { .. }]
        ));
        assert!(pre_problems(&line("①".repeat(69))).is_empty());
        assert!(matches!(
            pre_problems(&line("①".repeat(70))).as_slice(),
            [PreProblem::Wide { .. }]
        ));
        assert_eq!(mono_width("λé"), 2 * 62);
        assert_eq!(mono_width("→あ"), 200);
    }

    #[test]
    fn measures_height_even_with_a_wide_line() {
        // 幅の問題があっても高さは測る（元から幅の問題があるスライドに行を足す編集を、高さで差し戻す）。
        let wide = "a".repeat(120);
        let code_of = |n: usize| {
            let mut lines = vec!["const x = 1;".to_string(), wide.clone()];
            lines.extend((0..n).map(|i| format!("const v{i} = {i};")));
            slide(&format!(
                "<h2>例</h2><pre><code>{}</code></pre>",
                lines.join("\n")
            ))
        };
        let deck =
            serde_json::json!({ "slides": [{ "id": "s1", "html": code_of(1) }] }).to_string();
        let replace_s1: HashMap<String, String> =
            HashMap::from([("ops の 1 番目".to_string(), "s1".to_string())]);
        let edit = |n| {
            let html = code_of(n);
            new_pre_problems(
                pre_problems_of([("ops の 1 番目".to_string(), html.as_str())]),
                &replace_s1,
                &deck,
            )
        };
        assert!(edit(1).is_empty());
        let added = edit(100);
        assert!(
            matches!(added.as_slice(), [(_, PreProblem::Tall { lines: 102, .. })]),
            "{added:?}"
        );
    }

    #[test]
    fn reads_br_as_a_line_break_and_quoted_gt_inside_tags() {
        // <br> で分けたコードの行は、1 行に続けて数えない。
        let lines: Vec<String> = (0..10).map(|i| format!("const v{i} = {i};")).collect();
        let br = slide(&format!(
            "<h2>例</h2><pre><code>{}</code></pre>",
            lines.join("<br>")
        ));
        assert!(pre_problems(&br).is_empty(), "{:?}", pre_problems(&br));
        assert_eq!(code_lines("a;<br>b;<BR/>c;").len(), 3);
        // 引用符の中の `>` でタグを切らない（class を落として帯を後ろの部品と読まない）。
        let quoted = slide(&format!(
            r#"<h2>例</h2>{}<p style="--k:'>'" class="takeaway">結論。</p>"#,
            code(5)
        ));
        assert!(
            pre_problems(&quoted).is_empty(),
            "{:?}",
            pre_problems(&quoted)
        );
        let section = format!(
            r#"<section style="--k:'>'" class="layout-content"><h2>例</h2>{}<ul><li>説明</li></ul></section>"#,
            code(3)
        );
        assert!(matches!(
            pre_problems(&section).as_slice(),
            [PreProblem::After { .. }]
        ));
    }
}
