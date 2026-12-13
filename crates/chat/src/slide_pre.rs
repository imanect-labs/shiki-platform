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
/// 描画と同じく 1 つに畳む。先頭の `<br>` と続く `<br>` は空の行を 1 行ずつ取り、終わりの `<br>` 1 つは行を足さない
/// （描画と同じ）ので、改行は残して前後の空白だけを除く。幅に収まれば 1 行。収まらなければ、fit.ts の lines と同じく幅を 1.04 倍に取り、文節で折り返す
/// 1 行あたり 2.5 字の空きを見込んで数える。描いて測った導入文・見出し・小見出し・帯 1,630 通り（和文と欧文の製品名・数の
/// 混ざる文）で、行を少なく数えたものは無かった。
fn wrapped(text: &str, width: f64, px: f64, bold: bool) -> f64 {
    let lines: f64 = text
        .trim_matches(|c: char| c != '\n' && c.is_whitespace())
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
    /// コードが下端に収まらない（`lines` 行・収まるのは `fit` 行まで）。`over` は最も長いコードが縮む高さ（px）。
    Tall {
        first: String,
        lines: usize,
        fit: usize,
        over: usize,
    },
    /// 行が本文の幅を越える（最も長い行の字の数）。
    Wide {
        first: String,
        chars: usize,
        width: usize,
    },
}

impl PreProblem {
    /// 同じコードの同じ種類の問題か見分ける鍵と、はみ出しの大きさ（後ろの部品は 0・高さは最も長いコードが縮む高さ・
    /// 幅は行の表示幅）。高さを越えた行の数で比べると、行の数を変えずにコードどうしの行を付け替えて最も長いコードの
    /// 縮みを増やす編集を通してしまう（縮みは各コードの行の数に比べて分かれる）。
    fn key(&self) -> ((u8, &str), usize) {
        match self {
            Self::After { first, .. } => ((0, first), 0),
            Self::Tall { first, over, .. } => ((1, first), *over),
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
    // 行末の空白は見えないので、切れても字は欠けない（コードの枠は overflow: hidden）。除いた幅で比べる。
    let widest = pres
        .iter()
        .flatten()
        .map(|line| line.trim_end())
        .max_by_key(|line| mono_width(line));
    if let Some(line) = widest {
        // 15px の字で、幅（em の 100 分の 1）× 15 ÷ 100 が px。
        if mono_width(line) * 15 > CODE_WIDTH * 100 {
            problems.push(PreProblem::Wide {
                first: first.clone(),
                chars: line.chars().count(),
                width: mono_width(line),
            });
        }
    }
    // 高さは、ほかの問題があっても測る（幅の問題が元からあるスライドで、行を足して下端で切れる編集を通さない）。
    // 後ろに見積もれない部品のあるスライドは fit_lines が None を返す。
    let lines: usize = pres.iter().map(Vec::len).sum();
    let longest = pres.iter().map(Vec::len).max().unwrap_or(0);
    if let Some(Fit { fit, over }) = fit_lines(&children, lines, longest) {
        if lines > fit {
            problems.push(PreProblem::Tall {
                first,
                lines,
                fit,
                over,
            });
        }
    }
    problems
}

/// 下端に収まるコードの行の数と、最も長いコードが縮む高さ。
struct Fit {
    fit: usize,
    over: usize,
}

/// コードの行が合わせて何行まで下端に収まるか。コードのほかの部品の高さを見積もれないときは None。縮む高さは各コードの
/// 行の数に比べて分かれるので、最も長いコード（`longest` 行）の縮みが下の内側の余白に収まるかで決める（合わせて `lines` 行）。
fn fit_lines(children: &[Child<'_>], lines: usize, longest: usize) -> Option<Fit> {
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
    let space = bottom - used - pres - SLACK;
    let room = space + CODE_BOTTOM_PAD * share;
    // 収まる行の数（スライド 1 枚のコードは数百行に届かないので、そこで打ち切る）。
    let fit = (0u16..500)
        .take_while(|n| f64::from(n + 1) * CODE_LINE <= room)
        .count();
    // 最も長いコードの縮み（px）は、はみ出し全体 ÷ share。
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let over = ((lines as f64 * CODE_LINE - space) / share).ceil().max(0.0) as usize;
    Some(Fit { fit, over })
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
        PreProblem::Tall {
            first, lines, fit, ..
        } => format!(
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
#[path = "slide_pre/tests.rs"]
mod tests;
