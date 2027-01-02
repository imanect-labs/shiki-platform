//! 大きさの検査と、番号で引ける形への組み替え。

use std::collections::BTreeMap;

use super::{LayoutError, LayoutOptions, Size, SizeTarget, Sizes};
use crate::check::CheckedDiagram;
use crate::model::Direction;
use crate::text::id_order;

pub(super) struct Line {
    pub(super) id: String,
    /// 始点と終点の箱の番号。
    pub(super) ends: [usize; 2],
    pub(super) one_way: bool,
    /// 線の文字の大きさ。文字が空なら `None`。
    pub(super) text: Option<Size>,
}

pub(super) struct Frame {
    pub(super) id: String,
    pub(super) name: Size,
    pub(super) members: Vec<usize>,
}

/// ID の順に番号を振った図。
pub(super) struct Graph {
    pub(super) ids: Vec<String>,
    pub(super) sizes: Vec<Size>,
    pub(super) frame_of: Vec<Option<usize>>,
    pub(super) lines: Vec<Line>,
    /// 箱が属する枠だけ。
    pub(super) frames: Vec<Frame>,
    pub(super) center: Option<usize>,
    pub(super) gap: f64,
}

fn is_length(v: f64) -> bool {
    v.is_finite() && v > 0.0
}

impl Graph {
    pub(super) fn new(
        diagram: &CheckedDiagram,
        sizes: &Sizes,
        options: &LayoutOptions,
    ) -> Result<Self, LayoutError> {
        let max = options.max;
        if ![options.gap, max.width, max.height]
            .into_iter()
            .all(is_length)
        {
            return Err(LayoutError::InvalidOptions);
        }
        if max.width.max(max.height) > options.gap * LayoutOptions::MOST_GAPS {
            return Err(LayoutError::InvalidOptions);
        }
        let size_of = |what: SizeTarget, from: &BTreeMap<String, Size>, id: &str| {
            let id = || id.to_owned();
            let Some(&size) = from.get(&id()) else {
                return Err(LayoutError::MissingSize { what, id: id() });
            };
            let fits = is_length(size.width)
                && is_length(size.height)
                && size.width <= max.width
                && size.height <= max.height;
            // 小さすぎる箱では、つなぎ口の間隔が小数の誤差に埋もれて、1 点に重なり得る。
            let least = options.gap * LayoutOptions::LEAST_GAPS;
            let tiny = what == SizeTarget::Node && size.width.min(size.height) < least;
            if fits && !tiny {
                Ok(size)
            } else {
                Err(LayoutError::InvalidSize {
                    what,
                    id: id(),
                    size,
                })
            }
        };

        let d = diagram.diagram();
        let mut nodes: Vec<_> = d.nodes.iter().collect();
        nodes.sort_by_key(|n| id_order(&n.id));
        let number: BTreeMap<&str, usize> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.as_str(), i))
            .collect();

        let mut groups: Vec<_> = d.groups.iter().collect();
        groups.sort_by_key(|g| id_order(&g.id));
        let mut frames = Vec::new();
        let mut frame_of = vec![None; nodes.len()];
        for g in groups {
            let members: Vec<usize> = (0..nodes.len())
                .filter(|&i| nodes[i].group.as_deref() == Some(g.id.as_str()))
                .collect();
            if members.is_empty() {
                continue;
            }
            for &m in &members {
                frame_of[m] = Some(frames.len());
            }
            frames.push(Frame {
                id: g.id.clone(),
                name: size_of(SizeTarget::GroupName, &sizes.group_names, &g.id)?,
                members,
            });
        }

        let texts = diagram.edge_texts();
        let mut edges: Vec<_> = d.edges.iter().zip(texts).collect();
        edges.sort_by_key(|(e, _)| id_order(&e.id));
        let mut lines = Vec::with_capacity(edges.len());
        for (e, text) in edges {
            // 参照は検査済みなので、落ちる線は無い。
            let (Some(&a), Some(&b)) = (number.get(e.from.as_str()), number.get(e.to.as_str()))
            else {
                continue;
            };
            lines.push(Line {
                id: e.id.clone(),
                ends: [a, b],
                one_way: e.direction == Direction::OneWay,
                text: if text.text.is_empty() {
                    None
                } else {
                    Some(size_of(SizeTarget::EdgeText, &sizes.edge_texts, &e.id)?)
                },
            });
        }

        let center = match &options.center {
            None => None,
            Some(id) => Some(
                *number
                    .get(id.as_str())
                    .ok_or_else(|| LayoutError::UnknownCenter { id: id.clone() })?,
            ),
        };
        Ok(Self {
            sizes: nodes
                .iter()
                .map(|n| size_of(SizeTarget::Node, &sizes.nodes, &n.id))
                .collect::<Result<_, _>>()?,
            ids: nodes.iter().map(|n| n.id.clone()).collect(),
            frame_of,
            lines,
            frames,
            center,
            gap: options.gap,
        })
    }
}
