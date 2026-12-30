//! 線が多くて追いにくい図を、分けるか絞る。
//!
//! 1 つの箱から放射状に出る線は、本数が多くても追える。追えなくなるのは、いくつもの箱の線が入り組むとき。だから、
//! 線の多い箱を中心に選び、そのまわりの線ごとに 1 枚にする。

use std::collections::{BTreeMap, BTreeSet};

use crate::check::CheckedDiagram;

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
    /// 図に無い ID なら `None`。残さなかった線があることを見せるのは、呼び出し側の責任。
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

    /// 中心の箱ごとに分ける。1 枚の線は `max_edges` 本まで。
    ///
    /// **どの線も、どれか 1 枚にちょうど 1 回出る。** 箱は、つながる線のある枚の全部に出る（同じ ID のまま）。
    /// 線の無い箱は、最後の 1 枚にまとめる。もともと `max_edges` 本以内なら分けない。
    ///
    /// 1 つの箱の線だけで `max_edges` 本を超えるときは、その箱の 1 枚だけは超えてもよい（放射状なら追えるため）。
    pub fn split(&self, max_edges: usize) -> Vec<Part> {
        let d = self.diagram();
        let ends: Vec<[&str; 2]> = d
            .edges
            .iter()
            .map(|e| [e.from.as_str(), e.to.as_str()])
            .collect();
        if d.nodes.is_empty() {
            return Vec::new();
        }
        let mut left: BTreeSet<usize> = (0..ends.len()).collect();
        if ends.len() <= max_edges {
            let hub = next_hub(&ends, &left, &BTreeSet::new(), 0);
            return vec![Part {
                center: hub.map(|(id, _)| id.to_owned()),
                diagram: self.clone(),
            }];
        }
        let mut parts = Vec::new();
        while !left.is_empty() {
            let mut lines: BTreeSet<usize> = BTreeSet::new();
            let mut nodes: BTreeSet<&str> = BTreeSet::new();
            let mut center = None;
            // 線の多い箱から 1 枚に入れ、入るうちは、その枚に出ている箱の線を足す。
            while let Some((id, more)) =
                next_hub(&ends, &left, &nodes, max_edges.saturating_sub(lines.len()))
            {
                center.get_or_insert(id);
                for l in more {
                    left.remove(&l);
                    lines.insert(l);
                    nodes.extend(ends[l]);
                }
            }
            parts.push(Part {
                center: center.map(str::to_owned),
                diagram: self.keep(|n| nodes.contains(n), |l| lines.contains(&l)),
            });
        }
        let linked: BTreeSet<&str> = ends.iter().flatten().copied().collect();
        let alone = |n: &str| !linked.contains(n);
        if d.nodes.iter().any(|n| alone(&n.id)) {
            parts.push(Part {
                center: None,
                diagram: self.keep(alone, |_| false),
            });
        }
        parts
    }
}

/// 次に入れる箱と、その残りの線。`nodes`（その枚に出ている箱）が空なら、線のいちばん多い箱を選ぶ。
fn next_hub<'d>(
    ends: &[[&'d str; 2]],
    left: &BTreeSet<usize>,
    nodes: &BTreeSet<&'d str>,
    room: usize,
) -> Option<(&'d str, Vec<usize>)> {
    let mut lines: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for &l in left {
        for id in BTreeSet::from(ends[l]) {
            lines.entry(id).or_default().push(l);
        }
    }
    let first = nodes.is_empty();
    lines
        .into_iter()
        .filter(|(id, l)| first || (l.len() <= room && nodes.contains(id)))
        // 同じ数なら、ID が先の箱。
        .max_by(|(a, x), (b, y)| {
            let order = |id: &str| std::cmp::Reverse((id.len(), id.to_owned()));
            x.len().cmp(&y.len()).then_with(|| order(a).cmp(&order(b)))
        })
}
