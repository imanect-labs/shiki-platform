//! 要素の位置と大きさの見積もり。`style` に書かれた px を読み、文字は [`super::text`] の幅で折り返す。
//!
//! 読むのは、絶対配置の箱・その中のブロックの縦積み・文字・表・子が 1 つの flex だけ。ほかの並べ方と
//! 位置の無い文字は測らず、「調べられなかった」と残す（測れないものを問題なしにしない）。

use super::dom::{Child, Dom};
use super::style::{fill, length, Decls, Fill, Len, Rgba};
use super::text::{max_width, wrap, Glyph};

pub(super) const WIDTH: f64 = 1280.0;
pub(super) const HEIGHT: f64 = 720.0;
/// 1 枚の行の数の上限。超えたら測るのをやめる。
const MAX_LINES: usize = 1_500;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Rect {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) w: f64,
    pub(super) h: f64,
}

impl Rect {
    pub(super) fn right(self) -> f64 {
        self.x + self.w
    }
    pub(super) fn bottom(self) -> f64 {
        self.y + self.h
    }
    pub(super) fn contains(self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.right() && y >= self.y && y <= self.bottom()
    }
    /// 重なる幅と高さ（重ならなければ 0 以下）。
    pub(super) fn overlap(self, o: Rect) -> (f64, f64) {
        (
            self.right().min(o.right()) - self.x.max(o.x),
            self.bottom().min(o.bottom()) - self.y.max(o.y),
        )
    }
}

/// 塗られる順（重なりの段・書かれた順）。大きいほど上。
pub(super) type Order = (i64, usize);

/// 地・枠・画像のある箱。
#[derive(Debug, Clone)]
pub(super) struct Paint {
    pub(super) rect: Rect,
    pub(super) order: Order,
    /// None は枠線だけの箱。
    pub(super) fill: Option<Fill>,
    pub(super) round: bool,
    pub(super) opacity: f64,
}

/// ひと続きの文字（段落 1 つ・表のセル 1 つ）。
#[derive(Debug, Clone)]
pub(super) struct Text {
    pub(super) content: String,
    /// 各行の字の占める範囲（行間の空きを除く）。
    pub(super) lines: Vec<Rect>,
    /// いちばん小さい字。
    pub(super) min_size: f64,
    /// 使っている見た目（出てきた順・重複なし）。
    pub(super) looks: Vec<Look>,
    pub(super) order: Order,
}

/// 字の見た目。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Look {
    pub(super) size: f64,
    pub(super) bold: bool,
    /// None は色の指定が無い（表示側が地に合わせて決める）。
    pub(super) color: Option<Rgba>,
    /// 文字そのものの後ろに敷いた色（span の地）。
    pub(super) back: Option<Rgba>,
    pub(super) opacity: f64,
}

/// 高さを決めた箱から中身があふれた量。
#[derive(Debug, Clone)]
pub(super) struct Spill {
    pub(super) text: String,
    pub(super) rect: Rect,
    pub(super) need: f64,
    pub(super) horizontal: bool,
}

#[derive(Debug, Default)]
pub(super) struct Layout {
    pub(super) paints: Vec<Paint>,
    pub(super) texts: Vec<Text>,
    pub(super) spills: Vec<Spill>,
    /// 測れない書き方（文字・理由）。直せば測れるもの。
    pub(super) unmeasured: Vec<(String, &'static str)>,
    /// 表示側が組む部品（グラフなど）で、ここでは測らないもの。
    pub(super) unchecked: Vec<String>,
    pub(super) too_big: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum LineHeight {
    Times(f64),
    Px(f64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Align {
    Left,
    Center,
    Right,
}

/// 子へ引き継ぐ見た目。
#[derive(Debug, Clone)]
pub(super) struct Inherit {
    pub(super) size: f64,
    pub(super) bold: bool,
    pub(super) line: LineHeight,
    pub(super) spacing: f64,
    pub(super) align: Align,
    pub(super) nowrap: bool,
    pub(super) pre: bool,
    pub(super) color: Option<Rgba>,
    pub(super) back: Option<Rgba>,
    pub(super) opacity: f64,
    pub(super) z: i64,
}

/// 絶対配置の基準（高さは決まっていなければ None）。
#[derive(Debug, Clone, Copy)]
pub(super) struct Base {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) w: f64,
    pub(super) h: Option<f64>,
}

/// 表示側の CSS が並べる部品のクラス。この中は `style` だけでは測れない。
const PARTS: &[&str] = &[
    "chart",
    "line-chart",
    "hbars",
    "donut",
    "timeline",
    "org",
    "gantt",
    "cols",
    "card",
    "card-accent",
    "steps",
    "agenda",
    "takeaway",
    "footnote",
    "image-slot",
];

const INLINE: &[&str] = &[
    "span", "strong", "b", "em", "i", "u", "s", "small", "sup", "sub", "code", "mark", "a", "br",
];

pub(super) struct Engine<'a> {
    pub(super) dom: &'a Dom,
    /// `layout-free` の中か（段落の間などの既定の余白が無い）。
    pub(super) reset: bool,
    pub(super) seq: usize,
    pub(super) lines: usize,
    pub(super) out: Layout,
}

/// スライド 1 枚を測る。`reset` は最上位が `layout-free` のとき。
pub(super) fn layout(dom: &Dom, reset: bool) -> Layout {
    let mut e = Engine {
        dom,
        reset,
        seq: 0,
        lines: 0,
        out: Layout::default(),
    };
    let inherit = Inherit {
        size: 18.0,
        bold: false,
        line: LineHeight::Times(1.8),
        spacing: 0.0,
        align: Align::Left,
        nowrap: false,
        pre: false,
        color: None,
        back: None,
        opacity: 1.0,
        z: 0,
    };
    let base = Base {
        x: 0.0,
        y: 0.0,
        w: WIDTH,
        h: Some(HEIGHT),
    };
    e.canvas(0, &inherit, base);
    e.out
}

pub(super) fn has_class(class: &str, want: &[&str]) -> bool {
    class.split_ascii_whitespace().any(|c| want.contains(&c))
}

const NO_POSITION: &str = "位置（position:absolute と left・top）が無い";
pub(super) const BAD_LENGTH: &str = "位置・幅・字の大きさに px で読めない値（calc・vw など）がある";
const MULTI_FLEX: &str = "flex・grid で複数の箱を並べている（並びを px の箱に分ける）";
const TRANSFORM: &str = "transform を掛けている（文字ごと画像になり、pptx で編集できない）";
const SVG_TEXT: &str = "SVG の中に文字がある（画像になり、pptx で編集できない）";
const FLOAT: &str = "float・段組み・縦書き・sticky で置いている";
const SHORTHAND: &str =
    "font の一括指定を使っている（font-size・line-height・font-weight に分ける）";

impl Engine<'_> {
    /// 最上位（根・`section`）。直下の絶対配置の要素だけを測る。
    fn canvas(&mut self, id: usize, inherit: &Inherit, base: Base) {
        let dom = self.dom;
        for child in &dom.nodes[id].children {
            match child {
                Child::Text(t) => {
                    if !t.trim().is_empty() {
                        self.skip(t, NO_POSITION);
                    }
                }
                Child::Node(n) => {
                    let node = &dom.nodes[*n];
                    let d = Decls::parse(&node.style);
                    if d.is("position", "absolute") {
                        self.absolute(*n, &d, inherit, base);
                    } else if has_class(&node.class, &["layout-free"]) {
                        // キャンバス全面の入れ物。地を持てば最も下の箱として数える。
                        let mut own = inherit.clone();
                        self.inherit(&node.tag, &d, &mut own);
                        if let Some(f) = fill(&d) {
                            let order = self.order(own.z);
                            self.out.paints.push(Paint {
                                rect: Rect {
                                    x: 0.0,
                                    y: 0.0,
                                    w: WIDTH,
                                    h: HEIGHT,
                                },
                                order,
                                fill: Some(f),
                                round: false,
                                opacity: 1.0,
                            });
                        }
                        self.canvas(*n, &own, base);
                    } else if dom.has_text(*n) {
                        self.skip(&dom.text(*n), NO_POSITION);
                    }
                }
            }
        }
    }

    pub(super) fn order(&mut self, z: i64) -> Order {
        self.seq += 1;
        (z, self.seq)
    }

    pub(super) fn skip(&mut self, text: &str, why: &'static str) {
        self.out.unmeasured.push((text.to_string(), why));
    }

    /// 絶対配置の要素を置く。
    fn absolute(&mut self, id: usize, d: &Decls, parent: &Inherit, base: Base) {
        let dom = self.dom;
        let node = &dom.nodes[id];
        if d.is("display", "none") || d.is("visibility", "hidden") {
            return;
        }
        let text = dom.has_text(id);
        let mut s = parent.clone();
        let mut bad = self.inherit(&node.tag, d, &mut s);
        if bad && d.get("font").is_some() && text {
            self.skip(&dom.text(id), SHORTHAND);
            return;
        }
        let mut get = |name: &str, of: Option<f64>| match d.len(name, s.size, of) {
            Len::Unreadable => {
                bad = true;
                None
            }
            l => l.px(),
        };
        let (left, right) = (get("left", Some(base.w)), get("right", Some(base.w)));
        let (top, bottom) = (get("top", base.h), get("bottom", base.h));
        let mut width = get("width", Some(base.w)).or(node.width.filter(|_| node.tag == "img"));
        let max_w = get("max-width", Some(base.w));
        let height = get("height", base.h).or(node.height.filter(|_| node.tag == "img"));
        let m = self.margins(&node.tag, d, s.size, base.w, &mut bad);
        if bad {
            if text {
                self.skip(&dom.text(id), BAD_LENGTH);
            }
            return;
        }
        if text && ((left.is_none() && right.is_none()) || (top.is_none() && bottom.is_none())) {
            self.skip(&dom.text(id), NO_POSITION);
            return;
        }
        if width.is_none() {
            width = Some(if let (Some(l), Some(r)) = (left, right) {
                (base.w - l - r - m[1] - m[3]).max(0.0)
            } else {
                let room = (base.w - left.or(right).unwrap_or(0.0)).max(0.0);
                self.natural_width(id, parent, 0).min(room)
            });
        }
        let width = width
            .unwrap_or(0.0)
            .max(0.0)
            .min(max_w.unwrap_or(f64::INFINITY));
        let x = match (left, right) {
            (Some(l), _) => base.x + l + m[3],
            (None, Some(r)) => base.x + base.w - r - width - m[1],
            _ => base.x,
        };
        let height = height.or_else(|| match (top, bottom, base.h) {
            (Some(t), Some(b), Some(h)) => Some((h - t - b - m[0] - m[2]).max(0.0)),
            _ => None,
        });
        let marks = (
            self.out.paints.len(),
            self.out.texts.len(),
            self.out.spills.len(),
        );
        let y = top.map_or(base.y, |t| base.y + t + m[0]);
        let used = self.boxed(
            id,
            d,
            &s,
            Rect {
                x,
                y,
                w: width,
                h: 0.0,
            },
            height,
            base,
        );
        if top.is_none() {
            if let (Some(b), Some(h)) = (bottom, base.h) {
                self.shift(marks, base.y + h - b - m[2] - used - y);
            }
        }
    }

    /// 後から決まった縦の位置だけ、置いたものをまとめて動かす。
    fn shift(&mut self, (p, t, s): (usize, usize, usize), dy: f64) {
        for paint in &mut self.out.paints[p..] {
            paint.rect.y += dy;
        }
        for text in &mut self.out.texts[t..] {
            for line in &mut text.lines {
                line.y += dy;
            }
        }
        for spill in &mut self.out.spills[s..] {
            spill.rect.y += dy;
        }
    }

    /// 地・枠・画像のある箱を、塗るものとして残す。
    fn paint(
        &mut self,
        tag: &str,
        d: &Decls,
        s: &Inherit,
        at: Rect,
        height: Option<f64>,
        order: Order,
    ) {
        let radius = d.get("border-radius").unwrap_or("");
        let round = radius.contains('%') || {
            let r = length(radius, s.size, None).px().unwrap_or(0.0);
            r * 2.0 >= at.w.min(height.unwrap_or(f64::INFINITY)) && r > 0.0
        };
        let media = matches!(tag, "img" | "svg");
        let fill = if media { Some(Fill::Unknown) } else { fill(d) };
        let bordered = ["top", "right", "bottom", "left"]
            .iter()
            .all(|side| d.border(side) > 0.0);
        if fill.is_some() || bordered {
            self.out.paints.push(Paint {
                rect: Rect {
                    h: height.unwrap_or(0.0),
                    ..at
                },
                order,
                fill,
                round,
                opacity: s.opacity,
            });
        }
    }

    /// 置く場所と幅の決まった要素の中を組み、外側の高さを返す。`height` は指定された高さ。
    fn boxed(
        &mut self,
        id: usize,
        d: &Decls,
        s: &Inherit,
        at: Rect,
        height: Option<f64>,
        outer: Base,
    ) -> f64 {
        let dom = self.dom;
        let node = &dom.nodes[id];
        let order = self.order(s.z);
        let has_text = dom.has_text(id);
        let painted = self.out.paints.len();
        self.paint(node.tag.as_str(), d, s, at, height, order);
        let finish = |this: &mut Self, h: f64| {
            if let Some(p) = this
                .out
                .paints
                .get_mut(painted)
                .filter(|p| p.order == order)
            {
                p.rect.h = h;
            }
            h
        };
        if node.tag == "svg" {
            if has_text {
                self.skip(&dom.text(id), SVG_TEXT);
            }
            return finish(self, height.or(node.height).unwrap_or(0.0));
        }
        if node.tag == "img" {
            return finish(self, height.unwrap_or(0.0));
        }
        if has_class(&node.class, PARTS) {
            self.out.unchecked.push(dom.text(id));
            return finish(self, height.unwrap_or(0.0));
        }
        if has_text {
            let why = if d.get("transform").is_some_and(|t| t != "none") {
                Some(TRANSFORM)
            } else if d.get("float").is_some_and(|f| f != "none")
                || d.get("writing-mode").is_some_and(|w| w != "horizontal-tb")
                || d.get("columns").or(d.get("column-count")).is_some()
                || d.is("position", "sticky")
                || d.is("position", "fixed")
            {
                Some(FLOAT)
            } else {
                None
            };
            if let Some(why) = why {
                self.skip(&dom.text(id), why);
                return finish(self, height.unwrap_or(0.0));
            }
        }
        let mut bad = false;
        let pad = self.insets(&node.tag, d, s.size, at.w, &mut bad);
        let inner = Rect {
            x: at.x + pad[3],
            y: at.y + pad[0],
            w: (at.w - pad[1] - pad[3]).max(0.0),
            h: 0.0,
        };
        let positioned = d
            .get("position")
            .is_some_and(|p| p == "absolute" || p == "relative");
        let base = if positioned {
            Base {
                x: at.x + d.border("left"),
                y: at.y + d.border("top"),
                w: (at.w - d.border("left") - d.border("right")).max(0.0),
                h: height.map(|h| (h - d.border("top") - d.border("bottom")).max(0.0)),
            }
        } else {
            outer
        };
        let marks = (
            self.out.paints.len(),
            self.out.texts.len(),
            self.out.spills.len(),
        );
        let flex = d
            .get("display")
            .is_some_and(|v| v.contains("flex") || v.contains("grid"));
        let mut s = s.clone();
        if flex && has_text {
            if self.in_flow_boxes(id) > 1 {
                self.skip(&dom.text(id), MULTI_FLEX);
                return finish(self, height.unwrap_or(0.0));
            }
            s.align = flex_align(d, s.align);
        }
        let used = if node.tag == "table" {
            self.table(id, &s, at, base)
        } else {
            self.children(id, &s, inner, base)
        };
        let natural = used + pad[0] + pad[2];
        let min = d.len("min-height", s.size, None).px().unwrap_or(0.0);
        let Some(h) = height.filter(|_| node.tag != "table") else {
            return finish(self, natural.max(min).max(height.unwrap_or(0.0)));
        };
        if flex && has_text {
            self.shift(marks, (h - natural) * flex_drop(d));
        }
        // 余白は削れても字は読めるので、字の高さが箱に入るかで見る。
        if used > h + 1.0 && self.out.texts.len() > marks.1 && self.out.spills.len() == marks.2 {
            self.out.spills.push(Spill {
                text: dom.text(id),
                rect: Rect { h, ..at },
                need: used,
                horizontal: false,
            });
        }
        finish(self, h)
    }

    /// 通常の流れに入る箱の数（文字のかたまりも 1 つと数える）。
    fn in_flow_boxes(&self, id: usize) -> usize {
        let mut n = 0;
        let mut inline = false;
        for c in &self.dom.nodes[id].children {
            match c {
                Child::Text(t) if t.trim().is_empty() => {}
                Child::Text(_) => {
                    n += usize::from(!inline);
                    inline = true;
                }
                Child::Node(k) => {
                    let d = Decls::parse(&self.dom.nodes[*k].style);
                    if !d.is("position", "absolute") && !d.is("display", "none") {
                        n += 1;
                        inline = false;
                    }
                }
            }
        }
        n
    }

    fn is_inline(&self, id: usize) -> bool {
        let node = &self.dom.nodes[id];
        let d = Decls::parse(&node.style);
        match d.get("display") {
            Some("block" | "flex" | "grid" | "list-item" | "table") => false,
            Some("inline" | "inline-block") => true,
            _ => INLINE.contains(&node.tag.as_str()) && !d.is("position", "absolute"),
        }
    }

    /// 子を縦に積み、使った高さを返す。
    pub(super) fn children(&mut self, id: usize, s: &Inherit, at: Rect, base: Base) -> f64 {
        let dom = self.dom;
        let mut y = at.y;
        let mut gap = 0.0f64;
        let mut run: Vec<&Child> = Vec::new();
        for child in &dom.nodes[id].children {
            let block = match child {
                Child::Node(n) if !self.is_inline(*n) => *n,
                _ => {
                    run.push(child);
                    continue;
                }
            };
            let d = Decls::parse(&dom.nodes[block].style);
            if d.is("position", "absolute") {
                self.absolute(block, &d, s, base);
                continue;
            }
            if d.is("display", "none") {
                continue;
            }
            let h = self.inline(&std::mem::take(&mut run), s, Rect { y: y + gap, ..at });
            if h > 0.0 {
                y += gap + h;
                gap = 0.0;
            }
            let node = &dom.nodes[block];
            let mut own = s.clone();
            let mut bad = self.inherit(&node.tag, &d, &mut own);
            let m = self.margins(&node.tag, &d, own.size, at.w, &mut bad);
            let mut get = |name: &str, of| match d.len(name, own.size, of) {
                Len::Unreadable => {
                    bad = true;
                    None
                }
                l => l.px(),
            };
            let width = get("width", Some(at.w)).or(node.width);
            let height = get("height", None).or(node.height);
            let (dx, dy) = if d.is("position", "relative") {
                (
                    get("left", Some(at.w)).unwrap_or(0.0),
                    get("top", None).unwrap_or(0.0),
                )
            } else {
                (0.0, 0.0)
            };
            if bad && dom.has_text(block) {
                self.skip(&dom.text(block), BAD_LENGTH);
                continue;
            }
            gap = gap.max(m[0]);
            let w = width.unwrap_or((at.w - m[1] - m[3]).max(0.0)).max(0.0);
            let centered = d.is("margin-left", "auto") && d.is("margin-right", "auto");
            let x = if centered {
                at.x + (at.w - w) / 2.0
            } else {
                at.x + m[3]
            };
            let rect = Rect {
                x: x + dx,
                y: y + gap + dy,
                w,
                h: 0.0,
            };
            y += gap + self.boxed(block, &d, &own, rect, height, base);
            gap = m[2].max(0.0);
        }
        let h = self.inline(&run, s, Rect { y: y + gap, ..at });
        if h > 0.0 {
            y += gap + h;
        }
        y - at.y
    }

    /// 文字の並びを字の列にする。
    fn glyphs(&mut self, run: &[&Child], s: &Inherit, out: &mut Vec<Glyph>, look: &mut Seen) {
        let line = |s: &Inherit| match s.line {
            LineHeight::Times(n) => n * s.size,
            LineHeight::Px(v) => v,
        };
        for child in run {
            match child {
                Child::Text(t) => {
                    for c in t.chars() {
                        let c = if c.is_ascii_whitespace() && !(s.pre && c == '\n') {
                            ' '
                        } else {
                            c
                        };
                        let blank = c == ' ' && !s.pre;
                        if blank && out.last().is_none_or(|g: &Glyph| g.br || g.c == ' ') {
                            continue;
                        }
                        out.push(Glyph {
                            c,
                            size: s.size,
                            bold: s.bold,
                            spacing: s.spacing,
                            line: line(s),
                            br: c == '\n',
                        });
                        if c != ' ' && c != '\n' {
                            look.see(s);
                        }
                    }
                }
                Child::Node(n) => {
                    let node = &self.dom.nodes[*n];
                    if node.tag == "br" {
                        out.push(Glyph {
                            c: '\n',
                            size: s.size,
                            bold: false,
                            spacing: 0.0,
                            line: line(s),
                            br: true,
                        });
                        continue;
                    }
                    let d = Decls::parse(&node.style);
                    if d.is("display", "none") {
                        continue;
                    }
                    let mut own = s.clone();
                    if self.inherit(&node.tag, &d, &mut own) {
                        look.bad = true;
                    }
                    if let Some(Fill::Solid(c)) = fill(&d) {
                        own.back = Some(own.back.map_or(c, |b| c.over(b)));
                    }
                    let pad = d.len("padding-left", own.size, None).px().unwrap_or(0.0)
                        + d.len("padding-right", own.size, None).px().unwrap_or(0.0)
                        + d.len("margin-left", own.size, None).px().unwrap_or(0.0)
                        + d.len("margin-right", own.size, None).px().unwrap_or(0.0);
                    let children: Vec<&Child> = node.children.iter().collect();
                    let from = out.len();
                    self.glyphs(&children, &own, out, look);
                    if let Some(g) = out.get_mut(from..).and_then(<[Glyph]>::last_mut) {
                        g.spacing += pad.clamp(0.0, 500.0);
                    }
                }
            }
        }
    }

    /// 文字の並びを組み、使った高さを返す。
    fn inline(&mut self, run: &[&Child], s: &Inherit, at: Rect) -> f64 {
        let mut glyphs = Vec::new();
        let mut look = Seen::default();
        self.glyphs(run, s, &mut glyphs, &mut look);
        if look.looks.is_empty() {
            return 0.0;
        }
        while glyphs.last().is_some_and(|g| g.c == ' ') {
            glyphs.pop();
        }
        let text: String = glyphs
            .iter()
            .map(|g| if g.br { ' ' } else { g.c })
            .collect();
        if look.bad {
            self.skip(&text, BAD_LENGTH);
            return 0.0;
        }
        let rows = wrap(&glyphs, if s.nowrap { f64::INFINITY } else { at.w });
        self.lines += rows.len();
        if self.lines > MAX_LINES {
            self.out.too_big = true;
            return 0.0;
        }
        let order = self.order(s.z);
        // どの行も、段落そのものの字の大きさぶんの高さを持つ（小さい字だけが折り返した行も低くならない）。
        let strut = match s.line {
            LineHeight::Times(n) => n * s.size,
            LineHeight::Px(v) => v,
        };
        let mut y = at.y;
        let mut lines = Vec::with_capacity(rows.len());
        for row in &rows {
            let height = row.height.max(strut);
            let free = at.w - row.width;
            let x = match s.align {
                _ if free < 0.0 => at.x,
                Align::Left => at.x,
                Align::Center => at.x + free / 2.0,
                Align::Right => at.x + free,
            };
            if row.size > 0.0 {
                // 字は下（ベースライン）でそろうので、段落の字より小さい行は行の中ほどより下に来る。
                let drop = (s.size - row.size).max(0.0) * 0.38;
                lines.push(Rect {
                    x,
                    y: y + (height - row.size) / 2.0 + drop,
                    w: row.width,
                    h: row.size,
                });
            }
            y += height;
        }
        let over = lines.iter().fold(0.0f64, |w, l| w.max(l.w)) - at.w;
        if s.nowrap && over > (at.w * 0.03).max(4.0) {
            self.out.spills.push(Spill {
                text: text.clone(),
                rect: Rect { h: y - at.y, ..at },
                need: at.w + over,
                horizontal: true,
            });
        }
        self.out.texts.push(Text {
            content: text,
            lines,
            min_size: look.looks.iter().fold(f64::INFINITY, |m, l| m.min(l.size)),
            looks: look.looks,
            order,
        });
        y - at.y
    }

    /// 折り返さずに置いたときの幅（幅の指定が無い絶対配置の箱）。
    fn natural_width(&mut self, id: usize, parent: &Inherit, depth: usize) -> f64 {
        let dom = self.dom;
        let node = &dom.nodes[id];
        let d = Decls::parse(&node.style);
        let mut s = parent.clone();
        self.inherit(&node.tag, &d, &mut s);
        if depth > 0 {
            if let Some(w) = d.len("width", s.size, None).px() {
                return w;
            }
        }
        let mut bad = false;
        let pad = self.insets(&node.tag, &d, s.size, 0.0, &mut bad);
        let mut widest = 0.0f64;
        let mut run: Vec<&Child> = Vec::new();
        let mut row = 0.0f64;
        for child in &node.children {
            match child {
                Child::Node(n) if !self.is_inline(*n) => {
                    if Decls::parse(&dom.nodes[*n].style).is("position", "absolute") {
                        continue;
                    }
                    let w = self.natural_width(*n, &s, depth + 1);
                    if matches!(dom.nodes[*n].tag.as_str(), "td" | "th") {
                        row += w;
                    } else {
                        widest = widest.max(w);
                    }
                }
                _ => run.push(child),
            }
        }
        let mut glyphs = Vec::new();
        self.glyphs(&run, &s, &mut glyphs, &mut Seen::default());
        // ちょうどの幅に入れ直すときに、計算の端数で折れないようにする。
        widest.max(row).max(max_width(&glyphs) + 0.5) + pad[1] + pad[3]
    }
}

fn is_column(d: &Decls) -> bool {
    d.get("flex-direction")
        .is_some_and(|v| v.contains("column"))
}

/// 子が 1 つの flex・grid の、横のそろえ。
fn flex_align(d: &Decls, default: Align) -> Align {
    let grid = d.get("display").is_some_and(|v| v.contains("grid"));
    let across = if is_column(d) || grid {
        d.get("align-items").or(d.get("justify-items"))
    } else {
        d.get("justify-content")
    };
    match across.or(d.get("place-items")).unwrap_or("") {
        "center" | "space-around" | "space-evenly" => Align::Center,
        "flex-end" | "end" => Align::Right,
        _ => default,
    }
}

/// 子が 1 つの flex・grid の、空きのうち子の上に置く割合。
fn flex_drop(d: &Decls) -> f64 {
    let down = if is_column(d) {
        d.get("justify-content")
    } else {
        d.get("align-items")
    };
    match down.or(d.get("place-items")).unwrap_or("") {
        "center" => 0.5,
        "flex-end" | "end" => 1.0,
        _ => 0.0,
    }
}

/// 文字の並びに出てきた見た目。
#[derive(Debug, Default)]
struct Seen {
    looks: Vec<Look>,
    bad: bool,
}

impl Seen {
    fn see(&mut self, s: &Inherit) {
        let look = Look {
            size: s.size,
            bold: s.bold,
            color: s.color,
            back: s.back,
            opacity: s.opacity,
        };
        // 1 つの段落の見た目は数種類なので、多すぎる分は見ない。
        if self.looks.len() < 16 && !self.looks.contains(&look) {
            self.looks.push(look);
        }
    }
}
