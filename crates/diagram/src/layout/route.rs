//! 線ごとに、出る辺・入る辺・通る通路を選ぶ。
//!
//! 位置は、箱のある行・列を奇数、通路を偶数とした目盛りで表す（行 `r` の箱は `2r + 1`、その上の通路は `2r`）。

use super::input::Graph;
use super::place::{Cell, Placement};
use super::{ports, real, Arrangement, CrowdedSide, Side};

/// 選び直しの回数。
const PASSES: usize = 4;
const CROSSING: f64 = 2.0;
const TURN: f64 = 0.6;
/// 同じ通路に並ぶ線 1 本ごと。
const SHARING: f64 = 0.12;
/// さらに、1 辺に入りきらない線 1 本ごと。
const CROWDING: f64 = 2.5;
/// 関係のない枠の中を通る 1 目盛りごと。
const INTRUSION: f64 = 0.5;

/// 通路。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Channel {
    /// 行 `i` のすぐ上を横に走る通路（最後は、いちばん下の行の下）。
    Across(usize),
    /// 列 `i` のすぐ左を縦に走る通路（最後は、いちばん右の列の右）。
    Down(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Route {
    /// 始点と終点の辺。
    pub(super) sides: [Side; 2],
    /// 通る順の通路（1〜3 本。横と縦が交互）。
    pub(super) channels: Vec<Channel>,
    /// 向かい合った辺を、曲がらずに結ぶ。
    pub(super) straight: bool,
}

pub(super) const SIDES: [Side; 4] = [Side::Top, Side::Right, Side::Bottom, Side::Left];

/// マス `c` の箱の辺が面する通路。
pub(super) fn facing(c: Cell, side: Side) -> Channel {
    match side {
        Side::Top => Channel::Across(c.row),
        Side::Bottom => Channel::Across(c.row + 1),
        Side::Left => Channel::Down(c.col),
        Side::Right => Channel::Down(c.col + 1),
    }
}

/// 目盛りの上の点（横・縦）。
type Mark = (usize, usize);

fn mark(c: Cell) -> Mark {
    (2 * c.col + 1, 2 * c.row + 1)
}

/// 箱の真ん中から真ん中までの折れ線。
fn trace(from: Cell, to: Cell, channels: &[Channel]) -> Vec<Mark> {
    let mut at = mark(from);
    let mut out = vec![at];
    for c in channels {
        match *c {
            Channel::Across(i) => at.1 = 2 * i,
            Channel::Down(i) => at.0 = 2 * i,
        }
        out.push(at);
    }
    let end = mark(to);
    match channels.last() {
        Some(Channel::Across(_)) => out.push((end.0, at.1)),
        Some(Channel::Down(_)) => out.push((at.0, end.1)),
        None => {}
    }
    out.push(end);
    out.dedup();
    out
}

/// すでに通した線の数（目盛りごと）。
struct Traffic {
    width: usize,
    /// 横に通り抜ける線・縦に通り抜ける線。
    through: [Vec<u16>; 2],
    /// 横・縦の線が触れているか（端を含む）。
    touch: [Vec<u16>; 2],
}

impl Traffic {
    fn new(rows: usize, cols: usize) -> Self {
        let width = 2 * cols + 1;
        let cells = width * (2 * rows + 1);
        let zero = || [vec![0; cells], vec![0; cells]];
        Self {
            width,
            through: zero(),
            touch: zero(),
        }
    }

    /// 線の区間ごとに、触れる目盛りを（向き, 場所, 通り抜けるか）で渡す。
    fn visit(&self, trace: &[Mark], mut f: impl FnMut(usize, usize, bool)) {
        for w in trace.windows(2) {
            let ((x1, y1), (x2, y2)) = (w[0], w[1]);
            if y1 == y2 {
                let (lo, hi) = (x1.min(x2), x1.max(x2));
                for x in lo..=hi {
                    f(0, y1 * self.width + x, lo < x && x < hi);
                }
            } else {
                let (lo, hi) = (y1.min(y2), y1.max(y2));
                for y in lo..=hi {
                    f(1, y * self.width + x1, lo < y && y < hi);
                }
            }
        }
    }

    fn change(&mut self, trace: &[Mark], add: bool) {
        let step = |v: &mut u16| *v = if add { *v + 1 } else { v.saturating_sub(1) };
        let mut marks = Vec::new();
        self.visit(trace, |axis, at, through| marks.push((axis, at, through)));
        for (axis, at, through) in marks {
            step(&mut self.touch[axis][at]);
            if through {
                step(&mut self.through[axis][at]);
            }
        }
    }

    fn cost(&self, trace: &[Mark]) -> f64 {
        let (mut crossings, mut shared) = (0.0, 0.0);
        self.visit(trace, |axis, at, through| {
            let other = 1 - axis;
            crossings += if through {
                // 相手がここで曲がるだけなら、並べ方で避けられることが多い。
                f64::midpoint(
                    f64::from(self.through[other][at]),
                    f64::from(self.touch[other][at]),
                )
            } else {
                f64::from(self.through[other][at]) / 2.0
            };
            shared += f64::from(self.touch[axis][at]);
        });
        crossings * CROSSING + shared * SHARING
    }
}

/// 線を出す辺の好み。
#[derive(Debug, Clone, Copy)]
pub(super) struct Taste {
    /// いっぱいの辺に線を足すときの費用。
    full: f64,
    /// 上下の辺・左右の辺を使うときに足す費用。
    sides: [f64; 2],
}

impl Taste {
    /// ふつうは、いっぱいの辺を、遠回り・曲がり・辺の好みを合わせたものより強く避ける。
    pub(super) const USUAL: Self = Self {
        full: 40.0,
        sides: [0.0; 2],
    };
    /// 版面に入らないときに試すもの。線の文字は、上下の辺では列の幅を、左右の辺では通路の幅を広げる。
    pub(super) const OTHERS: [Self; 5] = [
        Self::with(40.0, [15.0, 0.0]),
        Self::with(40.0, [0.0, 15.0]),
        Self::with(0.0, [0.0, 0.0]),
        Self::with(0.0, [15.0, 0.0]),
        Self::with(0.0, [0.0, 15.0]),
    ];

    const fn with(full: f64, sides: [f64; 2]) -> Self {
        Self { full, sides }
    }
}

/// 線の通り道を選ぶもの。
pub(super) struct Router<'a> {
    g: &'a Graph,
    p: &'a Placement,
    arrangement: Arrangement,
    taste: Taste,
    /// 横・縦の 1 目盛りの距離。
    unit: (f64, f64),
    /// 線ごとの候補。
    options: Vec<Vec<Choice>>,
    /// 線ごとの、選んだ候補の番号。
    chosen: Vec<Option<usize>>,
    traffic: Traffic,
    /// 箱・辺ごとの線の数。
    used: Vec<[usize; 4]>,
    /// 箱・辺ごとの、最小の間隔で並ぶ線の数。
    room: Vec<[usize; 4]>,
}

impl<'a> Router<'a> {
    pub(super) fn new(g: &'a Graph, p: &'a Placement, arrangement: Arrangement) -> Self {
        let n = real(g.sizes.len().max(1));
        let width = g.sizes.iter().map(|s| s.width / n).sum::<f64>() + g.gap * 4.0;
        let height = g.sizes.iter().map(|s| s.height / n).sum::<f64>() + g.gap * 4.0;
        let scale = 2.0 * width.min(height).max(width.max(height) / 3.0);
        let mut router = Self {
            g,
            p,
            arrangement,
            taste: Taste::USUAL,
            unit: (width / scale, height / scale),
            options: Vec::new(),
            chosen: vec![None; g.lines.len()],
            traffic: Traffic::new(p.rows, p.cols),
            used: vec![[0; 4]; g.ids.len()],
            room: rooms(g),
        };
        router.options = (0..g.lines.len()).map(|l| router.options(l)).collect();
        router
    }

    /// 選んだものを忘れて、好みを変える。
    pub(super) fn restart(&mut self, taste: Taste) {
        self.taste = taste;
        self.chosen.fill(None);
        self.traffic = Traffic::new(self.p.rows, self.p.cols);
        self.used.fill([0; 4]);
        self.room = rooms(self.g);
    }

    /// 線 `l` の通り道の候補の全部。短くて曲がりの少ない順。
    pub(super) fn choices(&self, l: usize) -> Vec<Route> {
        let mut order: Vec<&Choice> = self.options[l].iter().collect();
        order.sort_by(|a, b| a.cost.total_cmp(&b.cost));
        order.into_iter().map(|c| c.route.clone()).collect()
    }

    /// 全部の線の通り道を選ぶ。2 回目からは、前に選んだものから始める。
    pub(super) fn solve(&mut self) -> Vec<Route> {
        // 近い線から先に通す。
        let mut order: Vec<usize> = (0..self.g.lines.len()).collect();
        order.sort_by_key(|&l| {
            let [a, b] = self.ends(l);
            (a.row.abs_diff(b.row) + a.col.abs_diff(b.col), l)
        });
        for _ in 0..PASSES {
            let mut changed = false;
            for &l in &order {
                if let Some(old) = self.chosen[l] {
                    self.change(l, old, false);
                }
                let new = self.best(l);
                self.change(l, new, true);
                changed |= self.chosen[l].replace(new) != Some(new);
            }
            if !changed {
                break;
            }
        }
        let chosen = self.options.iter().zip(&self.chosen);
        chosen
            .filter_map(|(options, &i)| Some(options.get(i?)?.route.clone()))
            .collect()
    }

    /// 詰まった辺に入れる線を、いまより 1 本減らす。ほかの辺に空きのある箱だけを直し、直したかどうかを返す。
    pub(super) fn relieve(&mut self, crowded: &[CrowdedSide]) -> bool {
        let mut changed = false;
        for c in crowded {
            let Some(v) = self.g.ids.iter().position(|id| *id == c.node_id) else {
                continue;
            };
            let side = c.side as usize;
            let spare = (0..4).any(|s| s != side && self.used[v][s] < self.room[v][s]);
            if spare && self.used[v][side] > 1 {
                self.room[v][side] = self.room[v][side].min(self.used[v][side] - 1);
                changed = true;
            }
        }
        changed
    }
}

fn rooms(g: &Graph) -> Vec<[usize; 4]> {
    (0..g.ids.len())
        .map(|v| SIDES.map(|side| ports::capacity(g, v, side)))
        .collect()
}

/// 通り道の候補。
struct Choice {
    route: Route,
    trace: Vec<Mark>,
    /// 長さと曲がる数の費用。
    cost: f64,
}

impl Router<'_> {
    fn ends(&self, l: usize) -> [Cell; 2] {
        self.g.lines[l].ends.map(|v| self.p.cells[v])
    }

    fn change(&mut self, l: usize, choice: usize, add: bool) {
        let c = &self.options[l][choice];
        self.traffic.change(&c.trace, add);
        for (v, side) in self.g.lines[l].ends.into_iter().zip(c.route.sides) {
            let count = &mut self.used[v][side as usize];
            *count = if add { *count + 1 } else { *count - 1 };
        }
    }

    /// 線 `l` の通り道の候補。混み具合によらない費用は、ここで 1 度だけ計算する。
    fn options(&self, l: usize) -> Vec<Choice> {
        let [a, b] = self.ends(l);
        let mut out = Vec::new();
        for from in SIDES {
            for to in SIDES {
                let (first, last) = (facing(a, from), facing(b, to));
                let mut push = |channels: Vec<Channel>| {
                    let straight = channels.len() == 1 && is_straight(a, b, from, to);
                    let turns = if straight { 0 } else { channels.len() + 1 };
                    let trace = trace(a, b, &channels);
                    out.push(Choice {
                        cost: self.length(&trace) + real(turns) * TURN,
                        trace,
                        route: Route {
                            sides: [from, to],
                            channels,
                            straight,
                        },
                    });
                };
                match (first, last) {
                    _ if first == last => push(vec![first]),
                    (Channel::Across(_), Channel::Across(_)) => {
                        (0..=self.p.cols).for_each(|i| push(vec![first, Channel::Down(i), last]));
                    }
                    (Channel::Down(_), Channel::Down(_)) => {
                        (0..=self.p.rows).for_each(|i| push(vec![first, Channel::Across(i), last]));
                    }
                    _ => push(vec![first, last]),
                }
            }
        }
        out
    }

    /// いまの混み具合で、いちばん費用の少ない候補の番号。
    fn best(&self, l: usize) -> usize {
        let options = &self.options[l];
        let sides = SIDES.map(|from| SIDES.map(|to| self.side_cost(l, [from, to])));
        let cost =
            |c: &Choice| c.cost + sides[c.route.sides[0] as usize][c.route.sides[1] as usize];
        let mut order: Vec<(f64, usize)> = options
            .iter()
            .enumerate()
            .map(|(i, c)| (cost(c), i))
            .collect();
        order.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
        // 混み具合を足しても安くなることは無いので、安い順に見て、届かなくなったらやめる。
        let mut best = (f64::INFINITY, 0);
        for (cost, i) in order {
            if cost >= best.0 {
                break;
            }
            let total = cost + self.traffic.cost(&options[i].trace);
            if total < best.0 {
                best = (total, i);
            }
        }
        best.1
    }

    /// 出入りの辺の好みと、辺の混み具合。
    fn side_cost(&self, l: usize, sides: [Side; 2]) -> f64 {
        let line = &self.g.lines[l];
        let mut cost = 0.0;
        for (k, side) in sides.into_iter().enumerate() {
            let v = line.ends[k];
            let mut count = self.used[v][side as usize] + 1;
            if k == 1 && v == line.ends[0] && side == sides[0] {
                count += 1;
            }
            let over = count.saturating_sub(self.room[v][side as usize]);
            if over > 0 {
                // 空いた辺があれば、遠回りでもそちらへ回す。どの辺もいっぱいなら、均等に詰める。
                cost += self.taste.full + real(over) * CROWDING;
            }
            cost += real(count - 1) * 0.1;
            cost += self.taste.sides[usize::from(matches!(side, Side::Left | Side::Right))];
        }
        let (start, end) = match self.arrangement {
            Arrangement::Free => return cost,
            Arrangement::TopToBottom => (Side::Bottom, Side::Top),
            Arrangement::LeftToRight => (Side::Right, Side::Left),
        };
        if !line.one_way || line.ends[0] == line.ends[1] {
            // 流れの辺は、向きのある線のために空けておく。
            let flow = sides.iter().filter(|&&s| s == start || s == end).count();
            cost + real(flow) * 0.3
        } else if self.p.against[l] {
            // 戻る線は、流れの横を回す。
            let flow = sides.iter().filter(|&&s| s == start || s == end).count();
            cost + real(flow) * 1.5
        } else {
            let away = usize::from(sides[0] != start) + usize::from(sides[1] != end);
            cost + real(away) * 3.0
        }
    }

    /// 長さと、関係のない枠の中を通る分。
    fn length(&self, trace: &[Mark]) -> f64 {
        let inside = |(x, y): Mark| {
            self.p.regions.iter().any(|r| {
                let within =
                    2 * r.left < x && x < 2 * r.right + 2 && 2 * r.top < y && y < 2 * r.bottom + 2;
                let own = [trace[0], trace[trace.len() - 1]].iter().any(|&(ex, ey)| {
                    (2 * r.left..=2 * r.right + 2).contains(&ex)
                        && (2 * r.top..=2 * r.bottom + 2).contains(&ey)
                });
                within && !own
            })
        };
        let mut cost = 0.0;
        for w in trace.windows(2) {
            let ((x1, y1), (x2, y2)) = (w[0], w[1]);
            cost += real(x1.abs_diff(x2)) * self.unit.0 + real(y1.abs_diff(y2)) * self.unit.1;
            if !self.p.regions.is_empty() {
                let (dx, dy) = (x1.abs_diff(x2), y1.abs_diff(y2));
                let steps = dx.max(dy);
                let marks = (0..steps).filter(|&s| {
                    let x = if dx == 0 { x1 } else { x1.min(x2) + s };
                    let y = if dy == 0 { y1 } else { y1.min(y2) + s };
                    inside((x, y))
                });
                cost += real(marks.count()) * INTRUSION;
            }
        }
        cost
    }
}

/// 隣り合うマスの、向かい合った辺どうしか。
fn is_straight(a: Cell, b: Cell, from: Side, to: Side) -> bool {
    match (from, to) {
        (Side::Bottom, Side::Top) => a.col == b.col && a.row + 1 == b.row,
        (Side::Top, Side::Bottom) => a.col == b.col && b.row + 1 == a.row,
        (Side::Right, Side::Left) => a.row == b.row && a.col + 1 == b.col,
        (Side::Left, Side::Right) => a.row == b.row && b.col + 1 == a.col,
        _ => false,
    }
}
