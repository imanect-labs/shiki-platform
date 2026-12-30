//! 1 本の通路の中で、線ごとの段を決める。

use super::real;

/// 通路の中を走る線の区間。
#[derive(Debug, Clone)]
pub(super) struct Run {
    /// 通路に沿った範囲。
    pub(super) range: (f64, f64),
    /// 両端で通路の外へ出る場所と向き（`true` なら段の番号が大きい側）。
    pub(super) exits: [(f64, bool); 2],
}

/// 区間ごとの段と、段の数。範囲が重なる（`gap` より近い）区間は、必ず別の段になる。
///
/// 並びは、交わる数が減るように、1 つずつ抜いて入れ直して決める。
pub(super) fn assign(runs: &[Run], gap: f64) -> (Vec<usize>, usize) {
    let n = runs.len();
    let mut order: Vec<usize> = (0..n).collect();
    let toward = |i: usize| runs[i].exits.iter().filter(|e| e.1).count();
    order.sort_by_key(|&i| (toward(i), i));

    // `i` を `j` より前の段に置いたときに交わる数。
    let mut cost = vec![0i32; n * n];
    for i in 0..n {
        for j in 0..n {
            if i != j {
                let hits = |r: &Run, e: &(f64, bool), side: bool| {
                    e.1 == side && r.range.0 < e.0 && e.0 < r.range.1
                };
                let a = runs[j].exits.iter().filter(|e| hits(&runs[i], e, false));
                let b = runs[i].exits.iter().filter(|e| hits(&runs[j], e, true));
                cost[i * n + j] = a.count() as i32 + b.count() as i32;
            }
        }
    }
    for _ in 0..6 {
        let mut better = false;
        for v in 0..n {
            let Some(from) = order.iter().position(|&u| u == v) else {
                continue;
            };
            // 前へ・後ろへ 1 つずつ動かしたときの、交わる数の増減。
            let (mut best, mut to) = (0, from);
            for ahead in [true, false] {
                let mut change = 0;
                let mut at = from;
                loop {
                    let next = if ahead {
                        at.checked_sub(1)
                    } else {
                        Some(at + 1).filter(|&k| k < n)
                    };
                    let Some(next) = next else { break };
                    let u = order[next];
                    let swap = cost[v * n + u] - cost[u * n + v];
                    change += if ahead { swap } else { -swap };
                    at = next;
                    if change < best {
                        (best, to) = (change, at);
                    }
                }
            }
            if to != from {
                order.remove(from);
                order.insert(to, v);
                better = true;
            }
        }
        if !better {
            break;
        }
    }

    let mut track = vec![0usize; n];
    let mut count = 0;
    for (k, &i) in order.iter().enumerate() {
        let near = |j: usize| {
            let (a, b) = (runs[i].range, runs[j].range);
            a.0 < b.1 + gap && b.0 < a.1 + gap
        };
        let above = order[..k]
            .iter()
            .filter(|&&j| near(j))
            .map(|&j| track[j] + 1);
        track[i] = above.max().unwrap_or(0);
        count = count.max(track[i] + 1);
    }
    (track, count)
}

/// 段 `track` の、段の並びの始まりからの距離。
pub(super) fn offset(track: usize, gap: f64) -> f64 {
    real(track + 1) * gap
}
