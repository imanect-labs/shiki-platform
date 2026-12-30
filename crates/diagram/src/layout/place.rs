//! 箱を格子のマスに置く。枠は、属する箱だけの連続した四角い区画にする。
//!
//! つながりの多い順に 1 つずつ近くへ置いてから、決まった順の入れ替えで、線の長さと交差を減らす。
//!
//! 左から右は、上から下と同じ計算をして、最後に行と列を入れ替える。

use std::collections::BTreeSet;

use super::flow::{flow, Flow};
use super::input::Graph;
use super::{real, Arrangement};

/// 入れ替えのくり返しの上限。
const PASSES: usize = 6;
/// 線の交差 1 つの重み（隣のマスとの距離が 1 くらい）。
const CROSSING: f64 = 1.6;
/// 目標にする版面の横と縦の比。
const ASPECT: f64 = 1.4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Cell {
    pub(super) row: usize,
    pub(super) col: usize,
}

/// 枠の区画（両端を含む）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Region {
    pub(super) top: usize,
    pub(super) left: usize,
    pub(super) bottom: usize,
    pub(super) right: usize,
}

impl Region {
    fn cells(self) -> impl Iterator<Item = Cell> {
        (self.top..=self.bottom)
            .flat_map(move |row| (self.left..=self.right).map(move |col| Cell { row, col }))
    }

    fn contains(self, c: Cell) -> bool {
        (self.top..=self.bottom).contains(&c.row) && (self.left..=self.right).contains(&c.col)
    }

    fn around(cells: impl IntoIterator<Item = Cell>) -> Option<Self> {
        cells.into_iter().fold(None, |r: Option<Self>, c| {
            let r = r.unwrap_or(Self {
                top: c.row,
                left: c.col,
                bottom: c.row,
                right: c.col,
            });
            Some(Self {
                top: r.top.min(c.row),
                left: r.left.min(c.col),
                bottom: r.bottom.max(c.row),
                right: r.right.max(c.col),
            })
        })
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Placement {
    /// 箱ごとのマス。
    pub(super) cells: Vec<Cell>,
    pub(super) rows: usize,
    pub(super) cols: usize,
    /// 枠ごとの区画。
    pub(super) regions: Vec<Region>,
    /// 向きに逆らう線か（自由ではすべて `false`）。
    pub(super) against: Vec<bool>,
}

/// `unit` は、横のマス 1 つの、縦に対する遠さ。`None` なら箱の大きさから決める。
pub(super) fn place(g: &Graph, arrangement: Arrangement, unit: Option<f64>) -> Placement {
    let n = g.ids.len();
    let sideways = arrangement == Arrangement::LeftToRight;
    let unit = unit.unwrap_or_else(|| natural_unit(g, sideways));
    let flow = match arrangement {
        Arrangement::Free => None,
        Arrangement::TopToBottom | Arrangement::LeftToRight => Some(flow(g)),
    };
    let mut board = Board::new(g, unit, sideways, flow.as_ref());
    board.fill();
    board.improve();
    let mut placement = board.finish();
    if sideways {
        std::mem::swap(&mut placement.rows, &mut placement.cols);
        for c in &mut placement.cells {
            *c = Cell {
                row: c.col,
                col: c.row,
            };
        }
        for r in &mut placement.regions {
            *r = Region {
                top: r.left,
                left: r.top,
                bottom: r.right,
                right: r.bottom,
            };
        }
    }
    placement.against = flow.map_or_else(|| vec![false; g.lines.len()], |f| f.against);
    debug_assert_eq!(placement.cells.len(), n);
    placement
}

/// マス 1 つ分の幅の、高さに対する比（行と列を入れ替えて計算するときは逆）。
fn natural_unit(g: &Graph, sideways: bool) -> f64 {
    let n = real(g.sizes.len().max(1));
    let width = g.sizes.iter().map(|s| s.width / n).sum::<f64>() + g.gap * 4.0;
    let height = g.sizes.iter().map(|s| s.height / n).sum::<f64>() + g.gap * 4.0;
    let ratio = (width / height).clamp(0.5, 2.5);
    if sideways {
        1.0 / ratio
    } else {
        ratio
    }
}

fn ceil(v: f64) -> usize {
    // 箱の数（60 まで）の平方根くらいの値しか来ない。
    (1..1000).find(|&i| real(i) >= v).unwrap_or(1000)
}

/// まとめて置くもの。
#[derive(Clone, Copy)]
enum Block {
    Node(usize),
    Frame(usize),
}

struct Board<'g> {
    g: &'g Graph,
    /// 横のマス 1 つの距離（縦のマス 1 つを 1 とする）。
    unit: f64,
    /// 向きを選んだか。
    directed: bool,
    height: usize,
    width: usize,
    /// 真ん中のマス。
    middle: Cell,
    /// 箱ごとの、置いてよい行の範囲（両端を含む）。
    rows: Vec<(usize, usize)>,
    /// 箱ごとの線の番号。
    lines_of: Vec<Vec<usize>>,
    cells: Vec<Option<Cell>>,
    /// マスにある箱。
    taken: Vec<Option<usize>>,
    /// マスが入る枠。
    region_at: Vec<Option<usize>>,
    regions: Vec<Option<Region>>,
    /// 枠の区画の高さ・幅・区画の中での箱のマス。
    shapes: Vec<(usize, usize, Vec<Cell>)>,
    /// 線ごとの、両端の［行, 列］（置いた箱の分だけ正しい）。交差を速く数えるために持つ。
    segments: Vec<Segment>,
    /// 箱ごとの、線が交わる数の費用（[`Board::crossings_of`]）。
    crossings: Vec<Option<f64>>,
}

impl<'g> Board<'g> {
    fn new(g: &'g Graph, unit: f64, sideways: bool, flow: Option<&Flow>) -> Self {
        let n = g.ids.len();
        let side = 2 * n + 3;
        let aspect = if sideways { 1.0 / ASPECT } else { ASPECT };
        let wide = ceil((real(n) * aspect / unit).sqrt());
        let (height, rows) = match flow {
            None => (side, vec![(0, side - 1); n]),
            Some(flow) => row_ranges(n, flow, (wide * 3 / 2).max(6)),
        };
        let mut lines_of = vec![Vec::new(); n];
        for (i, l) in g.lines.iter().enumerate() {
            let [a, b] = l.ends;
            if a != b {
                lines_of[a].push(i);
                lines_of[b].push(i);
            }
        }
        let shapes = g
            .frames
            .iter()
            .map(|f| shape(&f.members, &rows, height, aspect / unit, flow.is_some()))
            .collect();
        Self {
            g,
            unit,
            directed: flow.is_some(),
            height,
            width: side,
            middle: Cell {
                row: height / 2,
                col: side / 2,
            },
            rows,
            lines_of,
            cells: vec![None; n],
            taken: vec![None; height * side],
            region_at: vec![None; height * side],
            regions: vec![None; g.frames.len()],
            shapes,
            segments: vec![[[0; 2]; 2]; g.lines.len()],
            crossings: vec![None; n],
        }
    }

    fn at(&self, c: Cell) -> usize {
        c.row * self.width + c.col
    }

    fn put(&mut self, v: usize, c: Cell) {
        let at = self.at(c);
        self.cells[v] = Some(c);
        self.taken[at] = Some(v);
        for &l in &self.lines_of[v] {
            let end = usize::from(self.g.lines[l].ends[1] == v);
            self.segments[l][end] = [c.row, c.col].map(|i| i32::try_from(i).unwrap_or(i32::MAX));
        }
    }

    fn lift(&mut self, v: usize) {
        if let Some(c) = self.cells[v].take() {
            let at = self.at(c);
            self.taken[at] = None;
        }
    }

    fn allows(&self, v: usize, row: usize) -> bool {
        (self.rows[v].0..=self.rows[v].1).contains(&row)
    }

    // ---- 見積もり ----

    /// 真ん中からの遠さ。
    fn pull(&self, v: usize, c: Cell) -> f64 {
        let x = real(c.col.abs_diff(self.middle.col)) * self.unit;
        let y = real(c.row.abs_diff(self.middle.row));
        let far = if self.directed {
            x
        } else {
            (x / ASPECT).max(y)
        };
        if self.g.center == Some(v) {
            far * 4.0
        } else if self.directed {
            far * 0.06
        } else {
            // 遠いほど強く引き、細長い版面にしない。中心の箱があれば、まわりを均等に囲むよう、さらに強く引く。
            let weight = if self.g.center.is_some() { 0.4 } else { 0.04 };
            far * far * weight
        }
    }

    fn distance(&self, a: Cell, b: Cell) -> f64 {
        let (x, y) = (a.col.abs_diff(b.col), a.row.abs_diff(b.row));
        let turn = if x > 0 && y > 0 {
            0.6
        } else if x.max(y) > 1 {
            0.8 // 間のマスを避けて回り込む。
        } else {
            0.0
        };
        real(x) * self.unit + real(y) + turn
    }

    /// 箱 `v` をマス `c` に置いたときの、置き済みの相手との距離と、真ん中からの遠さ。
    fn node_cost(&self, v: usize, c: Cell) -> f64 {
        let links: f64 = self.lines_of[v]
            .iter()
            .filter_map(|&l| {
                let [a, b] = self.g.lines[l].ends;
                self.cells[if a == v { b } else { a }]
            })
            .map(|other| self.distance(c, other))
            .sum();
        links + self.pull(v, c)
    }

    /// 動かす箱の組にかかる費用（交差を除く）。
    fn links_cost(&self, moved: &[usize], lines: &[usize]) -> f64 {
        let links: f64 = lines
            .iter()
            .filter_map(|&l| {
                let [a, b] = self.g.lines[l].ends;
                Some(self.distance(self.cells[a]?, self.cells[b]?))
            })
            .sum();
        let pull: f64 = moved
            .iter()
            .filter_map(|&v| Some(self.pull(v, self.cells[v]?)))
            .sum();
        links + pull
    }

    /// `lines` の線が、ほかの線と交わる数の費用。`limit` を超えたら、そこで数えるのをやめる。
    fn crossing_cost(&self, lines: &[usize], limit: f64) -> f64 {
        // 同じ箱につながる 2 本は、端で出会うだけなので、交わる数に入らない。
        let mut count = 0;
        for &l in lines {
            if real(count) * CROSSING > limit {
                break;
            }
            let own = self.segments[l];
            count += self.segments.iter().filter(|&&s| crosses(own, s)).count();
        }
        real(count) * CROSSING
    }

    /// 箱の線が交わる数の費用。箱が動くまで覚えておく。
    fn crossings_of(&mut self, v: Option<usize>) -> f64 {
        let Some(v) = v else { return 0.0 };
        if let Some(known) = self.crossings[v] {
            return known;
        }
        let cost = self.crossing_cost(&self.lines_of[v], f64::INFINITY);
        self.crossings[v] = Some(cost);
        cost
    }

    fn lines_touching(&self, moved: &[usize]) -> Vec<usize> {
        let set: BTreeSet<usize> = moved
            .iter()
            .flat_map(|&v| self.lines_of[v].iter().copied())
            .collect();
        set.into_iter().collect()
    }

    // ---- 最初の置き方 ----

    fn members(&self, b: Block) -> Vec<usize> {
        match b {
            Block::Node(v) => vec![v],
            Block::Frame(f) => self.g.frames[f].members.clone(),
        }
    }

    fn fill(&mut self) {
        let free = (0..self.g.ids.len()).filter(|&v| self.g.frame_of[v].is_none());
        let mut left: Vec<Block> = (0..self.g.frames.len())
            .map(Block::Frame)
            .chain(free.map(Block::Node))
            .collect();
        while !left.is_empty() {
            // 置き済みの箱とのつながりが多い順。無ければ、中心の箱、線の多い箱の順。
            let mut best = (0, (0, false, 0));
            for (i, &b) in left.iter().enumerate() {
                let members = self.members(b);
                let lines = self.lines_touching(&members);
                let placed = lines
                    .iter()
                    .filter(|&&l| {
                        let ends = self.g.lines[l].ends;
                        ends.iter().any(|&v| self.cells[v].is_some())
                    })
                    .count();
                let center = self.g.center.is_some_and(|c| members.contains(&c));
                let key = (placed, center, lines.len());
                if i == 0 || key > best.1 {
                    best = (i, key);
                }
            }
            let block = left.remove(best.0);
            self.settle(block);
        }
    }

    /// 置ける場所のうち、いちばん費用の少ない所に置く。
    fn settle(&mut self, block: Block) {
        let single = [Cell { row: 0, col: 0 }];
        let (h, w, inner) = match block {
            Block::Node(_) => (1, 1, &single[..]),
            Block::Frame(f) => (self.shapes[f].0, self.shapes[f].1, &self.shapes[f].2[..]),
        };
        let members = self.members(block);
        let mut best: Option<(f64, Cell)> = None;
        for origin in self.origins(h, w) {
            let cell = |i: usize| Cell {
                row: origin.row + inner[i].row,
                col: origin.col + inner[i].col,
            };
            let fits = (0..members.len()).all(|i| self.allows(members[i], cell(i).row))
                && region(origin, h, w).cells().all(|c| {
                    self.taken[self.at(c)].is_none() && self.region_at[self.at(c)].is_none()
                });
            if !fits {
                continue;
            }
            let cost = (0..members.len())
                .map(|i| self.node_cost(members[i], cell(i)))
                .sum();
            if best.is_none_or(|(least, _)| cost < least) {
                best = Some((cost, origin));
            }
        }
        // 盤は、全部を横に並べても余る広さなので、置けないことは無い。
        let Some((_, origin)) = best else { return };
        let cells: Vec<Cell> = inner
            .iter()
            .map(|c| Cell {
                row: origin.row + c.row,
                col: origin.col + c.col,
            })
            .collect();
        for (&v, c) in members.iter().zip(cells) {
            self.put(v, c);
        }
        if let Block::Frame(f) = block {
            self.claim(f, region(origin, h, w));
        }
    }

    fn claim(&mut self, f: usize, r: Region) {
        if let Some(old) = self.regions[f].replace(r) {
            for c in old.cells() {
                let at = self.at(c);
                self.region_at[at] = None;
            }
        }
        for c in r.cells() {
            let at = self.at(c);
            self.region_at[at] = Some(f);
        }
    }

    /// 使っている範囲。
    fn used(&self) -> Region {
        let placed = self.cells.iter().flatten().copied();
        let corners = self.regions.iter().flatten().flat_map(|r| {
            [
                Cell {
                    row: r.top,
                    col: r.left,
                },
                Cell {
                    row: r.bottom,
                    col: r.right,
                },
            ]
        });
        Region::around(placed.chain(corners)).unwrap_or(region(self.middle, 1, 1))
    }

    /// 高さ `h`・幅 `w` のものを、使っている範囲かそのすぐ外に置く左上のマス。
    fn origins(&self, h: usize, w: usize) -> Vec<Cell> {
        let used = self.used();
        let rows = if self.directed {
            0..=self.height - h.min(self.height)
        } else {
            used.top.saturating_sub(h)..=(used.bottom + 1).min(self.height - h.min(self.height))
        };
        let cols = used.left.saturating_sub(w)..=(used.right + 1).min(self.width - w);
        rows.flat_map(|row| cols.clone().map(move |col| Cell { row, col }))
            .collect()
    }

    // ---- 入れ替え ----

    fn improve(&mut self) {
        for pass in 0..PASSES {
            let mut better = false;
            for v in 0..self.g.ids.len() {
                better |= self.improve_node(v);
            }
            if pass < 2 {
                for f in 0..self.g.frames.len() {
                    better |= self.improve_frame(f);
                }
            }
            if !better {
                break;
            }
        }
    }

    /// 箱 1 つを、空いたマスへ動かすか、ほかの箱と入れ替える。
    fn improve_node(&mut self, v: usize) -> bool {
        let Some(from) = self.cells[v] else {
            return false;
        };
        let targets = match self.g.frame_of[v].and_then(|f| self.regions[f]) {
            Some(r) => r.cells().collect(),
            None => self.origins(1, 1),
        };
        let own = self.lines_touching(&[v]);
        let own_crossing = self.crossing_cost(&own, f64::INFINITY);
        let mut best: Option<(f64, Cell)> = None;
        let mut gain = 1e-6;
        for to in targets {
            let other = self.taken[self.at(to)];
            let blocked = to == from
                || self.region_at[self.at(to)] != self.g.frame_of[v]
                || !self.allows(v, to.row)
                || other.is_some_and(|w| !self.allows(w, from.row));
            if blocked {
                continue;
            }
            let moved: Vec<usize> = std::iter::once(v).chain(other).collect();
            let both = other.map(|_| self.lines_touching(&moved));
            let lines = both.as_ref().unwrap_or(&own);
            let before = self.links_cost(&moved, lines);
            self.swap(v, from, to, other);
            let near = before - self.links_cost(&moved, lines);
            self.swap(v, to, from, other);
            // 交差が全部消えても届かないなら、動かした後の交差は数えない。
            let crossing = if other.is_none() {
                own_crossing
            } else if near + own_crossing + self.crossings_of(other) <= gain {
                continue;
            } else {
                self.crossing_cost(lines, f64::INFINITY)
            };
            if near + crossing <= gain {
                continue;
            }
            self.swap(v, from, to, other);
            let total = near + crossing - self.crossing_cost(lines, near + crossing - gain);
            self.swap(v, to, from, other);
            if total > gain {
                gain = total;
                best = Some((total, to));
            }
        }
        let Some((_, to)) = best else { return false };
        self.swap(v, from, to, self.taken[self.at(to)]);
        self.crossings.fill(None);
        true
    }

    /// `v` を `to` へ動かし、そこに居る `other` を `from` へ動かす。
    fn swap(&mut self, v: usize, from: Cell, to: Cell, other: Option<usize>) {
        self.lift(v);
        if let Some(w) = other {
            self.lift(w);
            self.put(w, from);
        }
        self.put(v, to);
    }

    /// 枠 1 つを区画ごと動かす。行き先に居る、枠の無い箱は、空いた跡へ移す。
    fn improve_frame(&mut self, f: usize) -> bool {
        let Some(old) = self.regions[f] else {
            return false;
        };
        let (h, w) = (old.bottom - old.top + 1, old.right - old.left + 1);
        let mut best: Option<Vec<(usize, Cell)>> = None;
        let mut gain = 1e-6;
        for origin in self.origins(h, w) {
            let Some(moves) = self.frame_moves(f, old, origin) else {
                continue;
            };
            let moved: Vec<usize> = moves.iter().map(|m| m.0).collect();
            let lines = self.lines_touching(&moved);
            let before = self.links_cost(&moved, &lines);
            let back = self.apply(&moves);
            let near = before - self.links_cost(&moved, &lines);
            self.apply(&back);
            let crossing = self.crossing_cost(&lines, f64::INFINITY);
            if near + crossing <= gain {
                continue;
            }
            self.apply(&moves);
            let total = near + crossing - self.crossing_cost(&lines, near + crossing - gain);
            self.apply(&back);
            if total > gain {
                gain = total;
                best = Some(moves);
            }
        }
        let Some(moves) = best else { return false };
        // 枠の箱の動きから、区画の新しい左上を求める。
        let (v, to) = moves[0];
        let from = self.cells[v].unwrap_or(to);
        self.apply(&moves);
        self.crossings.fill(None);
        let origin = Cell {
            row: old.top + to.row - from.row,
            col: old.left + to.col - from.col,
        };
        self.claim(f, region(origin, h, w));
        true
    }

    /// 枠の区画を `origin` へ動かすときの、箱ごとの行き先（先頭は枠の箱）。動かせなければ `None`。
    fn frame_moves(&self, f: usize, old: Region, origin: Cell) -> Option<Vec<(usize, Cell)>> {
        let new = region(origin, old.bottom - old.top + 1, old.right - old.left + 1);
        if new == old {
            return None;
        }
        let mut moves = Vec::new();
        for &v in &self.g.frames[f].members {
            let c = self.cells[v]?;
            let to = Cell {
                row: new.top + c.row - old.top,
                col: new.left + c.col - old.left,
            };
            if !self.allows(v, to.row) {
                return None;
            }
            moves.push((v, to));
        }
        let mut vacated: Vec<Cell> = old.cells().filter(|&c| !new.contains(c)).collect();
        for c in new.cells().filter(|&c| !old.contains(c)) {
            if self.region_at[self.at(c)].is_some() {
                return None;
            }
            if let Some(w) = self.taken[self.at(c)] {
                let i = vacated.iter().position(|c| self.allows(w, c.row))?;
                moves.push((w, vacated.remove(i)));
            }
        }
        Some(moves)
    }

    /// 動かして、元に戻す動きを返す。
    fn apply(&mut self, moves: &[(usize, Cell)]) -> Vec<(usize, Cell)> {
        let back = moves
            .iter()
            .filter_map(|&(v, _)| Some((v, self.cells[v]?)))
            .collect();
        for &(v, _) in moves {
            self.lift(v);
        }
        for &(v, c) in moves {
            self.put(v, c);
        }
        back
    }

    /// 枠の区画を箱に合わせて縮め、使っていない行と列を除く。
    fn finish(self) -> Placement {
        let cells: Vec<Cell> = self
            .cells
            .iter()
            .map(|c| c.unwrap_or(self.middle))
            .collect();
        let mut regions: Vec<Region> = self
            .g
            .frames
            .iter()
            .filter_map(|f| Region::around(f.members.iter().map(|&v| cells[v])))
            .collect();
        let used = |of: fn(&Cell) -> usize| {
            let set: BTreeSet<usize> = cells.iter().map(of).collect();
            set.into_iter().collect::<Vec<usize>>()
        };
        let (rows, cols) = (used(|c| c.row), used(|c| c.col));
        // どの値も一覧にある。
        let index = |list: &[usize], v: usize| list.partition_point(|&u| u < v);
        for r in &mut regions {
            *r = Region {
                top: index(&rows, r.top),
                left: index(&cols, r.left),
                bottom: index(&rows, r.bottom),
                right: index(&cols, r.right),
            };
        }
        Placement {
            cells: cells
                .iter()
                .map(|c| Cell {
                    row: index(&rows, c.row),
                    col: index(&cols, c.col),
                })
                .collect(),
            rows: rows.len(),
            cols: cols.len(),
            regions,
            against: Vec::new(),
        }
    }
}

fn region(origin: Cell, h: usize, w: usize) -> Region {
    Region {
        top: origin.row,
        left: origin.col,
        bottom: origin.row + h - 1,
        right: origin.col + w - 1,
    }
}

/// 全体の行の数と、箱ごとの置いてよい行。1 段の箱が `wide` 個を超えたら、何行かに折り返す。
fn row_ranges(n: usize, flow: &Flow, wide: usize) -> (usize, Vec<(usize, usize)>) {
    let layers = flow.layer.iter().flatten().max().map_or(0, |&l| l + 1);
    let mut starts = Vec::with_capacity(layers);
    let mut total = 0;
    for layer in 0..layers {
        let count = flow.layer.iter().filter(|&&l| l == Some(layer)).count();
        let rows = count.div_ceil(wide).max(1);
        starts.push((total, total + rows - 1));
        total += rows;
    }
    let total = total.max(n.div_ceil(wide)).max(1);
    let rows = flow
        .layer
        .iter()
        .map(|l| l.map_or((0, total - 1), |l| starts[l]))
        .collect();
    (total, rows)
}

/// 枠の区画の高さ・幅と、区画の中での箱のマス。
fn shape(
    members: &[usize],
    rows: &[(usize, usize)],
    height: usize,
    ratio: f64,
    directed: bool,
) -> (usize, usize, Vec<Cell>) {
    let k = members.len();
    // 行が決まっている箱があれば、その範囲をちょうど覆う高さにする。
    let fixed: Vec<(usize, usize)> = members
        .iter()
        .map(|&v| rows[v])
        .filter(|&(top, bottom)| directed && bottom - top + 1 < height)
        .collect();
    let near = ceil((real(k) * ratio).sqrt()).min(k);
    let (top, h, start) = match (
        fixed.iter().map(|r| r.0).min(),
        fixed.iter().map(|r| r.1).max(),
    ) {
        (Some(top), Some(bottom)) => (top, bottom - top + 1, 1),
        _ => (0, k.div_ceil(near).min(height), near),
    };
    // 幅 k なら、どの箱も自分の列に置けるので、必ず見つかる。
    for w in start..=k {
        if let Some(cells) = seats(members, rows, (top, h, w), directed) {
            return (h, w, cells);
        }
    }
    let cells = (0..k).map(|col| Cell {
        row: rows[members[col]].0.saturating_sub(top).min(h - 1),
        col,
    });
    (h, k, cells.collect())
}

/// 高さ `h`・幅 `w` の区画に全部の箱が入れば、そのマスを返す。行の範囲が狭い箱から先に置く。
fn seats(
    members: &[usize],
    rows: &[(usize, usize)],
    (top, h, w): (usize, usize, usize),
    directed: bool,
) -> Option<Vec<Cell>> {
    let mut order: Vec<usize> = (0..members.len()).collect();
    order.sort_by_key(|&i| rows[members[i]].1 - rows[members[i]].0);
    let mut used = vec![0usize; h];
    let mut cells = vec![Cell { row: 0, col: 0 }; members.len()];
    for i in order {
        let (lo, hi) = rows[members[i]];
        let free = !directed || lo < top || hi >= top + h;
        let range = if free { 0..=h - 1 } else { lo - top..=hi - top };
        let row = range.min_by_key(|&r| used[r]).filter(|&r| used[r] < w)?;
        cells[i] = Cell {
            row,
            col: used[row],
        };
        used[row] += 1;
    }
    Some(cells)
}

/// 両端の［行, 列］。
type Segment = [[i32; 2]; 2];

/// 2 本の線分が、端でない所で交わるか。
fn crosses([p, q]: Segment, [r, s]: Segment) -> bool {
    // ほとんどの組は離れているので、先に範囲だけで外す。
    let apart = |i: usize| p[i].max(q[i]) <= r[i].min(s[i]) || r[i].max(s[i]) <= p[i].min(q[i]);
    if apart(0) || apart(1) {
        return false;
    }
    let side = |a: [i32; 2], b: [i32; 2], c: [i32; 2]| {
        ((b[1] - a[1]) * (c[0] - a[0]) - (b[0] - a[0]) * (c[1] - a[1])).signum()
    };
    side(p, q, r) * side(p, q, s) < 0 && side(r, s, p) * side(r, s, q) < 0
}
