//! 字の幅と行の折り返しの見積もり。
//!
//! 描く書体は端末で変わるので、よく使われる和文ゴシックの幅から少し広めに取る。折り返しは描画の CSS
//! （`word-break: auto-phrase`・禁則）に合わせ、文節の頭と見なせる所だけで切る。

use unicode_width::UnicodeWidthChar;

/// 字とその見た目（同じ段落の中で大きさ・太さが変わる）。
#[derive(Debug, Clone, Copy)]
pub(super) struct Glyph {
    pub(super) c: char,
    pub(super) size: f64,
    pub(super) bold: bool,
    pub(super) spacing: f64,
    /// 行の高さ（px）。
    pub(super) line: f64,
    /// `<br>`（字ではなく改行）。
    pub(super) br: bool,
}

/// 折り返した 1 行（幅・行の高さ・いちばん大きい字・先頭の字の番号）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Row {
    pub(super) width: f64,
    pub(super) height: f64,
    pub(super) size: f64,
    pub(super) start: usize,
}

fn wide(c: char) -> bool {
    !c.is_ascii() && c.width_cjk() == Some(2)
}

/// 和文の字（かな・漢字・ハングル以外の約物は含まない）。
fn ideograph(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '々')
}

fn hiragana(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{309f}')
}

/// 字の送り（em）。
fn advance(c: char, bold: bool) -> f64 {
    let base = match c {
        '\u{200b}'..='\u{200d}' | '\u{feff}' => return 0.0,
        ' ' | '\u{a0}' => return 0.25,
        'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' => 0.29,
        'f' | 'r' | 't' | '(' | ')' | '[' | ']' | '-' | '{' | '}' | '"' | '/' => 0.37,
        'm' | 'w' | 'M' | 'W' | '%' | '@' => 0.89,
        'A'..='Z' | '&' => 0.66,
        _ if c.is_ascii() => 0.57,
        '\u{ff61}'..='\u{ff9f}' => return 0.5,
        _ if wide(c) => return 1.0,
        _ if c.width() == Some(0) => return 0.0,
        _ => 0.6,
    };
    if bold {
        base + 0.025
    } else {
        base
    }
}

/// 和文と数字・英字のあいだに表示側が入れる空き（`text-autospace`）。
fn autospace(a: char, b: char) -> f64 {
    let alnum = |c: char| c.is_ascii_alphanumeric();
    if (ideograph(a) && alnum(b)) || (alnum(a) && ideograph(b)) {
        0.125
    } else {
        0.0
    }
}

const NO_START: &str = "、。，．・：；？！」』）］｝〉》】〕ーぁぃぅぇぉっゃゅょァィゥェォッャュョヵヶ々〜～…‥,.!?:;)]}%％";
const NO_END: &str = "「『（［｛〈《【〔([{";

/// a と b のあいだで行を分けられるか（文節の頭・句読点の後・空白の後）。
fn breakable(a: char, b: char) -> bool {
    if a == ' ' || b == ' ' {
        return true;
    }
    if NO_START.contains(b) || NO_END.contains(a) {
        return false;
    }
    if !wide(a) && !wide(b) {
        return a == '-';
    }
    if NO_START.contains(a) && !ideograph(a) {
        // 数字の後ろの % や . は語の続き。
        return wide(a);
    }
    if NO_END.contains(b) {
        return true;
    }
    hiragana(a) && !hiragana(b)
}

fn width_after(prev: Option<char>, g: &Glyph) -> f64 {
    let gap = prev.map_or(0.0, |p| autospace(p, g.c));
    (advance(g.c, g.bold) + gap) * g.size + g.spacing
}

/// 折り返さずに並べた幅（`<br>` で分けた最も長い行）。
pub(super) fn max_width(glyphs: &[Glyph]) -> f64 {
    wrap(glyphs, f64::INFINITY)
        .iter()
        .fold(0.0, |w, r| w.max(r.width))
}

/// 幅 `limit` で折り返す。
pub(super) fn wrap(glyphs: &[Glyph], limit: f64) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut from = 0;
    for (i, g) in glyphs.iter().enumerate() {
        if g.br {
            wrap_line(glyphs, from, i, limit, &mut rows, Some(g));
            from = i + 1;
        }
    }
    if from < glyphs.len() {
        wrap_line(glyphs, from, glyphs.len(), limit, &mut rows, None);
    }
    rows
}

fn wrap_line(
    glyphs: &[Glyph],
    from: usize,
    to: usize,
    limit: f64,
    rows: &mut Vec<Row>,
    br: Option<&Glyph>,
) {
    let empty = |start: usize| Row {
        width: 0.0,
        height: 0.0,
        size: 0.0,
        start,
    };
    if from == to {
        if let Some(g) = br {
            rows.push(Row {
                height: g.line,
                size: 0.0,
                ..empty(from)
            });
        }
        return;
    }
    let grow = |row: &mut Row, g: &Glyph, w: f64| {
        row.width += w;
        row.height = row.height.max(g.line);
        row.size = row.size.max(g.size);
    };
    let mut row = empty(from);
    let mut i = from;
    while i < to {
        // 切れない塊 [i, end) とその幅。
        let mut end = i + 1;
        while end < to && !breakable(glyphs[end - 1].c, glyphs[end].c) {
            end += 1;
        }
        let first_prev = (i > row.start).then(|| glyphs[i - 1].c);
        let mut w = width_after(first_prev, &glyphs[i]);
        for k in i + 1..end {
            w += width_after(Some(glyphs[k - 1].c), &glyphs[k]);
        }
        if glyphs[i].c == ' ' {
            // 行末の空白は幅に数えず、行頭の空白は捨てる。
            if row.width > 0.0 {
                let next = glyphs.get(i + 1).filter(|_| i + 1 < to);
                let fits = next.is_some_and(|n| row.width + w + width_after(None, n) <= limit);
                if fits {
                    grow(&mut row, &glyphs[i], w);
                }
            }
            i += 1;
            continue;
        }
        if row.width > 0.0 && row.width + w > limit + 0.5 {
            rows.push(row);
            row = empty(i);
            continue;
        }
        if w > limit + 0.5 {
            // 1 行に入らない塊は字ごとに折る（`overflow-wrap: anywhere`）。
            for k in i..end {
                let prev = (k > row.start).then(|| glyphs[k - 1].c);
                let cw = width_after(prev, &glyphs[k]);
                if row.width > 0.0 && row.width + cw > limit + 0.5 {
                    rows.push(row);
                    row = empty(k);
                }
                grow(&mut row, &glyphs[k], cw);
            }
        } else {
            for k in i..end {
                let prev = (k > row.start).then(|| glyphs[k - 1].c);
                let cw = width_after(prev, &glyphs[k]);
                grow(&mut row, &glyphs[k], cw);
            }
        }
        i = end;
    }
    rows.push(row);
}
