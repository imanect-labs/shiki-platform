//! 通路の幅を決めて、全部の座標を出す。
//!
//! 1 本の通路は、手前（上・左）の箱の側から順に、次の帯に分かれる:
//! 余白、手前の箱の線の文字、手前で終わる枠の縁、線の段、向こうで始まる枠の縁と名前、向こうの箱の線の文字、余白。
//!
//! 縦の通路の段 → 横の位置 → 横の通路の段 → 縦の位置、の順に決める。

use super::input::Graph;
use super::place::Placement;
use super::ports::{Label, Ports};
use super::route::{Channel, Route};
use super::tracks::{self, Run};
use super::{
    real, Layout, LayoutError, PlacedEdge, PlacedGroup, PlacedNode, Point, Port, Rect, Side, Size,
};

/// 通路 1 本の帯の幅。
#[derive(Debug, Clone, Default)]
struct Band {
    /// 通路の始まりの位置。
    start: f64,
    /// 箱とのあいだの余白。
    clear: f64,
    /// 手前・向こうの、文字の帯の幅。
    lanes: [Vec<f64>; 2],
    /// 手前で終わる枠・向こうで始まる枠の縁に使う幅。
    frames: [f64; 2],
    /// 段の並び全体の幅。
    lines: f64,
}

impl Band {
    fn lanes_width(&self, far: usize) -> f64 {
        self.lanes[far].iter().sum()
    }

    fn thickness(&self) -> f64 {
        self.clear * 2.0
            + self.lanes_width(0)
            + self.lanes_width(1)
            + self.frames[0]
            + self.frames[1]
            + self.lines
    }

    fn end(&self) -> f64 {
        self.start + self.thickness()
    }

    /// 手前で終わる枠の縁の位置。
    fn frame_end(&self) -> f64 {
        self.start + self.clear + self.lanes_width(0) + self.frames[0]
    }

    /// 向こうで始まる枠の縁の位置。
    fn frame_start(&self) -> f64 {
        self.frame_end() + self.lines
    }

    fn track(&self, track: usize, gap: f64) -> f64 {
        self.frame_end() + tracks::offset(track, gap)
    }

    /// 文字の帯の真ん中。帯は箱に近い方から数える。
    fn lane_middle(&self, far: usize, lane: usize) -> f64 {
        let before: f64 = self.lanes[far][..lane].iter().sum();
        let depth = self.clear + before + self.lanes[far][lane] / 2.0;
        if far == 0 {
            self.start + depth
        } else {
            self.end() - depth
        }
    }
}

/// 縦か横の、片方の軸。
struct Axis {
    /// 通路（行か列の数 + 1）。
    bands: Vec<Band>,
    /// 行の高さか、列の幅。
    spans: Vec<f64>,
}

impl Axis {
    /// 通路の始まりを順に決めて、全体の長さを返す。
    fn settle(&mut self) -> f64 {
        let mut at = 0.0;
        for i in 0..self.bands.len() {
            self.bands[i].start = at;
            at = self.bands[i].end() + self.spans.get(i).copied().unwrap_or(0.0);
        }
        at
    }

    /// 行か列 `i` の真ん中。
    fn middle(&self, i: usize) -> f64 {
        self.bands[i].end() + self.spans[i] / 2.0
    }
}

struct Assembler<'a> {
    g: &'a Graph,
    p: &'a Placement,
    routes: &'a [Route],
    ports: &'a Ports,
    /// 線ごと・通る通路ごとの段。
    tracks: Vec<Vec<usize>>,
    x: Axis,
    y: Axis,
}

/// 座標にする。版面の上限を超えたら断る。
///
/// 枠の名前を置く所に線が通っていたら、枠の左の縁の内側に名前の幅だけ場所を足して、計算し直す。そこには縦の線が
/// 通らないので、名前に線が重ならない。全部の枠に足すと版面の上限を超えるときは、入る枠にだけ足す。残った枠は
/// [`Layout::crossed_names`] に載る。
pub(super) fn assemble(
    g: &Graph,
    p: &Placement,
    routes: &[Route],
    ports: &Ports,
    max: Size,
) -> Result<Layout, LayoutError> {
    make_room(g.frames.len(), |roomy| {
        once(g, p, routes, ports, max, roomy)
    })
}

/// 名前のまわりに余白を取れなかった枠に、名前だけの場所を足していく。
///
/// `once` は、場所を足す枠を受け取って、結果と、余白を取れなかった枠の番号を返す。版面に入らなければ `Err`。
fn make_room<T, E>(
    frames: usize,
    mut once: impl FnMut(&[bool]) -> Result<(T, Vec<usize>), E>,
) -> Result<T, E> {
    let mut roomy = vec![false; frames];
    let (mut best, mut hidden) = once(&roomy)?;
    // 1 回ごとに、場所を足す枠が必ず増える。増えなければ抜けるので、多くても枠の数だけくり返せば終わる。
    while hidden.iter().any(|&f| !roomy[f]) {
        let mut all = roomy.clone();
        for &f in &hidden {
            all[f] = true;
        }
        let Ok(next) = once(&all) else {
            break;
        };
        roomy = all;
        (best, hidden) = next;
    }
    // 全部は入らなければ、1 つずつ足して、重なりの減るものを残す。もう足してある枠は、そのままにする。
    for f in hidden.clone() {
        if roomy[f] {
            continue;
        }
        roomy[f] = true;
        match once(&roomy) {
            Ok(next) if next.1.len() < hidden.len() => (best, hidden) = next,
            _ => roomy[f] = false,
        }
    }
    Ok(best)
}

/// 1 回だけ座標にする。`roomy` は、名前だけの場所を取る枠（足りない分は取らない）。名前のまわりに余白を取れなかった
/// 枠の番号も返す。
pub(super) fn once(
    g: &Graph,
    p: &Placement,
    routes: &[Route],
    ports: &Ports,
    max: Size,
    roomy: &[bool],
) -> Result<(Layout, Vec<usize>), LayoutError> {
    let mut a = Assembler::new(g, p, routes, ports, roomy);
    a.settle_columns();
    let width = a.x.settle();
    a.settle_rows();
    let height = a.y.settle();
    let size = Size { width, height };
    if !(width <= max.width && height <= max.height) {
        return Err(LayoutError::TooLarge {
            nodes: g.ids.len(),
            edges: g.lines.len(),
            needed: size,
            max,
        });
    }
    Ok(a.finish(size))
}

/// 手前（0）か向こう（1）か。箱の右と下の辺が、通路の手前側になる。
fn far(side: Side) -> usize {
    usize::from(matches!(side, Side::Top | Side::Left))
}

impl<'a> Assembler<'a> {
    /// `roomy` は、左の縁の内側に、名前だけの場所を取る枠。
    fn new(
        g: &'a Graph,
        p: &'a Placement,
        routes: &'a [Route],
        ports: &'a Ports,
        roomy: &[bool],
    ) -> Self {
        let pad = g.gap / 2.0;
        let mut x = Axis {
            bands: vec![Band::default(); p.cols + 1],
            spans: vec![0.0; p.cols],
        };
        let mut y = Axis {
            bands: vec![Band::default(); p.rows + 1],
            spans: vec![0.0; p.rows],
        };
        for (c, s) in p.cells.iter().zip(&g.sizes) {
            x.spans[c.col] = x.spans[c.col].max(s.width);
            y.spans[c.row] = y.spans[c.row].max(s.height);
        }
        for (l, label) in ports.labels.iter().enumerate() {
            let (Some(label), Some(text)) = (label, g.lines[l].text) else {
                continue;
            };
            let cell = p.cells[g.lines[l].ends[label.end]];
            let side = routes[l].sides[label.end];
            // 文字は、箱の列（行）の幅からはみ出さない。
            let reach = 2.0 * label.along.0.abs().max(label.along.1.abs()) + pad;
            let (span, band, thick) = match super::route::facing(cell, side) {
                Channel::Across(i) => (&mut x.spans[cell.col], &mut y.bands[i], text.height),
                Channel::Down(i) => (&mut y.spans[cell.row], &mut x.bands[i], text.width),
            };
            *span = span.max(reach);
            let lanes = &mut band.lanes[far(side)];
            if lanes.len() <= label.lane {
                lanes.resize(label.lane + 1, 0.0);
            }
            lanes[label.lane] = lanes[label.lane].max(thick + pad);
        }
        for (i, (f, r)) in g.frames.iter().zip(&p.regions).enumerate() {
            let edge = |v: &mut f64, w: f64| *v = v.max(w);
            let roomy = roomy.get(i) == Some(&true);
            let name = if roomy { f.name.width + pad } else { 0.0 };
            edge(&mut x.bands[r.left].frames[1], pad + name);
            edge(&mut x.bands[r.right + 1].frames[0], pad);
            edge(&mut y.bands[r.top].frames[1], f.name.height + pad * 1.5);
            edge(&mut y.bands[r.bottom + 1].frames[0], pad);
        }
        Self {
            g,
            p,
            routes,
            ports,
            tracks: routes.iter().map(|r| vec![0; r.channels.len()]).collect(),
            x,
            y,
        }
    }

    /// 通路 `channel` を走る線の（線, 通る順の番号）。
    fn users(&self, channel: Channel) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (l, r) in self.routes.iter().enumerate() {
            if !r.straight {
                let hits = r
                    .channels
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| **c == channel);
                out.extend(hits.map(|(k, _)| (l, k)));
            }
        }
        out
    }

    /// 縦の通路の段を決める。縦の位置はまだ無いので、行と通路の番号を大きく離した目盛りで代える。
    fn settle_columns(&mut self) {
        let far_apart =
            1.0 + 4.0 * self.g.gap + 2.0 * self.y.spans.iter().copied().fold(0.0, f64::max);
        for i in 0..self.x.bands.len() {
            let users = self.users(Channel::Down(i));
            let runs: Vec<Run> = users
                .iter()
                .map(|&(l, k)| {
                    self.run(l, k, |cell, next, offset| match next {
                        Some(n) => real(2 * index(self.routes[l].channels[n])) * far_apart,
                        None => real(2 * cell.row + 1) * far_apart + offset,
                    })
                })
                .collect();
            let (tracks, count) = tracks::assign(&runs, self.g.gap);
            for (&(l, k), t) in users.iter().zip(tracks) {
                self.tracks[l][k] = t;
            }
            widen(&mut self.x.bands, i, count, self.g.gap);
        }
        // 枠の名前が、枠の幅に入るようにする。
        for (f, r) in self.g.frames.iter().zip(&self.p.regions) {
            self.x.settle();
            let inside = self.x.bands[r.right + 1].frame_end() - self.x.bands[r.left].frame_start();
            let short = f.name.width + self.g.gap - inside;
            if short > 0.0 {
                self.x.spans[r.right] += short;
            }
        }
    }

    /// 横の通路の段を決める。横の位置は決まっている。
    fn settle_rows(&mut self) {
        for i in 0..self.y.bands.len() {
            let users = self.users(Channel::Across(i));
            let runs: Vec<Run> = users
                .iter()
                .map(|&(l, k)| {
                    self.run(l, k, |cell, next, offset| match next {
                        Some(n) => self.channel_at(l, n),
                        None => self.x.middle(cell.col) + offset,
                    })
                })
                .collect();
            let (tracks, count) = tracks::assign(&runs, self.g.gap);
            for (&(l, k), t) in users.iter().zip(tracks) {
                self.tracks[l][k] = t;
            }
            widen(&mut self.y.bands, i, count, self.g.gap);
        }
    }

    /// 線 `l` の `k` 番目の通路での範囲と、両端の出口。`at` は（箱のマス, 隣の通路, つなぎ口）から、通路に沿った
    /// 位置を返す（隣の通路は通る順の番号。無ければ、箱のつなぎ口）。
    fn run(
        &self,
        l: usize,
        k: usize,
        at: impl Fn(super::place::Cell, Option<usize>, f64) -> f64,
    ) -> Run {
        let r = &self.routes[l];
        let cells = self.g.lines[l].ends.map(|v| self.p.cells[v]);
        let own = r.channels[k];
        let mut exits = [(0.0, false); 2];
        for (end, exit) in exits.iter_mut().enumerate() {
            let next = if end == 0 {
                k.checked_sub(1)
            } else {
                Some(k + 1)
            };
            let next = next.filter(|&n| n < r.channels.len());
            let position = at(cells[end], next, self.ports.offsets[l][end]);
            // 通路のどちら側へ出るか。箱へ出るなら、その箱のある側。通路へ曲がるなら、その先のある側。
            let onward = if next.is_none() {
                far(r.sides[end]) == 1
            } else {
                let after = if end == 0 {
                    k.checked_sub(2)
                } else {
                    Some(k + 2)
                };
                let there = after.and_then(|n| r.channels.get(n)).map_or_else(
                    || match own {
                        Channel::Across(_) => 2 * cells[end].row + 1,
                        Channel::Down(_) => 2 * cells[end].col + 1,
                    },
                    |&c| 2 * index(c),
                );
                there > 2 * index(own)
            };
            *exit = (position, onward);
        }
        let (a, b) = (exits[0].0, exits[1].0);
        Run {
            range: (a.min(b), a.max(b)),
            exits,
        }
    }

    fn channel_at(&self, l: usize, k: usize) -> f64 {
        let track = self.tracks[l][k];
        match self.routes[l].channels[k] {
            Channel::Across(i) => self.y.bands[i].track(track, self.g.gap),
            Channel::Down(i) => self.x.bands[i].track(track, self.g.gap),
        }
    }

    fn node_rect(&self, v: usize) -> Rect {
        let (c, s) = (self.p.cells[v], self.g.sizes[v]);
        Rect {
            x: self.x.middle(c.col) - s.width / 2.0,
            y: self.y.middle(c.row) - s.height / 2.0,
            width: s.width,
            height: s.height,
        }
    }

    fn port(&self, l: usize, end: usize) -> Port {
        let v = self.g.lines[l].ends[end];
        let (c, r) = (self.p.cells[v], self.node_rect(v));
        let side = self.routes[l].sides[end];
        let offset = self.ports.offsets[l][end];
        let (x, y) = (self.x.middle(c.col) + offset, self.y.middle(c.row) + offset);
        let point = match side {
            Side::Top => Point { x, y: r.y },
            Side::Bottom => Point { x, y: r.bottom() },
            Side::Left => Point { x: r.x, y },
            Side::Right => Point { x: r.right(), y },
        };
        Port {
            node_id: self.g.ids[v].clone(),
            side,
            point,
        }
    }

    fn points(&self, l: usize, from: Point, to: Point) -> Vec<Point> {
        let r = &self.routes[l];
        let mut out = vec![from];
        if !r.straight {
            let mut at = from;
            for (k, c) in r.channels.iter().enumerate() {
                match c {
                    Channel::Across(_) => at.y = self.channel_at(l, k),
                    Channel::Down(_) => at.x = self.channel_at(l, k),
                }
                out.push(at);
            }
            match r.channels.last() {
                Some(Channel::Across(_)) => at.x = to.x,
                _ => at.y = to.y,
            }
            out.push(at);
        }
        out.push(to);
        out
    }

    fn text(&self, l: usize, label: Label, size: Size) -> Rect {
        let c = self.p.cells[self.g.lines[l].ends[label.end]];
        let side = self.routes[l].sides[label.end];
        match super::route::facing(c, side) {
            Channel::Across(i) => Rect {
                x: self.x.middle(c.col) + label.along.0,
                y: self.y.bands[i].lane_middle(far(side), label.lane) - size.height / 2.0,
                width: size.width,
                height: size.height,
            },
            Channel::Down(i) => Rect {
                x: self.x.bands[i].lane_middle(far(side), label.lane) - size.width / 2.0,
                y: self.y.middle(c.row) + label.along.0,
                width: size.width,
                height: size.height,
            },
        }
    }

    /// 座標と、名前のまわりに余白を取れなかった枠の番号（線が横切るとは限らない）。
    fn finish(self, size: Size) -> (Layout, Vec<usize>) {
        let g = self.g;
        let edges: Vec<PlacedEdge> = (0..g.lines.len())
            .map(|l| {
                let (from, to) = (self.port(l, 0), self.port(l, 1));
                PlacedEdge {
                    id: g.lines[l].id.clone(),
                    points: self.points(l, from.point, to.point),
                    text: self.ports.labels[l]
                        .zip(g.lines[l].text)
                        .map(|(label, size)| self.text(l, label, size)),
                    from,
                    to,
                }
            })
            .collect();
        let mut hidden = Vec::new();
        let mut groups = Vec::new();
        for f in 0..g.frames.len() {
            let (group, clear) = self.group(f, &edges);
            groups.push(group);
            if !clear {
                hidden.push(f);
            }
        }
        let layout = Layout {
            size,
            nodes: (0..g.ids.len())
                .map(|v| PlacedNode {
                    id: g.ids[v].clone(),
                    rect: self.node_rect(v),
                })
                .collect(),
            against_flow: g
                .lines
                .iter()
                .zip(&self.p.against)
                .filter(|(_, &against)| against)
                .map(|(l, _)| l.id.clone())
                .collect(),
            crowded: self.ports.crowded.clone(),
            crossed_texts: crossed_texts(&edges),
            crossed_names: groups
                .iter()
                .filter(|group| edges.iter().any(|e| crosses(e, &group.name)))
                .map(|group| group.id.clone())
                .collect(),
            groups,
            edges,
        };
        (layout, hidden)
    }

    /// 置いた枠と、名前を線から離して置けたか。
    fn group(&self, f: usize, edges: &[PlacedEdge]) -> (PlacedGroup, bool) {
        let (frame, r) = (&self.g.frames[f], self.p.regions[f]);
        let (left, right) = (
            self.x.bands[r.left].frame_start(),
            self.x.bands[r.right + 1].frame_end(),
        );
        let (top, bottom) = (
            self.y.bands[r.top].frame_start(),
            self.y.bands[r.bottom + 1].frame_end(),
        );
        let pad = self.g.gap / 2.0;
        // 名前は左から見て、線が通らない最初の所に置く。無ければ左端。
        let y = top + pad / 2.0;
        let crossing: Vec<f64> = edges
            .iter()
            .flat_map(|e| e.points.windows(2))
            .filter(|w| {
                let (lo, hi) = (w[0].y.min(w[1].y), w[0].y.max(w[1].y));
                lo < y + frame.name.height && y < hi
            })
            .map(|w| w[0].x)
            .collect();
        let start = left + pad;
        let clear = |x: f64| {
            x + frame.name.width <= right - pad * 0.99
                && !crossing
                    .iter()
                    .any(|&c| x - pad * 0.49 < c && c < x + frame.name.width + pad * 0.49)
        };
        let x = std::iter::once(start)
            .chain(crossing.iter().map(|c| c + pad / 2.0))
            .filter(|&x| x >= start && clear(x))
            .fold(f64::INFINITY, f64::min);
        let group = PlacedGroup {
            id: frame.id.clone(),
            rect: Rect {
                x: left,
                y: top,
                width: right - left,
                height: bottom - top,
            },
            name: Rect {
                x: if x.is_finite() { x } else { start },
                y,
                width: frame.name.width,
                height: frame.name.height,
            },
        };
        (group, x.is_finite())
    }
}

/// 線が四角の内側を通るか。端に触れるだけなら、通るとはみなさない。
fn crosses(e: &PlacedEdge, r: &Rect) -> bool {
    e.points.windows(2).any(|w| {
        let (x, y) = ((w[0].x, w[1].x), (w[0].y, w[1].y));
        x.0.min(x.1) < r.right()
            && r.x < x.0.max(x.1)
            && y.0.min(y.1) < r.bottom()
            && r.y < y.0.max(y.1)
    })
}

/// 文字をほかの線が横切る線の ID。
fn crossed_texts(edges: &[PlacedEdge]) -> Vec<String> {
    edges
        .iter()
        .filter(|e| {
            let others = || edges.iter().filter(|o| o.id != e.id);
            e.text.is_some_and(|t| others().any(|o| crosses(o, &t)))
        })
        .map(|e| e.id.clone())
        .collect()
}

fn index(c: Channel) -> usize {
    match c {
        Channel::Across(i) | Channel::Down(i) => i,
    }
}

/// 段の数に合わせて、通路の幅を決める。
fn widen(bands: &mut [Band], i: usize, tracks: usize, gap: f64) {
    let outer = i == 0 || i + 1 == bands.len();
    let band = &mut bands[i];
    // 矢印の先が入る余白。
    band.clear = gap * 1.5;
    if outer && band.lanes.iter().all(Vec::is_empty) && tracks == 0 {
        band.clear = gap / 2.0;
    }
    band.lines = if tracks > 0 {
        real(tracks + 1) * gap
    } else if band.frames.iter().all(|&f| f > 0.0) || outer {
        gap
    } else {
        0.0
    };
}

#[cfg(test)]
mod tests {
    use super::make_room;

    /// `once` の代わり。場所を足す枠の数の上限 `most` を超えたら断り、余白を取れない枠は `hidden` で決める。
    /// 結果には、場所を足した枠をそのまま返す。計算した回数も返す。
    fn run(
        frames: usize,
        most: usize,
        hidden: impl Fn(&[bool], usize) -> bool,
    ) -> (Result<Vec<bool>, ()>, usize) {
        let mut calls = 0;
        let result = make_room(frames, |roomy| {
            calls += 1;
            assert!(calls <= 3 * frames + 1, "終わらない");
            if roomy.iter().filter(|&&r| r).count() > most {
                return Err(());
            }
            let left = (0..frames).filter(|&f| hidden(roomy, f)).collect();
            Ok((roomy.to_vec(), left))
        });
        (result, calls)
    }

    #[test]
    fn frames_get_room_until_every_name_is_clear() {
        assert_eq!(run(3, 3, |_, _| false), (Ok(vec![false; 3]), 1));
        assert_eq!(run(3, 3, |roomy, f| !roomy[f]), (Ok(vec![true; 3]), 2));
        // 1 つ足すと、次の枠がふさがる。
        let chain = |roomy: &[bool], f: usize| !roomy[f] && (f == 0 || roomy[f - 1]);
        assert_eq!(run(4, 4, chain), (Ok(vec![true; 4]), 5));
    }

    /// 場所を足しても、また余白を取れない枠があっても、同じ計算をくり返さずに終わる。
    #[test]
    fn frames_that_stay_hidden_do_not_loop_forever() {
        // どの枠も、足しても変わらない。
        assert_eq!(run(3, 3, |_, _| true), (Ok(vec![true; 3]), 2));
        // 枠 0 だけが、足しても変わらない。ほかの枠の場所は残る。
        let first_stays = |roomy: &[bool], f: usize| f == 0 || !roomy[f];
        assert_eq!(run(3, 3, first_stays), (Ok(vec![true; 3]), 2));
        // 枠 0 は変わらず、枠 2 は後からふさがり、そこに足すと版面に入らない。足してある枠の場所は無くさない。
        let later = |roomy: &[bool], f: usize| f == 0 || (f == 2 && roomy[0]);
        assert_eq!(run(3, 1, later), (Ok(vec![true, false, false]), 4));
    }

    #[test]
    fn only_frames_that_fit_get_room() {
        // 全部には足せなければ、入る 1 つにだけ足す。
        assert_eq!(
            run(3, 1, |roomy, f| !roomy[f]),
            (Ok(vec![true, false, false]), 5)
        );
        // 足しても重なりが減らない枠には、足さない。
        let second_only = |roomy: &[bool], f: usize| f == 0 || !roomy[f];
        assert_eq!(run(2, 1, second_only), (Ok(vec![false, true]), 4));
    }

    #[test]
    fn a_figure_that_never_fits_is_refused() {
        let result: Result<(), &str> = make_room(2, |_| Err("入らない"));
        assert_eq!(result, Err("入らない"));
    }
}
