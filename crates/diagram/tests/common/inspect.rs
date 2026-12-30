//! 配置の結果が条件を満たすかを、座標だけから確かめる。配置の計算の部品は使わない。

#![allow(dead_code)]

use std::collections::BTreeMap;

use diagram::{
    Arrangement, CheckedDiagram, Direction, Layout, LayoutOptions, Point, Rect, Side, Sizes,
};

const EPS: f64 = 1e-6;

/// 見やすさの目安（条件ではない）。
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Looks {
    /// 線どうしが交わる数。
    pub(crate) crossings: usize,
    /// 線の文字を、ほかの線が横切る数。
    pub(crate) text_hits: usize,
    /// 枠の名前を線が横切る数。
    pub(crate) name_hits: usize,
}

fn overlap(a: &Rect, b: &Rect) -> bool {
    a.x < b.right() - EPS
        && b.x < a.right() - EPS
        && a.y < b.bottom() - EPS
        && b.y < a.bottom() - EPS
}

fn inside(a: &Rect, b: &Rect) -> bool {
    a.x >= b.x - EPS
        && a.y >= b.y - EPS
        && a.right() <= b.right() + EPS
        && a.bottom() <= b.bottom() + EPS
}

fn segment(w: &[Point]) -> Rect {
    Rect {
        x: w[0].x.min(w[1].x),
        y: w[0].y.min(w[1].y),
        width: (w[0].x - w[1].x).abs(),
        height: (w[0].y - w[1].y).abs(),
    }
}

/// 区間が四角の内側（`grow` だけ広げたもの）を通るか。
fn enters(s: &Rect, r: &Rect, grow: f64) -> bool {
    s.x < r.right() + grow
        && r.x - grow < s.right()
        && s.y < r.bottom() + grow
        && r.y - grow < s.bottom()
}

/// 破れた条件の一覧。空なら、すべて満たす。
pub(crate) fn problems(
    d: &CheckedDiagram,
    sizes: &Sizes,
    options: &LayoutOptions,
    l: &Layout,
) -> Vec<String> {
    let mut bad = Vec::new();
    let canvas = Rect {
        x: 0.0,
        y: 0.0,
        width: l.size.width,
        height: l.size.height,
    };
    let numbers = l
        .nodes
        .iter()
        .map(|n| n.rect)
        .chain(l.groups.iter().flat_map(|g| [g.rect, g.name]))
        .chain(l.edges.iter().filter_map(|e| e.text))
        .flat_map(|r| [r.x, r.y, r.width, r.height])
        .chain(
            l.edges
                .iter()
                .flat_map(|e| &e.points)
                .flat_map(|p| [p.x, p.y]),
        );
    if !numbers
        .chain([l.size.width, l.size.height])
        .all(f64::is_finite)
    {
        bad.push("有限でない数がある".into());
    }
    let src = d.diagram();
    let rects: BTreeMap<&str, Rect> = l.nodes.iter().map(|n| (n.id.as_str(), n.rect)).collect();
    if rects.len() != src.nodes.len()
        || l.nodes.len() != src.nodes.len()
        || l.edges.len() != src.edges.len()
    {
        bad.push("箱か線の数が合わない".into());
        return bad;
    }
    check_nodes(sizes, l, &canvas, &mut bad);
    check_edges(d, l, &canvas, &rects, &mut bad);
    check_texts(d, l, &canvas, &mut bad);
    check_groups(d, l, &canvas, &rects, &mut bad);
    check_ports(l, options.gap, &mut bad);
    check_flow(d, options.arrangement, l, &rects, &mut bad);
    check_crossed(l, &mut bad);
    bad
}

fn check_nodes(sizes: &Sizes, l: &Layout, canvas: &Rect, bad: &mut Vec<String>) {
    for (i, a) in l.nodes.iter().enumerate() {
        let size = sizes.nodes[&a.id];
        if (a.rect.width - size.width).abs() > EPS || (a.rect.height - size.height).abs() > EPS {
            bad.push(format!("箱 {} の大きさが変わった", a.id));
        }
        if !inside(&a.rect, canvas) {
            bad.push(format!("箱 {} が版面からはみ出す", a.id));
        }
        for b in &l.nodes[i + 1..] {
            if overlap(&a.rect, &b.rect) {
                bad.push(format!("箱 {} と {} が重なる", a.id, b.id));
            }
        }
    }
}

fn check_edges(
    d: &CheckedDiagram,
    l: &Layout,
    canvas: &Rect,
    rects: &BTreeMap<&str, Rect>,
    bad: &mut Vec<String>,
) {
    let source: BTreeMap<&str, _> = d
        .diagram()
        .edges
        .iter()
        .map(|e| (e.id.as_str(), e))
        .collect();
    let mut runs: Vec<(&str, Rect)> = Vec::new();
    for e in &l.edges {
        let s = source[e.id.as_str()];
        if s.from != e.from.node_id || s.to != e.to.node_id {
            bad.push(format!("線 {} の両端の箱が違う", e.id));
        }
        for (port, end) in [
            (&e.from, e.points[0]),
            (&e.to, e.points[e.points.len() - 1]),
        ] {
            let r = rects[port.node_id.as_str()];
            let p = port.point;
            let on = match port.side {
                Side::Top => (p.y - r.y).abs() < EPS && r.x < p.x && p.x < r.right(),
                Side::Bottom => (p.y - r.bottom()).abs() < EPS && r.x < p.x && p.x < r.right(),
                Side::Left => (p.x - r.x).abs() < EPS && r.y < p.y && p.y < r.bottom(),
                Side::Right => (p.x - r.right()).abs() < EPS && r.y < p.y && p.y < r.bottom(),
            };
            if !on || p != end {
                bad.push(format!("線 {} のつなぎ口が箱の辺に無い", e.id));
            }
        }
        for w in e.points.windows(2) {
            let run = segment(w);
            if run.width > EPS && run.height > EPS {
                bad.push(format!("線 {} に斜めの区間がある", e.id));
            }
            if !inside(&run, canvas) {
                bad.push(format!("線 {} が版面からはみ出す", e.id));
            }
            for (id, r) in rects {
                let own = *id == s.from || *id == s.to;
                // つながっていない箱には、触れてもいけない。
                if enters(&run, r, if own { -EPS } else { EPS }) {
                    bad.push(format!("線 {} が箱 {id} の上を通る", e.id));
                }
            }
            for (other, r) in &runs {
                let flat = run.height < EPS && r.height < EPS && (run.y - r.y).abs() < EPS;
                let tall = run.width < EPS && r.width < EPS && (run.x - r.x).abs() < EPS;
                let shared = (flat && run.x < r.right() - EPS && r.x < run.right() - EPS)
                    || (tall && run.y < r.bottom() - EPS && r.y < run.bottom() - EPS);
                if shared && *other != e.id {
                    bad.push(format!("線 {} と {other} が同じ所を通る", e.id));
                }
            }
        }
        runs.extend(e.points.windows(2).map(|w| (e.id.as_str(), segment(w))));
    }
}

fn check_texts(d: &CheckedDiagram, l: &Layout, canvas: &Rect, bad: &mut Vec<String>) {
    let shown: BTreeMap<&str, bool> = d
        .edge_texts()
        .into_iter()
        .map(|t| (t.edge_id, !t.text.is_empty()))
        .collect();
    let texts: Vec<_> = l.edges.iter().filter_map(|e| Some((e, e.text?))).collect();
    for e in &l.edges {
        if e.text.is_some() != shown[e.id.as_str()] {
            bad.push(format!("線 {} の文字の有無が違う", e.id));
        }
    }
    for (i, (e, t)) in texts.iter().enumerate() {
        if !inside(t, canvas) {
            bad.push(format!("線 {} の文字が版面からはみ出す", e.id));
        }
        if !e.points.windows(2).any(|w| enters(&segment(w), t, -EPS)) {
            bad.push(format!("線 {} の文字が自分の線の上に無い", e.id));
        }
        for n in l.nodes.iter().filter(|n| overlap(&n.rect, t)) {
            bad.push(format!("線 {} の文字が箱 {} に重なる", e.id, n.id));
        }
        for (f, u) in &texts[i + 1..] {
            if overlap(t, u) {
                bad.push(format!("線 {} と {} の文字が重なる", e.id, f.id));
            }
        }
        for g in l.groups.iter().filter(|g| overlap(&g.name, t)) {
            bad.push(format!("線 {} の文字が枠 {} の名前に重なる", e.id, g.id));
        }
    }
}

fn check_groups(
    d: &CheckedDiagram,
    l: &Layout,
    canvas: &Rect,
    rects: &BTreeMap<&str, Rect>,
    bad: &mut Vec<String>,
) {
    let src = d.diagram();
    let filled = src
        .groups
        .iter()
        .filter(|g| src.nodes.iter().any(|n| n.group.as_ref() == Some(&g.id)));
    if filled.count() != l.groups.len() {
        bad.push("枠の数が合わない".into());
    }
    for (i, g) in l.groups.iter().enumerate() {
        if !inside(&g.rect, canvas) || !inside(&g.name, &g.rect) {
            bad.push(format!("枠 {} か名前がはみ出す", g.id));
        }
        for n in &src.nodes {
            let r = &rects[n.id.as_str()];
            let ok = if n.group.as_ref() == Some(&g.id) {
                inside(r, &g.rect)
            } else {
                !overlap(r, &g.rect)
            };
            if !ok {
                bad.push(format!("枠 {} と箱 {} の内外が違う", g.id, n.id));
            }
            if overlap(r, &g.name) {
                bad.push(format!("枠 {} の名前が箱 {} に重なる", g.id, n.id));
            }
        }
        for h in l.groups[i + 1..]
            .iter()
            .filter(|h| overlap(&g.rect, &h.rect))
        {
            bad.push(format!("枠 {} と {} が重なる", g.id, h.id));
        }
    }
}

/// 同じ箱の辺のつなぎ口は 1 点に重ならず、`gap` を割った辺は結果に載っている。
fn check_ports(l: &Layout, gap: f64, bad: &mut Vec<String>) {
    let mut sides: BTreeMap<(&str, Side), Vec<f64>> = BTreeMap::new();
    for p in l.edges.iter().flat_map(|e| [&e.from, &e.to]) {
        let at = if matches!(p.side, Side::Top | Side::Bottom) {
            p.point.x
        } else {
            p.point.y
        };
        sides.entry((&p.node_id, p.side)).or_default().push(at);
    }
    for ((id, side), mut at) in sides {
        at.sort_by(f64::total_cmp);
        let least = at
            .windows(2)
            .map(|w| w[1] - w[0])
            .fold(f64::INFINITY, f64::min);
        if least < EPS {
            bad.push(format!("箱 {id} の {side:?} でつなぎ口が重なる"));
        }
        let told = l.crowded.iter().find(|c| c.node_id == id && c.side == side);
        if (least < gap - EPS) != told.is_some()
            || told.is_some_and(|c| (c.gap - least).abs() > EPS)
        {
            bad.push(format!(
                "箱 {id} の {side:?} の間隔 {least} が結果と合わない"
            ));
        }
    }
}

/// 向きに逆らうと申告された線のほかは、始点の箱が終点の箱より前にある。
fn check_flow(
    d: &CheckedDiagram,
    arrangement: Arrangement,
    l: &Layout,
    rects: &BTreeMap<&str, Rect>,
    bad: &mut Vec<String>,
) {
    for e in &d.diagram().edges {
        let (a, b) = (&rects[e.from.as_str()], &rects[e.to.as_str()]);
        let ahead = match arrangement {
            Arrangement::TopToBottom => a.bottom() < b.y,
            Arrangement::LeftToRight => a.right() < b.x,
            Arrangement::Free => true,
        };
        let told = l.against_flow.contains(&e.id);
        let counts = e.direction == Direction::OneWay && e.from != e.to;
        if counts && ahead == told && arrangement != Arrangement::Free {
            bad.push(format!(
                "線 {} の並びが申告と違う（前後が正しい: {ahead}）",
                e.id
            ));
        }
        if told && (!counts || arrangement == Arrangement::Free) {
            bad.push(format!("線 {} を逆らう線と申告した", e.id));
        }
    }
}

/// 結果に載っている文字と枠の名前は、線が横切るものと過不足なく一致する。
fn check_crossed(l: &Layout, bad: &mut Vec<String>) {
    let hits = |own: Option<&str>, r: &Rect| {
        l.edges
            .iter()
            .filter(|e| own != Some(e.id.as_str()))
            .flat_map(|e| e.points.windows(2))
            .any(|w| enters(&segment(w), r, -EPS))
    };
    for e in &l.edges {
        let crossed = e.text.is_some_and(|t| hits(Some(&e.id), &t));
        if crossed != l.crossed_texts.contains(&e.id) {
            bad.push(format!("線 {} の文字を横切る線の申告が違う", e.id));
        }
    }
    for g in &l.groups {
        if hits(None, &g.name) != l.crossed_names.contains(&g.id) {
            bad.push(format!("枠 {} の名前を横切る線の申告が違う", g.id));
        }
    }
}

pub(crate) fn looks(l: &Layout) -> Looks {
    let runs: Vec<(usize, Rect)> = l
        .edges
        .iter()
        .enumerate()
        .flat_map(|(i, e)| e.points.windows(2).map(move |w| (i, segment(w))))
        .collect();
    let mut looks = Looks::default();
    for (k, (i, a)) in runs.iter().enumerate() {
        let crossing = runs[k + 1..].iter().filter(|(j, b)| {
            let (flat, tall) = if a.width > a.height { (a, b) } else { (b, a) };
            i != j
                && flat.height < EPS
                && tall.width < EPS
                && flat.x + EPS < tall.x
                && tall.x < flat.right() - EPS
                && tall.y + EPS < flat.y
                && flat.y < tall.bottom() - EPS
        });
        looks.crossings += crossing.count();
        looks.text_hits += l
            .edges
            .iter()
            .enumerate()
            .filter(|(j, e)| j != i && e.text.is_some_and(|t| enters(a, &t, -EPS)))
            .count();
        looks.name_hits += l.groups.iter().filter(|g| enters(a, &g.name, -EPS)).count();
    }
    looks
}
