//! 向きを選んだときの段（層）の割り当て。片方向の線の始点を、終点より前の段に置く。

use super::input::{Graph, Line};

pub(super) struct Flow {
    /// 箱ごとの段。片方向の線につながらない箱は `None`（どの段に置いてもよい）。
    pub(super) layer: Vec<Option<usize>>,
    /// 向きに逆らう線か（線の順）。
    pub(super) against: Vec<bool>,
}

fn is_flow(l: &Line) -> bool {
    l.one_way && l.ends[0] != l.ends[1]
}

pub(super) fn flow(g: &Graph) -> Flow {
    let n = g.ids.len();
    // 逆らう線が少ない方。同じ数なら、先に書かれた箱から順にたどった方（流れの最初の箱が前に来やすい）。
    let [walked, balanced] = [walk(g), balance(g)].map(|position| against(g, &position));
    let count = |list: &[bool]| list.iter().filter(|&&b| b).count();
    let against = if count(&balanced) < count(&walked) {
        balanced
    } else {
        walked
    };

    let forward: Vec<[usize; 2]> = g
        .lines
        .iter()
        .zip(&against)
        .filter(|(l, &back)| is_flow(l) && !back)
        .map(|(l, _)| l.ends)
        .collect();
    let mut layer = vec![0usize; n];
    // 線を戻した後は `position` の順が成り立たないことがあるので、変わらなくなるまで下げる（最大で箱の数の回数）。
    for _ in 0..n {
        let mut changed = false;
        for &[a, b] in &forward {
            if layer[b] <= layer[a] {
                layer[b] = layer[a] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // 入る線の無い箱は、行き先のすぐ前の段に寄せる。
    for v in 0..n {
        if forward.iter().any(|e| e[1] == v) {
            continue;
        }
        if let Some(next) = forward
            .iter()
            .filter(|e| e[0] == v)
            .map(|e| layer[e[1]])
            .min()
        {
            layer[v] = next - 1;
        }
    }
    let linked = |v: usize| g.lines.iter().any(|l| is_flow(l) && l.ends.contains(&v));
    Flow {
        layer: (0..n).map(|v| linked(v).then(|| layer[v])).collect(),
        against,
    }
}

/// 並びに逆らう線。逆らわせなくても一周しない線は、向きどおりに戻す。残るのは、どれも一周を作る線だけになる。
fn against(g: &Graph, position: &[usize]) -> Vec<bool> {
    let mut against: Vec<bool> = g
        .lines
        .iter()
        .map(|l| is_flow(l) && position[l.ends[0]] > position[l.ends[1]])
        .collect();
    for i in 0..g.lines.len() {
        if against[i] {
            let [a, b] = g.lines[i].ends;
            against[i] = reaches(g, &against, b, a);
        }
    }
    against
}

/// 入る線の無い箱、番号の若い箱の順に、線を深くたどって決めた並び。
fn walk(g: &Graph) -> Vec<usize> {
    let n = g.ids.len();
    let mut next = vec![Vec::new(); n];
    let mut entered = vec![false; n];
    for l in g.lines.iter().filter(|l| is_flow(l)) {
        next[l.ends[0]].push(l.ends[1]);
        entered[l.ends[1]] = true;
    }
    let mut starts: Vec<usize> = (0..n).collect();
    starts.sort_by_key(|&v| (entered[v], v));
    let mut seen = vec![false; n];
    let mut position = vec![0; n];
    let mut left = n;
    for start in starts {
        if std::mem::replace(&mut seen[start], true) {
            continue;
        }
        // （箱, 次に見る線）。たどり終えた箱から、後ろに詰めて並べる。
        let mut path = vec![(start, 0)];
        while let Some((v, i)) = path.pop() {
            if let Some(&w) = next[v].get(i) {
                path.push((v, i + 1));
                if !std::mem::replace(&mut seen[w], true) {
                    path.push((w, 0));
                }
            } else {
                left -= 1;
                position[v] = left;
            }
        }
    }
    position
}

/// 逆らう線が少なくなる並び。出る線しか無い箱を前、入る線しか無い箱を後ろに置き、無ければ「出る線 − 入る線」が
/// 最大の箱を前に置く（Eades・Lin・Smyth の方法）。
fn balance(g: &Graph) -> Vec<usize> {
    let n = g.ids.len();
    let mut left: Vec<usize> = (0..n).collect();
    let mut alive = vec![true; n];
    let (mut head, mut tail) = (Vec::with_capacity(n), Vec::new());
    while !left.is_empty() {
        let degrees = |v: usize| {
            let (mut out, mut into) = (0i32, 0i32);
            for l in g.lines.iter().filter(|l| is_flow(l)) {
                if l.ends[0] == v && alive[l.ends[1]] {
                    out += 1;
                }
                if l.ends[1] == v && alive[l.ends[0]] {
                    into += 1;
                }
            }
            (out, into)
        };
        let all: Vec<(i32, i32)> = left.iter().map(|&v| degrees(v)).collect();
        let source = all.iter().position(|&(_, into)| into == 0);
        let sink = all.iter().position(|&(out, _)| out == 0);
        let next = source.or(sink).unwrap_or_else(|| {
            let mut best = 0;
            for i in 1..all.len() {
                if all[i].0 - all[i].1 > all[best].0 - all[best].1 {
                    best = i;
                }
            }
            best
        });
        let v = left.remove(next);
        alive[v] = false;
        if source.is_none() && sink.is_some() {
            tail.push(v);
        } else {
            head.push(v);
        }
    }
    head.extend(tail.into_iter().rev());
    let mut position = vec![0; n];
    for (p, v) in head.into_iter().enumerate() {
        position[v] = p;
    }
    position
}

/// 向きどおりの線だけをたどって、`from` から `to` に着けるか。
fn reaches(g: &Graph, against: &[bool], from: usize, to: usize) -> bool {
    let mut seen = vec![false; g.ids.len()];
    let mut stack = vec![from];
    while let Some(v) = stack.pop() {
        if v == to {
            return true;
        }
        if std::mem::replace(&mut seen[v], true) {
            continue;
        }
        for (l, &back) in g.lines.iter().zip(against) {
            if is_flow(l) && !back && l.ends[0] == v {
                stack.push(l.ends[1]);
            }
        }
    }
    false
}
