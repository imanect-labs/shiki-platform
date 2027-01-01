//! 自由なデザインのスライドの崩れの検査（design §4.8.3）。
//!
//! `style` に書かれた px の数値と字幅の表だけから配置を見積もり、描画はしない（サーバーにブラウザを置かない）。
//! 見つけるのは 6 種類: 版面からのはみ出し・箱と面からのはみ出し・行どうしの重なり・上に載った面による隠れ・
//! 下限より小さい字・地とのコントラスト不足。計算で読めない書き方は「問題なし」に
//! せず、読める書き方へ直させる。入力は**サニタイズ済みの HTML**（[`collab::slide::sanitize_html`] の後）。
//!
//! すべて純関数なので、呼ぶ場所（ツールの実行時・承認の前）を選ばない。

// 座標と色の計算なので、x・y・w・h などの 1 字の名前を使う。
#![allow(clippy::many_single_char_names)]
// 数は上限（要素 4,000・画面 1280×720 前後）の中なので、f64 と整数の変換で値は欠けない。
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

mod dom;
mod flow;
mod look;
mod style;
mod table;
mod text;

#[cfg(test)]
mod tests;

use flow::{Layout, Look, Order, Rect, Text, HEIGHT, WIDTH};
use style::{Fill, Rgba};

/// 本文に使ってよい字の大きさの下限（px・pptx では 12pt）。
pub const MIN_FONT_PX: f64 = 16.0;
/// 文字と地のコントラスト比の下限（大きい字は 3）。
const MIN_CONTRAST: f64 = 4.5;
const MIN_CONTRAST_LARGE: f64 = 3.0;
/// 下限にわずかに届かないだけの対比は差し戻さない（見分けのつかない差で、作り直しの 1 手を使わない）。
const CONTRAST_SLACK: f64 = 0.3;

/// スライド 1 枚の作り方。ファイルには持たず、HTML から決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Design {
    /// テーマとクラスで作る（印の無い今までのスライドを含む）。
    Theme,
    /// 位置と見た目を `style` に書いて作る（公式テンプレート・取り込んだスライドを含む）。
    Free,
}

/// スライドの作り方を見分ける。`layout-free` の印があるか、レイアウトのクラスを使わずに絶対配置で描いたものが
/// 自由なデザイン。**どちらの印も無いスライドはテーマ**とし、今までの見え方と検査を変えない。
/// 画面側の `isFreeDesign`（`web/src/lib/slides/design.ts`）と同じ決め方（`free-design-cases.json` で両方を確かめる）。
pub fn design_of(html: &str) -> Design {
    let mut layout = false;
    for tag in crate::slide_templates::classed_tags(html) {
        for class in tag.class.split_ascii_whitespace() {
            if class == "layout-free" {
                return Design::Free;
            }
            layout |= class.starts_with("layout-");
        }
    }
    if !layout && has_absolute(html) {
        Design::Free
    } else {
        Design::Theme
    }
}

/// `style="…position:absolute…"` を持つ要素があるか。
fn has_absolute(html: &str) -> bool {
    dom::parse(html).is_none_or(|dom| {
        dom.nodes
            .iter()
            .any(|n| style::Decls::parse(&n.style).is("position", "absolute"))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    OutOfSlide,
    TooTall,
    TooWide,
    OutOfCard,
    Overlap,
    Hidden,
    TooSmall,
    LowContrast,
    Unmeasured,
}

/// 見つけた崩れ 1 つ。
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub kind: Kind,
    /// 問題の文字（先頭だけ）。
    pub text: String,
    /// 人とモデルが読む説明（文字の引用と数字を含む）。
    pub detail: String,
    /// 程度（px か、対比の足りない分）。編集の前より悪くなったかを比べるのに使う。
    pub amount: f64,
    /// 位置（左上）。
    pub at: (f64, f64),
}

/// 1 枚の検査の結果。
#[derive(Debug, Default)]
pub struct Report {
    pub problems: Vec<Problem>,
    /// グラフなど表示側が組む部品で、配置を調べていないものの数。
    pub unchecked: usize,
}

/// 文字の先頭を引用する。
fn quote(text: &str) -> String {
    const MAX: usize = 18;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(MAX) {
        Some((at, _)) => format!("「{}…」", &text[..at]),
        None => format!("「{text}」"),
    }
}

/// スライド 1 枚を調べる。`bg` はスライドの地の色（`bg.color`）、`theme_bg` は指定が無いときの地。
pub fn check(html: &str, bg: Option<&str>, theme_bg: &str) -> Report {
    let mut report = Report::default();
    let Some(dom) = dom::parse(html) else {
        report.problems.push(unmeasured(
            html,
            "要素か文字が多すぎる（1 枚に詰め込まず、スライドを分ける）",
        ));
        return report;
    };
    let reset = dom
        .nodes
        .iter()
        .any(|n| n.class.split_ascii_whitespace().any(|c| c == "layout-free"));
    let layout = flow::layout(&dom, reset);
    if layout.too_big {
        report.problems.push(unmeasured(
            html,
            "行が多すぎる（1 枚に詰め込まず、スライドを分ける）",
        ));
        return report;
    }
    let ground = bg
        .and_then(style::color)
        .or_else(|| style::color(theme_bg))
        .unwrap_or(Rgba::WHITE)
        .over(Rgba::WHITE);
    report.unchecked = layout.unchecked.len();
    for (text, why) in &layout.unmeasured {
        report.problems.push(Problem {
            kind: Kind::Unmeasured,
            text: quote(text),
            detail: format!("{}は調べられない: {why}", quote(text)),
            amount: 0.0,
            at: (0.0, 0.0),
        });
    }
    let decoration: Vec<bool> = layout
        .texts
        .iter()
        .map(|t| is_decoration(t, &layout, ground))
        .collect();
    out_of_slide(&layout, &mut report.problems);
    out_of_box(&layout, &mut report.problems);
    overlaps(&layout, &decoration, &mut report.problems);
    hidden(&layout, &mut report.problems);
    small(&layout, &mut report.problems);
    contrast(&layout, &decoration, ground, &mut report.problems);
    report
}

fn unmeasured(html: &str, why: &str) -> Problem {
    let text = crate::slide_values::text_of(&html.chars().take(2_000).collect::<String>());
    Problem {
        kind: Kind::Unmeasured,
        text: quote(&text),
        detail: format!("調べられない: {why}"),
        amount: 0.0,
        at: (0.0, 0.0),
    }
}

/// 書体の違いで出る幅の差の見込み（これ以内のはみ出しは問題にしない）。
fn slack(width: f64) -> f64 {
    4.0 + width * 0.02
}

fn first(t: &Text) -> (f64, f64) {
    t.lines.first().map_or((0.0, 0.0), |l| (l.x, l.y))
}

fn px(v: f64) -> i64 {
    v.ceil() as i64
}

fn out_of_slide(layout: &Layout, out: &mut Vec<Problem>) {
    for t in &layout.texts {
        let mut sides = [0.0f64; 4];
        for l in &t.lines {
            let s = slack(l.w);
            for (side, over, allow) in [
                (0, -l.y, 2.0),
                (1, l.right() - WIDTH, s),
                (2, l.bottom() - HEIGHT, 2.0),
                (3, -l.x, 2.0),
            ] {
                if over > allow {
                    sides[side] = sides[side].max(over);
                }
            }
        }
        for (over, name) in sides.iter().zip(["上", "右", "下", "左"]) {
            if *over > 0.0 {
                out.push(Problem {
                    kind: Kind::OutOfSlide,
                    text: quote(&t.content),
                    detail: format!(
                        "{}がスライドの{name}へ {}px はみ出す",
                        quote(&t.content),
                        px(*over)
                    ),
                    amount: *over,
                    at: first(t),
                });
            }
        }
    }
}

/// 高さ・幅を決めた箱と、後ろに敷いたカードからのはみ出し。
fn out_of_box(layout: &Layout, out: &mut Vec<Problem>) {
    for s in &layout.spills {
        let (have, kind, side) = if s.horizontal {
            (s.rect.w, Kind::TooWide, "幅")
        } else {
            (s.rect.h, Kind::TooTall, "高さ")
        };
        let over = s.need - have;
        if over <= 3.0 {
            continue;
        }
        out.push(Problem {
            kind,
            text: quote(&s.text),
            detail: format!(
                "{}が箱の{side}に入らない（箱 {}px・文字 {}px で {}px 足りない）",
                quote(&s.text),
                px(have),
                px(s.need),
                px(over)
            ),
            amount: over,
            at: (s.rect.x, s.rect.y),
        });
    }
    for t in &layout.texts {
        let Some(head) = t.lines.first() else {
            continue;
        };
        // 最初の行の上半分が乗っている、いちばん手前の面を、この文字のカードとみなす。
        let card = layout
            .paints
            .iter()
            .filter(|p| {
                p.order < t.order
                    && !matches!(p.fill, Some(Fill::Unknown))
                    && p.rect.w * p.rect.h < WIDTH * HEIGHT * 0.9
                    && p.rect.contains(head.x, head.y)
                    && p.rect.contains(head.x, head.y + head.h / 2.0)
            })
            .max_by_key(|p| p.order);
        let Some(card) = card else { continue };
        let down = t
            .lines
            .iter()
            .fold(0.0f64, |m, l| m.max(l.bottom() - card.rect.bottom()));
        let right = t.lines.iter().fold(0.0f64, |m, l| {
            m.max(l.right() - card.rect.right() - slack(l.w))
        });
        for (over, allow, name) in [(down, 3.0, "下"), (right, 0.0, "右")] {
            if over > allow {
                out.push(Problem {
                    kind: Kind::OutOfCard,
                    text: quote(&t.content),
                    detail: format!(
                        "{}が後ろの面（left {}・top {}・{}×{}px）の{name}へ {}px はみ出す",
                        quote(&t.content),
                        px(card.rect.x),
                        px(card.rect.y),
                        px(card.rect.w),
                        px(card.rect.h),
                        px(over)
                    ),
                    amount: over,
                    at: first(t),
                });
            }
        }
    }
}

fn overlaps(layout: &Layout, decoration: &[bool], out: &mut Vec<Problem>) {
    let bounds: Vec<Rect> = layout.texts.iter().map(bounds).collect();
    for (i, a) in layout.texts.iter().enumerate() {
        for (j, b) in layout.texts.iter().enumerate().skip(i + 1) {
            let (w, h) = bounds[i].overlap(bounds[j]);
            if decoration[i] || decoration[j] || w <= 0.0 || h <= 0.0 {
                continue;
            }
            let mut worst = (0.0f64, 0.0f64);
            for la in &a.lines {
                for lb in &b.lines {
                    let (w, h) = la.overlap(*lb);
                    if w > slack(la.w.max(lb.w)) && h > TOUCH && w * h > worst.0 * worst.1 {
                        worst = (w, h);
                    }
                }
            }
            if worst.0 > 0.0 {
                out.push(Problem {
                    kind: Kind::Overlap,
                    text: quote(&a.content),
                    detail: format!(
                        "{}と{}が重なる（横 {}px・縦 {}px）",
                        quote(&a.content),
                        quote(&b.content),
                        px(worst.0),
                        px(worst.1)
                    ),
                    amount: worst.1,
                    at: first(b),
                });
            }
        }
    }
}

fn bounds(t: &Text) -> Rect {
    let mut it = t.lines.iter();
    let Some(head) = it.next() else {
        return Rect::default();
    };
    let (mut x, mut y, mut r, mut b) = (head.x, head.y, head.right(), head.bottom());
    for l in it {
        (x, y) = (x.min(l.x), y.min(l.y));
        (r, b) = (r.max(l.right()), b.max(l.bottom()));
    }
    Rect {
        x,
        y,
        w: r - x,
        h: b - y,
    }
}

/// 縦にこれ以上かかれば重なりとみなす（字の枠どうしが触れた時点で、行がつぶれて読みにくい）。
const TOUCH: f64 = 0.5;

/// 後から（上に）置いた面・画像が文字を隠す。
fn hidden(layout: &Layout, out: &mut Vec<Problem>) {
    for t in &layout.texts {
        let all = bounds(t);
        for p in layout.paints.iter().filter(|p| p.order > t.order) {
            let solid = match &p.fill {
                None => 0.0,
                Some(Fill::Solid(c)) => c.a,
                Some(Fill::Linear(_, stops)) => stops.iter().map(|s| s.1.a).fold(1.0f64, f64::min),
                Some(Fill::Unknown) => 1.0,
            } * p.opacity;
            // 丸は四隅が空くので、内側だけを見る。
            let inset = if p.round { 0.15 } else { 0.0 };
            let rect = Rect {
                x: p.rect.x + p.rect.w * inset,
                y: p.rect.y + p.rect.h * inset,
                w: p.rect.w * (1.0 - 2.0 * inset),
                h: p.rect.h * (1.0 - 2.0 * inset),
            };
            let (w, h) = all.overlap(rect);
            if solid < 0.5 || w <= 0.0 || h <= 0.0 {
                continue;
            }
            let worst = t
                .lines
                .iter()
                .map(|l| (l.overlap(rect), *l))
                .filter(|((w, h), l)| *w > slack(l.w) && *h > l.h * 0.25)
                .map(|(o, _)| o)
                .max_by(|a, b| (a.0 * a.1).total_cmp(&(b.0 * b.1)));
            if let Some((w, h)) = worst {
                out.push(Problem {
                    kind: Kind::Hidden,
                    text: quote(&t.content),
                    detail: format!(
                        "{}が、後に書いた図形か画像（left {}・top {}・{}×{}px）に隠れる（横 {}px・縦 {}px）",
                        quote(&t.content),
                        px(p.rect.x),
                        px(p.rect.y),
                        px(p.rect.w),
                        px(p.rect.h),
                        px(w),
                        px(h)
                    ),
                    amount: h,
                    at: first(t),
                });
                break;
            }
        }
    }
}

fn small(layout: &Layout, out: &mut Vec<Problem>) {
    for t in &layout.texts {
        if t.min_size < MIN_FONT_PX - 0.1 {
            out.push(Problem {
                kind: Kind::TooSmall,
                text: quote(&t.content),
                detail: format!("{}の字が {:.0}px で小さい", quote(&t.content), t.min_size),
                amount: MIN_FONT_PX - t.min_size,
                at: first(t),
            });
        }
    }
}

/// 点 (x, y) で `order` より下に見える色。画像など色の分からない面があれば None。
/// 2 つ目は、スライドの地の上に面があるか。
fn ground_at(layout: &Layout, order: Order, x: f64, y: f64, slide: Rgba) -> (Option<Rgba>, bool) {
    let mut under: Vec<_> = layout
        .paints
        .iter()
        .filter(|p| p.order < order && p.fill.is_some() && p.rect.contains(x, y))
        .collect();
    under.sort_by_key(|p| p.order);
    let mut ground = Some(slide);
    for p in &under {
        let at = p
            .fill
            .as_ref()
            .and_then(|f| f.at(x - p.rect.x, y - p.rect.y, p.rect.w, p.rect.h));
        ground = match at {
            Some(c) => {
                let c = Rgba {
                    a: c.a * p.opacity,
                    ..c
                };
                match ground {
                    Some(g) => Some(c.over(g)),
                    None if c.a > 0.95 => Some(Rgba { a: 1.0, ..c }),
                    None => None,
                }
            }
            None => None,
        };
    }
    (ground, !under.is_empty())
}

/// 見た目の色（地に重ねた後）と、地とのコントラスト比。地が分からなければ None。
fn ratio(layout: &Layout, t: &Text, look: &Look, slide: Rgba) -> Option<(f64, Rgba, Rgba)> {
    let mut worst: Option<(f64, Rgba, Rgba)> = None;
    for l in t.lines.iter().take(20) {
        let (ground, on_paint) =
            ground_at(layout, t.order, l.x + l.w / 2.0, l.y + l.h / 2.0, slide);
        let mut ground = ground?;
        if let Some(back) = look.back {
            ground = back.over(ground);
        }
        let color = match look.color {
            Some(c) => c,
            // 色の指定が無い文字は、スライドの地の上なら表示側が読める色を選ぶ。
            None if !on_paint && look.back.is_none() => continue,
            None => style::color("#334155")?,
        };
        let color = Rgba {
            a: color.a * look.opacity,
            ..color
        }
        .over(ground);
        let r = color.contrast(ground);
        if worst.is_none_or(|w| r < w.0) {
            worst = Some((r, color, ground));
        }
    }
    worst
}

/// 地に溶かした大きな字（背景の数字や英字）は飾りとみなし、重なりと対比を問わない。
fn is_decoration(t: &Text, layout: &Layout, slide: Rgba) -> bool {
    t.looks.iter().all(|look| {
        look.size >= 72.0 && ratio(layout, t, look, slide).is_some_and(|(r, _, _)| r < 1.6)
    })
}

fn contrast(layout: &Layout, decoration: &[bool], slide: Rgba, out: &mut Vec<Problem>) {
    for (t, decoration) in layout.texts.iter().zip(decoration) {
        if *decoration {
            continue;
        }
        let mut worst: Option<(f64, f64, Rgba, Rgba)> = None;
        for look in &t.looks {
            let large = look.size >= 24.0 || (look.bold && look.size >= 18.6);
            let need = if large {
                MIN_CONTRAST_LARGE
            } else {
                MIN_CONTRAST
            };
            let Some((r, color, ground)) = ratio(layout, t, look, slide) else {
                continue;
            };
            if r < need - CONTRAST_SLACK && worst.is_none_or(|w| need - r > w.1 - w.0) {
                worst = Some((r, need, color, ground));
            }
        }
        if let Some((r, need, color, ground)) = worst {
            out.push(Problem {
                kind: Kind::LowContrast,
                text: quote(&t.content),
                detail: format!(
                    "{}と地の対比が {r:.1}（文字 {}・地 {}。{need} 以上にする）",
                    quote(&t.content),
                    color.hex(),
                    ground.hex()
                ),
                amount: need - r,
                at: first(t),
            });
        }
    }
}

/// 編集の前からあった崩れか（同じ種類で、同じ文字か同じ場所にあり、目立って悪くなっていない）。
fn existed(p: &Problem, before: &[Problem]) -> bool {
    before.iter().any(|b| {
        let near = (p.at.0 - b.at.0).abs() < 24.0 && (p.at.1 - b.at.1).abs() < 24.0;
        b.kind == p.kind && (b.text == p.text || near) && p.amount <= b.amount * 1.1 + 4.0
    })
}

/// 編集で新しくできた崩れだけを残す。
pub fn new_only(found: Vec<Problem>, before: &[Problem]) -> Vec<Problem> {
    found.into_iter().filter(|p| !existed(p, before)).collect()
}

/// 直し方（種類ごとに 1 回だけ添える）。
fn advice(kind: Kind) -> &'static str {
    match kind {
        Kind::OutOfSlide => "はみ出す文字は left・top・width を直すか、文を短くする",
        Kind::TooTall | Kind::TooWide => "箱に入らない文字は箱を広げるか、文を短くするか、字を小さくする",
        Kind::OutOfCard => "面からはみ出す文字は、面の height・width を広げて下の要素をずらすか、文を短くする",
        Kind::Overlap => "重なる文字は、上の文字の行数ぶん下の top をずらすか、文を短くする",
        Kind::Hidden => "隠れる文字は、図形と画像を文字より先に書く",
        Kind::TooSmall => "字は 16px 以上（本文は 20px 以上）にする",
        Kind::LowContrast => "文字か地の色を濃淡の離れた色に替える",
        Kind::Unmeasured => "調べられない文字は、1 つずつ position:absolute と left・top・width・font-size の px で置く",
    }
}

/// 崩れの一覧を 1 つの文にする（左はどのスライドか）。
pub fn describe(problems: &[(String, Problem)]) -> String {
    const MAX_SHOWN: usize = 16;
    let mut lines: Vec<String> = problems
        .iter()
        .take(MAX_SHOWN)
        .map(|(label, p)| format!("- {label}: {}", p.detail))
        .collect();
    if problems.len() > MAX_SHOWN {
        lines.push(format!("- ほか {} 件", problems.len() - MAX_SHOWN));
    }
    lines.join("\n")
}

/// 出てきた種類の直し方をつないだもの。
pub fn advices(problems: &[(String, Problem)]) -> String {
    let mut out: Vec<&str> = Vec::new();
    for (_, p) in problems {
        let a = advice(p.kind);
        if !out.contains(&a) {
            out.push(a);
        }
    }
    out.join("。")
}
