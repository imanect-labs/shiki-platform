//! 線が多くて追いにくい図を、分けるか絞る。
//!
//! 1 つの箱から放射状に出る線は、本数が多くても追える。追えなくなるのは、いくつもの箱の線が入り組むとき。だから、
//! 線の多い箱を中心に選び、そのまわりの線ごとに 1 枚にする。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::check::CheckedDiagram;
use crate::text::id_order;

/// 分けた図の 1 枚の上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartLimit {
    pub nodes: usize,
    pub edges: usize,
}

/// 1 枚の上限が小さすぎて、箱と線の全部を残せない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitTooSmall {
    /// この図を分けるのに要る、いちばん小さい上限。
    pub least: PartLimit,
}

impl fmt::Display for LimitTooSmall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let PartLimit { nodes, edges } = self.least;
        write!(
            f,
            "分けた図の 1 枚の上限が小さすぎる。箱 {nodes} 個・線 {edges} 本以上にする"
        )
    }
}

impl std::error::Error for LimitTooSmall {}

/// 分けた図の 1 枚。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// 中心の箱の ID（線がいちばん多い箱）。線の無い箱だけの 1 枚では `None`。
    /// [`crate::LayoutOptions::center`] にそのまま渡せる。
    pub center: Option<String>,
    pub diagram: CheckedDiagram,
}

impl CheckedDiagram {
    /// 箱 `id` と、直接つながる箱と、その間の線だけに絞る。つながる箱どうしの線は残さない。
    ///
    /// 線の数は減らさないので、それでも多ければ [`CheckedDiagram::split`] で分ける。図に無い ID なら `None`。残さなかった線があることを見せるのは、呼び出し側の責任。
    pub fn around(&self, id: &str) -> Option<Self> {
        let d = self.diagram();
        d.nodes.iter().find(|n| n.id == id)?;
        let touches = |i: usize| d.edges[i].from == id || d.edges[i].to == id;
        let mut near = BTreeSet::from([id]);
        for (i, e) in d.edges.iter().enumerate() {
            if touches(i) {
                near.extend([e.from.as_str(), e.to.as_str()]);
            }
        }
        Some(self.keep(|n| near.contains(n), touches))
    }

    /// 中心の箱ごとに分ける。どの 1 枚も、箱は `max.nodes` 個、線は `max.edges` 本まで。
    ///
    /// **どの線も、どれか 1 枚にちょうど 1 回出る。** 箱は、つながる線のある枚の全部に出る（同じ ID のまま）。
    /// 1 つの箱の線が 1 枚に入りきらなければ、同じ箱を中心に何枚かに分ける。線の無い箱は、最後にまとめる。
    /// もともと上限以内なら分けない。
    ///
    /// 分け方は ID だけで決まり、箱と線の順番にはよらない。上限が小さすぎて、箱と線の全部を残せないときは断る（別の箱を結ぶ線を描くには、箱 2 個と線 1 本が要る）。
    pub fn split(&self, max: PartLimit) -> Result<Vec<Part>, LimitTooSmall> {
        let (max_nodes, max_edges) = (max.nodes, max.edges);
        let d = self.diagram();
        // 線は ID の順の番号で扱う。
        let mut edges: Vec<_> = d.edges.iter().collect();
        edges.sort_by_key(|e| id_order(&e.id));
        let ends: Vec<[&str; 2]> = edges
            .iter()
            .map(|e| [e.from.as_str(), e.to.as_str()])
            .collect();
        if d.nodes.is_empty() {
            return Ok(Vec::new());
        }
        let least = PartLimit {
            nodes: if ends.iter().any(|[a, b]| a != b) {
                2
            } else {
                1
            },
            edges: usize::from(!ends.is_empty()),
        };
        if max_nodes < least.nodes || max_edges < least.edges {
            return Err(LimitTooSmall { least });
        }
        let mut left: BTreeSet<usize> = (0..ends.len()).collect();
        if ends.len() <= max_edges && d.nodes.len() <= max_nodes {
            return Ok(vec![Part {
                center: hubs(&ends, &left).first().map(|(id, _)| (*id).to_owned()),
                diagram: self.clone(),
            }]);
        }
        let mut parts = Vec::new();
        while !left.is_empty() {
            let mut lines: BTreeSet<usize> = BTreeSet::new();
            let mut nodes: BTreeSet<&str> = BTreeSet::new();
            let mut center = None;
            // 線のいちばん多い箱の線を、入るだけ入れる。そのあと、その枚に出ている箱のうち、残りの線が全部入る
            // ものを、線の多い順に足す。
            loop {
                let mut added = false;
                for (id, more) in hubs(&ends, &left) {
                    if center.is_some() && !nodes.contains(id) {
                        continue;
                    }
                    let mut with = nodes.clone();
                    let mut fit = Vec::new();
                    for &l in &more {
                        let new = BTreeSet::from(ends[l]).difference(&with).count();
                        if lines.len() + fit.len() < max_edges && with.len() + new <= max_nodes {
                            with.extend(ends[l]);
                            fit.push(l);
                        }
                    }
                    if center.is_none() || fit.len() == more.len() {
                        center.get_or_insert(id);
                        nodes = with;
                        for l in fit {
                            left.remove(&l);
                            lines.insert(l);
                        }
                        added = true;
                        break;
                    }
                }
                if !added {
                    break;
                }
            }
            let ids: BTreeSet<&str> = lines.iter().map(|&l| edges[l].id.as_str()).collect();
            parts.push(Part {
                center: center.map(str::to_owned),
                diagram: self.keep(
                    |n| nodes.contains(n),
                    |l| ids.contains(d.edges[l].id.as_str()),
                ),
            });
        }
        let linked: BTreeSet<&str> = ends.iter().flatten().copied().collect();
        let ids = d.nodes.iter().map(|n| n.id.as_str());
        let mut alone: Vec<&str> = ids.filter(|id| !linked.contains(id)).collect();
        alone.sort_by_key(|id| id_order(id));
        for some in alone.chunks(max_nodes) {
            parts.push(Part {
                center: None,
                diagram: self.keep(|n| some.contains(&n), |_| false),
            });
        }
        Ok(parts)
    }
}

/// 残りの線がある箱と、その線。線の多い順で、同じ数なら ID の順。
fn hubs<'d>(ends: &[[&'d str; 2]], left: &BTreeSet<usize>) -> Vec<(&'d str, Vec<usize>)> {
    let mut lines: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for &l in left {
        for id in BTreeSet::from(ends[l]) {
            lines.entry(id).or_default().push(l);
        }
    }
    let mut out: Vec<_> = lines.into_iter().collect();
    out.sort_by_key(|(id, l)| (std::cmp::Reverse(l.len()), id.len(), *id));
    out
}
