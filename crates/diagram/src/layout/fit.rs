//! 置き方と通り道を決めて座標にする。版面の上限に入らなければ、別の置き方と通り道を試す。

use super::input::Graph;
use super::place::{place, Placement};
use super::ports::{self, Ports};
use super::route::{Route, Router, Taste};
use super::{assemble, Arrangement, Layout, LayoutError, LayoutOptions, Size};

/// つなぎ口が詰まったときの、通り道の決め直しの回数。
const RETRIES: usize = 6;
/// 通り道の候補の組み合わせを試す図の大きさ。これより大きい図は、分ければここまで小さくできる。
const FEW_LINES: usize = 4;
const FEW_NODES: usize = 8;
/// 全部の組を試す数の上限。
const ALL_SETS: usize = 10_000;

pub(super) fn arrange(g: &Graph, options: &LayoutOptions) -> Result<Layout, LayoutError> {
    let placement = place(g, options.arrangement, None);
    let mut router = Router::new(g, &placement, options.arrangement);
    let (routes, ports) = roomy(g, &placement, &mut router, RETRIES);
    let first = assemble::assemble(g, &placement, &routes, &ports, options.max);
    let Err(error @ LayoutError::TooLarge { .. }) = first else {
        return first;
    };
    if is_hopeless(g, options.max) {
        return Err(error);
    }
    let mut fitting = Fitting {
        g,
        options,
        best: None,
    };
    fitting.vary(&placement, &mut router);
    if g.lines.len() <= FEW_LINES && g.ids.len() <= FEW_NODES {
        fitting.search(&placement, &mut router);
        if options.arrangement == Arrangement::Free {
            // 横に並べる置き方と、縦に積む置き方。
            let mut tried = vec![placement];
            for unit in [0.4, 2.5] {
                let placement = place(g, options.arrangement, Some(unit));
                // 箱が少ないと、同じ置き方になることが多い。
                if tried.contains(&placement) {
                    continue;
                }
                let mut router = Router::new(g, &placement, options.arrangement);
                roomy(g, &placement, &mut router, RETRIES);
                fitting.vary(&placement, &mut router);
                fitting.search(&placement, &mut router);
                tried.push(placement);
            }
        }
    }
    fitting.best.ok_or(error)
}

/// 線の通り道とつなぎ口を決める。つなぎ口が詰まった辺があれば、空いている辺へ線を移して、`retries` 回まで決め直す。
fn roomy(g: &Graph, p: &Placement, router: &mut Router<'_>, retries: usize) -> (Vec<Route>, Ports) {
    // 詰まった辺の数と、いちばん狭い間隔（狭いほど悪い）。
    let badness = |ports: &Ports| {
        let gaps = ports.crowded.iter().map(|c| c.gap);
        (ports.crowded.len(), -gaps.fold(f64::INFINITY, f64::min))
    };
    let routes = router.solve();
    let ports = ports::assign(g, p, &routes);
    let mut last = ports.crowded.clone();
    let mut best = (routes, ports);
    for _ in 0..retries {
        if last.is_empty() || !router.relieve(&last) {
            break;
        }
        let routes = router.solve();
        let ports = ports::assign(g, p, &routes);
        last.clone_from(&ports.crowded);
        if badness(&ports) < badness(&best.1) {
            best = (routes, ports);
        }
    }
    best
}

/// 版面に入る配置を探すもの。
struct Fitting<'a> {
    g: &'a Graph,
    options: &'a LayoutOptions,
    /// 版面に入った配置のうち、つなぎ口の詰まった辺がいちばん少ないもの。
    best: Option<Layout>,
}

impl Fitting<'_> {
    /// これ以上探さなくてよいか。
    fn done(&self) -> bool {
        self.best.as_ref().is_some_and(|l| l.crowded.is_empty())
    }

    /// 座標にして、版面に入れば候補にする。はみ出す割合と、詰まった辺の数を返す。
    fn weigh(&mut self, p: &Placement, routes: &[Route], ports: &Ports) -> (f64, usize) {
        let max = self.options.max;
        let crowded = ports.crowded.len();
        // 枠の名前の場所を足すのは、候補として残すときだけでよい。
        match assemble::once(self.g, p, routes, ports, max, &[]) {
            Ok(_) => {
                if self.best.as_ref().is_none_or(|b| crowded < b.crowded.len()) {
                    self.best = assemble::assemble(self.g, p, routes, ports, max).ok();
                }
                (0.0, crowded)
            }
            Err(LayoutError::TooLarge { needed, .. }) => (excess(needed, max), crowded),
            Err(_) => (f64::INFINITY, crowded),
        }
    }

    /// 線を出す辺の好みを変えて、全部の線を通し直す。
    fn vary(&mut self, p: &Placement, router: &mut Router<'_>) {
        for taste in Taste::OTHERS {
            if self.done() {
                return;
            }
            router.restart(taste);
            let (routes, ports) = roomy(self.g, p, router, 1);
            self.weigh(p, &routes, &ports);
        }
    }

    /// 通り道の候補の組み合わせを試す。
    ///
    /// 組が [`ALL_SETS`] 以下なら全部を試すので、入る組があれば必ず見つかる（線が 2 本までなら、いつもこちら）。
    /// 多ければ、2 本ずつ全部の組に替えてみて、はみ出しの減るものを選ぶ。
    fn search(&mut self, p: &Placement, router: &mut Router<'_>) {
        if self.done() || self.g.lines.is_empty() {
            return;
        }
        router.restart(Taste::USUAL);
        let mut routes = router.solve();
        let mut least = self.weigh(p, &routes, &ports::assign(self.g, p, &routes));
        let choices: Vec<Vec<Route>> = (0..routes.len()).map(|l| router.choices(l)).collect();
        let lines: Vec<usize> = (0..routes.len()).collect();
        if choices.iter().map(Vec::len).product::<usize>() <= ALL_SETS {
            self.combine(p, &choices, &lines, &mut routes, &mut least);
            return;
        }
        for a in 0..lines.len() {
            for b in a + 1..lines.len() {
                self.combine(p, &choices, &[a, b], &mut routes, &mut least);
            }
        }
    }

    /// `lines` の線の候補を全部の組で試し、はみ出し（同じなら詰まった辺）のいちばん少ない組を `routes` に残す。
    fn combine(
        &mut self,
        p: &Placement,
        choices: &[Vec<Route>],
        lines: &[usize],
        routes: &mut [Route],
        least: &mut (f64, usize),
    ) {
        let mut best = routes.to_vec();
        // 線ごとの候補の番号。桁の繰り上がりの要領で、全部の組を回る。
        let mut at = vec![0; lines.len()];
        while !self.done() {
            for (&l, &i) in lines.iter().zip(&at) {
                routes[l].clone_from(&choices[l][i]);
            }
            let now = self.weigh(p, routes, &ports::assign(self.g, p, routes));
            if now < *least {
                *least = now;
                best.clone_from_slice(routes);
            }
            let Some(k) = (0..lines.len()).find(|&k| at[k] + 1 < choices[lines[k]].len()) else {
                break;
            };
            at[k] += 1;
            at[..k].fill(0);
        }
        routes.clone_from_slice(&best);
    }
}

/// どう置いても版面に入らないか。箱・線の文字・枠の名前は互いに重ならないので、面積の合計が版面を超えたら入らない。
fn is_hopeless(g: &Graph, max: Size) -> bool {
    let boxes = g.sizes.iter().copied();
    let texts = g.lines.iter().filter_map(|l| l.text);
    let names = g.frames.iter().map(|f| f.name);
    let areas = boxes.chain(texts).chain(names).map(|s| s.width * s.height);
    areas.sum::<f64>() > max.width * max.height
}

/// 版面の上限からはみ出す割合。
fn excess(needed: Size, max: Size) -> f64 {
    (needed.width / max.width - 1.0).max(0.0) + (needed.height / max.height - 1.0).max(0.0)
}
