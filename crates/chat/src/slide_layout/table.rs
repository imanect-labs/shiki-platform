//! 表の配置の見積もり（列の幅・行の高さ・結合セル）。

use super::dom::Child;
use super::flow::{has_class, Align, Base, Engine, Inherit, Paint, Rect, BAD_LENGTH};
use super::style::{fill, Decls};

impl Engine<'_> {
    /// 表の行（thead・tbody・tfoot の中を含む）。
    fn table_rows(&self, id: usize) -> Vec<usize> {
        let dom = self.dom;
        let mut rows: Vec<usize> = Vec::new();
        for c in &dom.nodes[id].children {
            let Child::Node(n) = c else { continue };
            match dom.nodes[*n].tag.as_str() {
                "tr" => rows.push(*n),
                "thead" | "tbody" | "tfoot" => {
                    rows.extend(dom.nodes[*n].children.iter().filter_map(|c| match c {
                        Child::Node(r) if dom.nodes[*r].tag == "tr" => Some(*r),
                        _ => None,
                    }));
                }
                _ => {}
            }
        }
        rows
    }

    /// 列の幅。最初に幅を書いた行の指定を使い、残りを等分する。
    fn column_widths(
        &self,
        id: usize,
        s: &Inherit,
        at: Rect,
        rows: &[usize],
        columns: usize,
    ) -> Vec<f64> {
        let dom = self.dom;
        let cells = |row: usize| {
            dom.nodes[row].children.iter().filter_map(|c| match c {
                Child::Node(n) if matches!(dom.nodes[*n].tag.as_str(), "td" | "th") => Some(*n),
                _ => None,
            })
        };
        let mut widths: Vec<Option<f64>> = vec![None; columns];
        let cols = dom.nodes[id].children.iter().filter_map(|c| match c {
            Child::Node(n) if dom.nodes[*n].tag == "colgroup" => Some(*n),
            _ => None,
        });
        let col = cols
            .flat_map(|g| dom.nodes[g].children.iter())
            .filter_map(|c| match c {
                Child::Node(n) => Some(*n),
                Child::Text(_) => None,
            });
        for (slot, n) in widths.iter_mut().zip(col) {
            *slot = Decls::parse(&dom.nodes[n].style)
                .len("width", s.size, Some(at.w))
                .px();
        }
        for row in rows {
            let mut k = 0;
            for c in cells(*row) {
                let span = dom.nodes[c].colspan;
                if span == 1 && k < columns && widths[k].is_none() {
                    widths[k] = Decls::parse(&dom.nodes[c].style)
                        .len("width", s.size, Some(at.w))
                        .px();
                }
                k += span;
            }
        }
        if !self.reset && columns > 1 && widths[0].is_none() {
            widths[0] = Some(at.w * 0.26);
        }
        let fixed: f64 = widths.iter().flatten().map(|w| w.max(0.0)).sum();
        let open = widths.iter().filter(|w| w.is_none()).count();
        let share = if open > 0 {
            ((at.w - fixed) / open as f64).max(0.0)
        } else {
            0.0
        };
        let scale = if open == 0 && fixed > 0.0 {
            at.w / fixed
        } else {
            1.0
        };
        widths
            .iter()
            .map(|w| w.map_or(share, |w| w.max(0.0) * scale))
            .collect()
    }

    /// 表。列の幅は最初の行の指定から決め、残りを等分する。
    pub(super) fn table(&mut self, id: usize, s: &Inherit, at: Rect, base: Base) -> f64 {
        let dom = self.dom;
        let rows = self.table_rows(id);
        let cells = |row: usize| {
            dom.nodes[row].children.iter().filter_map(|c| match c {
                Child::Node(n) if matches!(dom.nodes[*n].tag.as_str(), "td" | "th") => Some(*n),
                _ => None,
            })
        };
        let columns = rows
            .iter()
            .map(|r| cells(*r).map(|c| dom.nodes[c].colspan).sum::<usize>())
            .max()
            .unwrap_or(0)
            .min(60);
        if columns == 0 {
            return 0.0;
        }
        let widths = self.column_widths(id, s, at, &rows, columns);
        let mut y = at.y;
        // 上の行から続く結合セルが塞いでいる列（残りの行数）。
        let mut held = vec![0usize; columns];
        for row in rows {
            let rd = Decls::parse(&dom.nodes[row].style);
            let mut rs = s.clone();
            self.inherit("tr", &rd, &mut rs);
            let row_paint = fill(&rd).map(|f| {
                let order = self.order(rs.z);
                self.out.paints.push(Paint {
                    rect: Rect { y, ..at },
                    order,
                    fill: Some(f),
                    round: false,
                    opacity: rs.opacity,
                });
                self.out.paints.len() - 1
            });
            let mut tall = rd.len("height", rs.size, None).px().unwrap_or(0.0);
            let mut k = 0;
            let mut placed: Vec<Cell> = Vec::new();
            for c in cells(row) {
                while k < columns && held[k] > 0 {
                    k += 1;
                }
                let node = &dom.nodes[c];
                let end = (k + node.colspan).min(columns);
                if k >= end {
                    break;
                }
                let x = at.x + widths[..k].iter().sum::<f64>();
                let w = widths[k..end].iter().sum::<f64>();
                let d = Decls::parse(&node.style);
                let mut own = rs.clone();
                let mut bad = self.inherit(&node.tag, &d, &mut own);
                if node.tag == "th" && d.get("text-align").is_none() {
                    own.align = Align::Left;
                }
                if has_class(&node.class, &["num"]) && d.get("text-align").is_none() {
                    own.align = Align::Right;
                }
                let pad = self.insets(&node.tag, &d, own.size, at.w, &mut bad);
                if bad && dom.has_text(c) {
                    self.skip(&dom.text(c), BAD_LENGTH);
                }
                let order = self.order(own.z);
                let paint = fill(&d).map(|f| {
                    self.out.paints.push(Paint {
                        rect: Rect { x, y, w, h: 0.0 },
                        order,
                        fill: Some(f),
                        round: false,
                        opacity: own.opacity,
                    });
                    self.out.paints.len() - 1
                });
                let marks = (
                    self.out.paints.len(),
                    self.out.texts.len(),
                    self.out.spills.len(),
                );
                let inner = Rect {
                    x: x + pad[3],
                    y: y + pad[0],
                    w: (w - pad[1] - pad[3]).max(0.0),
                    h: 0.0,
                };
                let used = self.children(c, &own, inner, base) + pad[0] + pad[2];
                let ends = (
                    self.out.paints.len(),
                    self.out.texts.len(),
                    self.out.spills.len(),
                );
                let want = d.len("height", own.size, None).px().unwrap_or(0.0);
                if node.rowspan == 1 {
                    tall = tall.max(used).max(want);
                } else {
                    for h in &mut held[k..end] {
                        *h = node.rowspan;
                    }
                }
                placed.push(Cell {
                    marks,
                    ends,
                    used,
                    paint,
                    align: d
                        .get("vertical-align")
                        .unwrap_or(if self.reset { "middle" } else { "top" })
                        .to_string(),
                    single: node.rowspan == 1,
                });
                k = end;
            }
            for p in row_paint
                .into_iter()
                .chain(placed.iter().filter_map(|c| c.paint))
            {
                self.out.paints[p].rect.h = tall;
            }
            self.settle_cells(&placed, tall);
            for h in &mut held {
                *h = h.saturating_sub(1);
            }
            y += tall;
        }
        y - at.y
    }

    /// 行の高さが決まった後に、セルの中身を縦にそろえる。
    fn settle_cells(&mut self, placed: &[Cell], tall: f64) {
        for cell in placed {
            let free = tall - cell.used;
            let dy = match cell.align.as_str() {
                "middle" => free / 2.0,
                "bottom" => free,
                _ => 0.0,
            };
            if cell.single && dy > 0.0 {
                self.shift_range(cell.marks, cell.ends, dy);
            }
        }
    }

    fn shift_range(&mut self, from: (usize, usize, usize), to: (usize, usize, usize), dy: f64) {
        for paint in &mut self.out.paints[from.0..to.0] {
            paint.rect.y += dy;
        }
        for text in &mut self.out.texts[from.1..to.1] {
            for line in &mut text.lines {
                line.y += dy;
            }
        }
        for spill in &mut self.out.spills[from.2..to.2] {
            spill.rect.y += dy;
        }
    }
}

/// 置いた表のセル。
struct Cell {
    marks: (usize, usize, usize),
    ends: (usize, usize, usize),
    used: f64,
    paint: Option<usize>,
    align: String,
    single: bool,
}
