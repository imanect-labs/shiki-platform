//! 箱の辺の上での、つなぎ口の並びと間隔。線の文字を置く場所（どちらの端の近くか）もここで決める。
//!
//! 通路をはさんで向かい合う 2 つの辺のつなぎ口は、まとめて 1 列に並べ、互いにずらす。だから、向かい側から出た
//! 線どうしが、通路の中で同じ場所を通ることが無い。

use super::input::Graph;
use super::place::{Cell, Placement};
use super::route::{facing, Channel, Route, SIDES};
use super::{real, CrowdedSide, Side};

/// 線の文字の場所。
#[derive(Debug, Clone, Copy)]
pub(super) struct Label {
    /// どちらの端の近くに置くか（0 が始点）。
    pub(super) end: usize,
    /// 辺に沿った範囲（箱の真ん中からの距離）。
    pub(super) along: (f64, f64),
    /// 通路の中での、箱の側から数えた帯の番号。
    pub(super) lane: usize,
}

pub(super) struct Ports {
    /// 線ごとの、始点と終点のつなぎ口（箱の真ん中からの、辺に沿った距離）。
    pub(super) offsets: Vec<[f64; 2]>,
    pub(super) labels: Vec<Option<Label>>,
    pub(super) crowded: Vec<CrowdedSide>,
}

/// 1 列に並べるもの。まっすぐな線は、両端で 1 つ。
#[derive(Debug, Clone, Copy)]
struct Item {
    line: usize,
    /// 0・1 はその端だけ。2 は両端（まっすぐな線）。
    end: usize,
    /// 手前の箱の辺・向こうの箱の辺にあるか。まっすぐな線は両方。
    on: [bool; 2],
    /// 真ん中から左右（上下）に使える長さ。
    half: f64,
    /// 並べる順。
    key: Key,
    /// 辺の上での、望みの位置。
    wish: f64,
}

/// つなぎ口を置ける、辺の長さの半分（角は空ける）。
fn half(g: &Graph, v: usize, side: Side) -> f64 {
    let length = length(g, v, side);
    length / 2.0 - (g.gap / 2.0).min(length / 8.0)
}

/// 最小の間隔で並べられる、つなぎ口の数。[`spread`] と同じ [`half`] から数える。
pub(super) fn capacity(g: &Graph, v: usize, side: Side) -> usize {
    let usable = half(g, v, side) * 2.0 * (1.0 + 1e-9);
    // 線の両端が全部この辺に来ても、これ以上は要らない。
    let most = g.lines.len() * 2 + 1;
    (1..=most)
        .take_while(|&n| real(n - 1) * g.gap <= usable)
        .count()
}

fn length(g: &Graph, v: usize, side: Side) -> f64 {
    match side {
        Side::Top | Side::Bottom => g.sizes[v].width,
        Side::Left | Side::Right => g.sizes[v].height,
    }
}

/// 辺に沿った目盛り（[`super::route`] と同じ。箱は奇数、通路は偶数）。
fn along(c: Cell, side: Side) -> usize {
    match side {
        Side::Top | Side::Bottom => 2 * c.col + 1,
        Side::Left | Side::Right => 2 * c.row + 1,
    }
}

/// 並べる順。先に出てくる数ほど優先する。
type Key = [f64; 4];

/// 線の行き先から、並べる順を決める。
///
/// 行き先が左（上）の線ほど左（上）に並べる。同じ縦横の通路へ曲がる線どうしは、その先で交わらないように並べる:
/// 内側から順に、通路の向こうへ進んで戻る線（近い順）、向こうへ進んで遠ざかる線（遠い順）、箱の後ろへ回って
/// 遠ざかる線（近い順）、後ろへ回って戻る線（遠い順）。
fn order_key(g: &Graph, p: &Placement, routes: &[Route], line: usize, end: usize) -> Key {
    let r = &routes[line];
    let side = r.sides[end];
    let own = p.cells[g.lines[line].ends[end]];
    let other = p.cells[g.lines[line].ends[1 - end]];
    let mut path: Vec<Channel> = r.channels.clone();
    if end == 1 {
        path.reverse();
    }
    let here = real(along(own, side));
    let there = real(along(other, side));
    let index = |c: &Channel| match *c {
        Channel::Across(i) | Channel::Down(i) => real(2 * i),
    };
    let Some(turn) = path.get(1).map(index) else {
        if own == other && !r.straight {
            // 自分への線で、同じ辺に戻る。端に寄せて、小さな輪にする。
            return [here + 0.5, 0.0, 0.0, real(end)];
        }
        // 同じ向きの辺を結ぶ線どうしは、入れ子にする。
        let nested = r.sides[0] == r.sides[1] && there < here;
        let number = real(line);
        return [there, 0.0, 0.0, if nested { -number } else { number }];
    };
    // 曲がった先の、通路から離れる距離と向き。
    let start = index(&path[0]);
    let across = match side {
        Side::Top | Side::Bottom => real(2 * other.row + 1),
        Side::Left | Side::Right => real(2 * other.col + 1),
    };
    let depth = path.get(2).map_or(across, index) - start;
    let outward = if turn > here { 1.0 } else { -1.0 };
    let ahead = (depth > 0.0) == matches!(side, Side::Bottom | Side::Right);
    let onward = (there - turn) * outward > 0.0;
    let (class, distance) = match (ahead, onward) {
        (true, false) => (0.0, depth.abs()),
        (true, true) => (1.0, -depth.abs()),
        (false, true) => (2.0, depth.abs()),
        (false, false) => (3.0, -depth.abs()),
    };
    [turn, class * outward, distance * outward, there]
}

pub(super) fn assign(g: &Graph, p: &Placement, routes: &[Route]) -> Ports {
    let mut ports = Ports {
        offsets: vec![[0.0; 2]; routes.len()],
        labels: vec![None; routes.len()],
        crowded: Vec::new(),
    };
    for items in rows_of_items(g, p, routes) {
        for (item, at) in items.iter().zip(spread(g, routes, &items)) {
            match item.end {
                2 => ports.offsets[item.line] = [at; 2],
                end => ports.offsets[item.line][end] = at,
            }
        }
    }
    for v in 0..g.ids.len() {
        for side in SIDES {
            let mut at = on_side(g, routes, &ports.offsets, v, side);
            at.sort_by(f64::total_cmp);
            let least = at
                .windows(2)
                .map(|w| w[1] - w[0])
                .fold(f64::INFINITY, f64::min);
            if least < g.gap * (1.0 - 1e-9) {
                ports.crowded.push(CrowdedSide {
                    node_id: g.ids[v].clone(),
                    side,
                    gap: least,
                });
            }
        }
    }
    label(g, p, routes, &mut ports);
    ports
}

/// 箱 `v` の辺 `side` にあるつなぎ口。
fn on_side(g: &Graph, routes: &[Route], offsets: &[[f64; 2]], v: usize, side: Side) -> Vec<f64> {
    let mut out = Vec::new();
    for (l, r) in routes.iter().enumerate() {
        for (end, &at) in offsets[l].iter().enumerate() {
            if g.lines[l].ends[end] == v && r.sides[end] == side {
                out.push(at);
            }
        }
    }
    out
}

/// 通路をはさんで向かい合う辺ごとに、並べるものを順に並べた一覧。
fn rows_of_items(g: &Graph, p: &Placement, routes: &[Route]) -> Vec<Vec<Item>> {
    // （通路, 通路に沿ったマスの番号）ごとに、手前の箱の辺と向こうの箱の辺に分けて集める。
    let slot = |c: Cell, side: Side| match facing(c, side) {
        Channel::Across(i) => i * p.cols + c.col,
        Channel::Down(i) => (p.rows + 1) * p.cols + i * p.rows + c.row,
    };
    let empty: [Vec<Item>; 2] = [Vec::new(), Vec::new()];
    let mut slots = vec![empty; (p.rows + 1) * p.cols + (p.cols + 1) * p.rows];
    for (line, r) in routes.iter().enumerate() {
        let ends = g.lines[line].ends;
        let halves = [0, 1].map(|e| half(g, ends[e], r.sides[e]));
        for end in 0..2 {
            let far = usize::from(matches!(r.sides[end], Side::Top | Side::Left));
            slots[slot(p.cells[ends[end]], r.sides[end])][far].push(Item {
                line,
                end: if r.straight { 2 } else { end },
                on: if r.straight {
                    [true; 2]
                } else {
                    [far == 0, far == 1]
                },
                half: if r.straight {
                    halves[0].min(halves[1])
                } else {
                    halves[end]
                },
                key: order_key(g, p, routes, line, end),
                wish: 0.0,
            });
        }
    }
    slots
        .into_iter()
        .filter(|sides| sides.iter().any(|s| !s.is_empty()))
        .map(|sides| merge(sides.map(|items| line_up(g, routes, items))))
        .collect()
}

/// 1 つの辺のものを順に並べ、辺の真ん中にそろえて等間隔に置いた位置を付ける。
fn line_up(g: &Graph, routes: &[Route], mut items: Vec<Item>) -> Vec<Item> {
    items.sort_by(|x, y| {
        let keys = x.key.iter().zip(&y.key);
        let order = keys.map(|(a, b)| a.total_cmp(b)).find(|o| o.is_ne());
        order
            .unwrap_or(std::cmp::Ordering::Equal)
            .then((x.line, x.end).cmp(&(y.line, y.end)))
    });
    let half = items.iter().map(|i| i.half).fold(0.0, f64::max);
    let gaps = real(items.len().saturating_sub(1).max(1));
    // 縦に出る線の文字は幅を取るので、辺に余裕があれば、文字が隣の線にかからない所まで離す。
    let text = items
        .iter()
        .filter(|i| matches!(routes[i.line].sides[i.end.min(1)], Side::Top | Side::Bottom))
        .filter_map(|i| g.lines[i.line].text)
        .map(|t| t.width + g.gap / 2.0)
        .fold(0.0, f64::max);
    let step = (half * 2.0 / gaps).min(text.max(g.gap * 2.0));
    let start = -step * real(items.len().saturating_sub(1)) / 2.0;
    for (i, item) in items.iter_mut().enumerate() {
        item.wish = start + step * real(i);
    }
    items
}

/// 向かい合う 2 つの辺のものを、それぞれの順を保ったまま、位置の順に 1 列にする。
fn merge([near, far]: [Vec<Item>; 2]) -> Vec<Item> {
    let mut out = Vec::with_capacity(near.len() + far.len());
    let (mut near, mut far) = (near.into_iter().peekable(), far.into_iter().peekable());
    loop {
        // まっすぐな線は両方の列に同じ順で出てくるので、そこで足並みをそろえて 1 つにする。
        let from_near = match (near.peek(), far.peek()) {
            (None, None) => break,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(a), Some(b)) if a.end == 2 && b.end == 2 => {
                let wish = f64::midpoint(a.wish, b.wish);
                out.extend(near.next().map(|a| Item { wish, ..a }));
                far.next();
                continue;
            }
            (Some(a), Some(b)) => b.end == 2 || (a.end != 2 && a.wish <= b.wish),
        };
        out.extend(if from_near { near.next() } else { far.next() });
    }
    out
}

/// 「`items[before]` から `distance` 以上あける」の一覧（並べるものごと）。
type Spacing = Vec<Vec<(usize, f64)>>;

/// 同じ辺の隣どうしと、向かいの辺の隣とのあいだに空ける距離。
fn spacing(items: &[Item], same: impl Fn(&Item, &Item) -> f64, across: f64) -> Spacing {
    let mut last: [Option<usize>; 2] = [None; 2];
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let mut from = Vec::new();
        for (k, slot) in last.iter_mut().enumerate() {
            if let Some(j) = *slot {
                let together = item.on[k];
                from.push((
                    j,
                    if together {
                        same(&items[j], item)
                    } else {
                        across
                    },
                ));
            }
            if item.on[k] {
                *slot = Some(i);
            }
        }
        out.push(from);
    }
    out
}

/// 並べるものの位置。同じ辺の間隔は `gap` 以上にし、入りきらなければ全体を同じ割合で詰める。
///
/// 向かいの辺のつなぎ口とは、余裕があれば `gap`、無ければその 4 分の 1 まで寄せる（同じ箱の辺の間隔を先に守る）。
fn spread(g: &Graph, routes: &[Route], items: &[Item]) -> Vec<f64> {
    // 横に出る線の文字は、線の上下にはみ出すので、その分も空ける。
    let tall = |i: &Item| {
        let end = i.end.min(1);
        let sideways = matches!(routes[i.line].sides[end], Side::Left | Side::Right);
        let text = g.lines[i.line].text.filter(|_| sideways);
        text.map_or(0.0, |t| t.height / 2.0)
    };
    let roomy = |a: &Item, b: &Item| g.gap.max(tall(a) + tall(b) + g.gap / 4.0);
    let choices = [
        spacing(items, roomy, g.gap),
        spacing(items, |_, _| g.gap, g.gap),
        spacing(items, |_, _| g.gap, g.gap / 2.0),
        spacing(items, |_, _| g.gap, g.gap / 4.0),
    ];
    let tightest = choices.len() - 1;
    let fits = (0..tightest).find(|&k| squeeze(items, &choices[k]) >= 1.0);
    let mut steps = choices
        .into_iter()
        .nth(fits.unwrap_or(tightest))
        .unwrap_or_default();
    let ratio = squeeze(items, &steps);
    if ratio < 1.0 {
        for (_, step) in steps.iter_mut().flatten() {
            *step *= ratio;
        }
    }

    // 後ろのものが入る、いちばん後ろの位置を先に求め、望みの位置をその中に収める。
    let mut highest: Vec<f64> = items.iter().map(|i| i.half).collect();
    for i in (0..items.len()).rev() {
        for &(j, step) in &steps[i] {
            highest[j] = highest[j].min(highest[i] - step);
        }
    }
    let mut out: Vec<f64> = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let after = steps[i].iter().map(|&(j, step)| out[j] + step);
        let lowest = after.fold(-item.half, f64::max);
        out.push(item.wish.max(lowest).min(highest[i]));
    }
    out
}

/// `steps` の間隔を何倍までなら保てるか。
fn squeeze(items: &[Item], steps: &Spacing) -> f64 {
    let mut ratio = f64::INFINITY;
    for i in 0..items.len() {
        // `i` から後ろのものまでに、少なくとも要る距離。
        let mut needed = vec![f64::NEG_INFINITY; items.len()];
        needed[i] = 0.0;
        for j in i + 1..items.len() {
            let via = steps[j].iter().map(|&(k, step)| needed[k] + step);
            needed[j] = via.fold(f64::NEG_INFINITY, f64::max);
            if needed[j] > 0.0 {
                ratio = ratio.min((items[i].half + items[j].half) / needed[j]);
            }
        }
    }
    ratio
}

/// 置き済みの線の文字。
struct Taken {
    /// （通路, 箱が手前側か, 通路に沿ったマスの番号）。
    place: (Channel, bool, usize),
    along: (f64, f64),
    lane: usize,
}

/// 線の文字を、どちらの端の近くの、どの帯に置くかを決める。
fn label(g: &Graph, p: &Placement, routes: &[Route], ports: &mut Ports) {
    let mut taken: Vec<Taken> = Vec::new();
    for (l, r) in routes.iter().enumerate() {
        let Some(text) = g.lines[l].text else {
            continue;
        };
        // （避けられなかった線の数, 横に出る線か, 同じ辺のほかの線の数）が小さい端を選ぶ。
        let mut least = (usize::MAX, true, usize::MAX);
        let mut best = None;
        for end in [1, 0] {
            let v = g.lines[l].ends[end];
            let side = r.sides[end];
            let across = matches!(side, Side::Top | Side::Bottom);
            let length = if across { text.width } else { text.height };
            let at = ports.offsets[l][end];
            let mut others = on_side(g, routes, &ports.offsets, v, side);
            if let Some(own) = others.iter().position(|o| o.total_cmp(&at).is_eq()) {
                others.remove(own);
            }
            let (hits, along) = window(at, length, &others, g.gap / 4.0);
            let key = (hits, !across, others.len());
            if key < least {
                least = key;
                best = Some(Label {
                    end,
                    along,
                    lane: 0,
                });
            }
        }
        let Some(mut label) = best else { continue };
        let side = r.sides[label.end];
        let cell = p.cells[g.lines[l].ends[label.end]];
        let near = matches!(side, Side::Bottom | Side::Right);
        let place = (facing(cell, side), near, along(cell, side));
        let pad = g.gap / 4.0;
        let clash = |lane: usize| {
            taken.iter().any(|t| {
                t.place == place
                    && t.lane == lane
                    && t.along.0 < label.along.1 + pad
                    && label.along.0 < t.along.1 + pad
            })
        };
        label.lane = (0..=routes.len()).find(|&k| !clash(k)).unwrap_or(0);
        taken.push(Taken {
            place,
            along: label.along,
            lane: label.lane,
        });
        ports.labels[l] = Some(label);
    }
}

/// つなぎ口 `at` の線の上に、長さ `length` の文字を置く範囲。同じ辺から出るほかの線を、なるべく避ける。
/// 避けられなかった線の数も返す。
fn window(at: f64, length: f64, others: &[f64], pad: f64) -> (usize, (f64, f64)) {
    // 自分の線が、文字の端からこれだけ内側を通る。
    let inner = (length / 2.0).min(pad * 2.0);
    let (first, last) = (at - length + inner, at - inner);
    let before = others
        .iter()
        .copied()
        .filter(|&o| o < at)
        .fold(f64::NEG_INFINITY, f64::max);
    let after = others
        .iter()
        .copied()
        .filter(|&o| o > at)
        .fold(f64::INFINITY, f64::min);
    let middle = at - length / 2.0;
    let clear = middle.min(after - pad - length).max(before + pad);
    let hits = |lo: f64| {
        let covered = |o: &&f64| lo - pad * 0.99 < **o && **o < lo + length + pad * 0.99;
        others.iter().filter(covered).count()
    };
    let mut best = (usize::MAX, middle);
    for lo in [middle, clear.max(first).min(last), last, first] {
        let count = hits(lo);
        if count < best.0 {
            best = (count, lo);
        }
    }
    (best.0, (best.1, best.1 + length))
}
