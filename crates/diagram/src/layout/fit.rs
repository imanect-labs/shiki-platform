//! 置き方と通り道を決めて座標にする。版面の上限に入らなければ、別の置き方と通り道を試す。

use super::input::Graph;
use super::place::{place, Placement};
use super::ports::{self, Ports};
use super::route::{Route, Router, Taste};
use super::{assemble, Arrangement, Layout, LayoutError, LayoutOptions, Size};

/// つなぎ口が詰まったときの、通り道の決め直しの回数。
const RETRIES: usize = 6;
/// 通り道を 1 本ずつ総当たりで試す図の大きさ。これより大きい図は、分ければここまで小さくできる。
const FEW_LINES: usize = 4;
const FEW_NODES: usize = 8;

pub(super) fn arrange(g: &Graph, options: &LayoutOptions) -> Result<Layout, LayoutError> {
    let placement = place(g, options.arrangement, None);
    let mut router = Router::new(g, &placement, options.arrangement);
    let (routes, ports) = roomy(g, &placement, &mut router, RETRIES);
    let first = assemble::assemble(g, &placement, &routes, &ports, options.max);
    let Err(error @ LayoutError::TooLarge { .. }) = first else {
        return first;
    };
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
            for unit in [0.4, 2.5] {
                let placement = place(g, options.arrangement, Some(unit));
                let mut router = Router::new(g, &placement, options.arrangement);
                roomy(g, &placement, &mut router, RETRIES);
                fitting.vary(&placement, &mut router);
                fitting.search(&placement, &mut router);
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
        match assemble::assemble(self.g, p, routes, ports, max) {
            Ok(layout) => {
                if self.best.as_ref().is_none_or(|b| crowded < b.crowded.len()) {
                    self.best = Some(layout);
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

    /// 線を 1 本ずつ、全部の通り道の候補に替えてみて、はみ出しの減るものを選ぶ。
    fn search(&mut self, p: &Placement, router: &mut Router<'_>) {
        if self.done() {
            return;
        }
        router.restart(Taste::USUAL);
        let mut routes = router.solve();
        let mut least = self.weigh(p, &routes, &ports::assign(self.g, p, &routes));
        for _ in 0..2 {
            for l in 0..routes.len() {
                for route in router.choices(l) {
                    let old = std::mem::replace(&mut routes[l], route);
                    let ports = ports::assign(self.g, p, &routes);
                    let now = self.weigh(p, &routes, &ports);
                    if now < least {
                        least = now;
                    } else {
                        routes[l] = old;
                    }
                    if self.done() {
                        return;
                    }
                }
            }
        }
    }
}

/// 版面の上限からはみ出す割合。
fn excess(needed: Size, max: Size) -> f64 {
    (needed.width / max.width - 1.0).max(0.0) + (needed.height / max.height - 1.0).max(0.0)
}
