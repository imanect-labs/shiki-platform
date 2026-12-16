//! 罫線行の並び → [`Table`]（トラックJTD・JTD.3）。
//!
//! # 一太郎の罫線と Word の表の違い
//!
//! 一太郎の罫線は「表」ではなく、行ごとに引かれた線の集まりである。縦罫は行の高さいっぱい、
//! 横罫は**行の中央**に引かれ、文字は罫線の無い行に普通に置かれる。セルという単位は無い
//! （`0x0030` レコードは文字の置き場所を示すだけ）。
//!
//! そこで、原本の 1 行を上半分・下半分の 2 つの**半行**に分けた格子を作る。横罫は
//! 行 i の中央 ＝ 半行 `2i` と `2i+1` の境に、縦罫は各半行の列境界に来る。罫線で囲まれた
//! 半行の矩形を 1 つのセル（横は `gridSpan`・縦は `vMerge`）にすれば、
//!
//! - 罫線の位置は行送りの 1/2 の精度で原本と一致し、
//! - 文字は 1 行 1 段落・行送り固定で、原本の行の位置にそのまま来る。
//!
//! # 縦罫の上下の端
//!
//! 罫線行（横罫を持つ行）では、縦罫が行の上半分・下半分のどちらに伸びるかを、隣の行に
//! 同じ位置の縦罫があるかで決める（┬ は下だけ、┴ は上だけ、┼ は両方）。横罫の無い行では
//! 縦罫は行の高さいっぱい。
//!
//! # 上限
//!
//! Word の表は 63 列まで。近い列境界を寄せて 63 列に収める。格子が大きすぎる
//! （細工された入力）ときは表にせず `None` を返し、呼び出し側が文字だけを段落で出す。

use std::collections::BTreeMap;

use crate::model::{
    Alignment, Borders, Paragraph, Table, TableCell, TableRow, TextRun, VerticalAlign,
    VerticalMerge,
};
use crate::parse::ruling::Ruling;

/// 同じ罫線とみなす距離（単位）。区間長の足し方（+2 / +1）で 1〜2 単位ずれるため。
const SNAP: u32 = 2;
/// Word の表の列数の上限。
const MAX_COLUMNS: usize = 63;
/// 格子（半行 × 列境界）の上限。これを超える表は作らない。
const MAX_GRID: usize = 1 << 22;
/// 罫線の起点から文字の開始までの余白（単位）。縦罫自体が半角 1 つ分（2 単位）を占める。
const RULE_WIDTH: u32 = 2;

/// 罫線行 1 行分の入力。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RuledLine {
    /// その行の罫線。
    pub ruling: Ruling,
    /// その行に置かれた文字（`0x0030` レコードごと）。
    pub cells: Vec<CellText>,
}

/// `0x0030` レコード 1 件と、その後に続く文字。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CellText {
    /// 文字の左端（単位）。
    pub left: u32,
    /// 文字の右端（単位）。
    pub right: u32,
    /// 行揃え。
    pub alignment: Alignment,
    /// 文字。
    pub text: String,
}

/// 罫線で囲まれた矩形（半行 `r0..=r1` × 列 `a..b`）。
struct Region {
    r0: usize,
    r1: usize,
    a: usize,
    /// 原本の行 → その行にこの矩形へ置かれた文字（左から）。
    texts: BTreeMap<usize, Vec<CellText>>,
}

/// 罫線行の並びから表を組む。表にできなければ `None`。
pub(crate) fn build(lines: &[RuledLine]) -> Option<Table> {
    let total = lines.iter().map(|line| line.ruling.total).max()?;
    if total == 0 {
        return None;
    }
    let xs = column_boundaries(lines, total);
    let columns = xs.len().checked_sub(1).filter(|count| *count > 0)?;
    let half_rows = lines.len().checked_mul(2)?;
    if half_rows.checked_mul(columns + 1)? > MAX_GRID {
        tracing::debug!(
            half_rows,
            columns,
            "jtd: 罫線の格子が大きすぎるので表にしません"
        );
        return None;
    }

    let grid = Grid::new(lines, &xs, total);
    let (regions, layout) = grid.regions();
    let mut regions = regions;
    place_texts(lines, &xs, &grid, &layout, &mut regions);

    let rows = layout
        .iter()
        .enumerate()
        .map(|(row, spans)| {
            let cells = spans
                .iter()
                .map(|&(a, b, id)| grid.cell(row, a, b, &regions[id], &xs))
                .collect();
            TableRow::new(cells)
        })
        .collect();
    let widths = xs.windows(2).map(|pair| pair[1] - pair[0]).collect();
    Some(Table::new(widths, rows))
}

/// 全行の縦罫・横罫の端点から列境界を作る（0 と全幅を含む・昇順）。
fn column_boundaries(lines: &[RuledLine], total: u32) -> Vec<u32> {
    let mut xs = vec![0, total];
    for line in lines {
        xs.extend(line.ruling.verticals.iter().map(|x| (*x).min(total)));
        for (x0, x1) in &line.ruling.horizontals {
            xs.push((*x0).min(total));
            xs.push((*x1).min(total));
        }
    }
    xs.sort_unstable();
    xs.dedup();

    let mut tolerance = SNAP;
    let mut merged = merge_close(&xs, tolerance);
    // 列数の上限に収まるまで寄せる距離を広げる（1 回 O(n)・回数は対数）。
    while merged.len() > MAX_COLUMNS + 1 {
        tolerance = tolerance.saturating_mul(2);
        merged = merge_close(&merged, tolerance);
    }
    merged
}

/// `tolerance` 以内の境界を前のものに寄せる。末尾（全幅）は必ず残す。
fn merge_close(xs: &[u32], tolerance: u32) -> Vec<u32> {
    let Some((&last, rest)) = xs.split_last() else {
        return Vec::new();
    };
    let mut out: Vec<u32> = Vec::with_capacity(xs.len());
    for &x in rest {
        if out.last().is_none_or(|previous| x - previous > tolerance) {
            out.push(x);
        }
    }
    while out
        .last()
        .is_some_and(|previous| last - previous <= tolerance && out.len() > 1)
    {
        out.pop();
    }
    out.push(last);
    out
}

/// 最も近い列境界の番号。
fn snap(xs: &[u32], x: u32) -> usize {
    let after = xs.partition_point(|boundary| *boundary < x);
    match (after.checked_sub(1), xs.get(after)) {
        (Some(before), Some(next)) if x - xs[before] <= next - x => before,
        (Some(before), None) => before,
        _ => after,
    }
}

/// `x` を含む列の番号（境界上は右の列）。
fn column_of(xs: &[u32], x: u32) -> usize {
    let columns = xs.len() - 1;
    xs.partition_point(|boundary| *boundary <= x)
        .saturating_sub(1)
        .min(columns - 1)
}

/// 半行 × 列の罫線の有無。
struct Grid {
    columns: usize,
    half_rows: usize,
    /// `vertical[r][k]`: 半行 r の列境界 k に縦罫があるか（k は 0..=columns）。
    vertical: Vec<Vec<bool>>,
    /// `horizontal[r][c]`: 半行 r の上辺・列 c に横罫があるか（r は 0..=half_rows）。
    horizontal: Vec<Vec<bool>>,
}

impl Grid {
    fn new(lines: &[RuledLine], xs: &[u32], total: u32) -> Self {
        let columns = xs.len() - 1;
        let half_rows = lines.len() * 2;

        let mut verticals = Vec::with_capacity(lines.len());
        let mut covered = Vec::with_capacity(lines.len());
        let mut touched = Vec::with_capacity(lines.len());
        for line in lines {
            let mut at = vec![false; columns + 1];
            for x in &line.ruling.verticals {
                if *x <= total.saturating_add(SNAP) {
                    at[snap(xs, *x)] = true;
                }
            }
            let mut cover = vec![false; columns];
            let mut touch = vec![false; columns + 1];
            for (x0, x1) in &line.ruling.horizontals {
                let (from, to) = (snap(xs, *x0), snap(xs, *x1));
                cover[from..to].iter_mut().for_each(|cell| *cell = true);
                touch[from..=to.max(from)]
                    .iter_mut()
                    .for_each(|cell| *cell = true);
            }
            verticals.push(at);
            covered.push(cover);
            touched.push(touch);
        }

        let mut vertical = vec![vec![false; columns + 1]; half_rows];
        let mut horizontal = vec![vec![false; columns]; half_rows + 1];
        for line in 0..lines.len() {
            for k in 0..=columns {
                if !verticals[line][k] {
                    continue;
                }
                let free = !touched[line][k];
                let above = line > 0 && verticals[line - 1][k];
                let below = verticals.get(line + 1).is_some_and(|next| next[k]);
                vertical[2 * line][k] = free || above;
                vertical[2 * line + 1][k] = free || below;
            }
            horizontal[2 * line + 1].clone_from(&covered[line]);
        }

        Grid {
            columns,
            half_rows,
            vertical,
            horizontal,
        }
    }

    /// 半行 r の横方向の区切り（縦罫のある列境界で割る）。
    fn spans(&self, row: usize) -> Vec<(usize, usize)> {
        let mut spans = Vec::new();
        let mut start = 0;
        for k in 1..self.columns {
            if self.vertical[row][k] {
                spans.push((start, k));
                start = k;
            }
        }
        spans.push((start, self.columns));
        spans
    }

    /// 矩形を縦に伸ばしながら集める。返り値の 2 つ目は半行ごとの `(a, b, 矩形番号)`。
    #[allow(clippy::type_complexity)]
    fn regions(&self) -> (Vec<Region>, Vec<Vec<(usize, usize, usize)>>) {
        let mut regions: Vec<Region> = Vec::new();
        let mut layout: Vec<Vec<(usize, usize, usize)>> = Vec::with_capacity(self.half_rows);
        for row in 0..self.half_rows {
            let mut current = Vec::new();
            for (a, b) in self.spans(row) {
                let ruled_above = self.horizontal[row][a..b].iter().any(|ruled| *ruled);
                let continued = layout.last().and_then(|previous| {
                    previous
                        .iter()
                        .find(|(pa, pb, _)| *pa == a && *pb == b)
                        .map(|(_, _, id)| *id)
                });
                let id = match continued {
                    Some(id) if !ruled_above => {
                        regions[id].r1 = row;
                        id
                    }
                    _ => {
                        regions.push(Region {
                            r0: row,
                            r1: row,
                            a,
                            texts: BTreeMap::new(),
                        });
                        regions.len() - 1
                    }
                };
                current.push((a, b, id));
            }
            layout.push(current);
        }
        (regions, layout)
    }

    /// 1 セルを組む。
    fn cell(&self, row: usize, a: usize, b: usize, region: &Region, xs: &[u32]) -> TableCell {
        // 文字の無い矩形は縦に結合しない。結合は文字を行の位置に置くためだけに要る
        // （半行の高さでは 1 行の文字が収まらない）。不要な結合は Word 上での編集を妨げる。
        let merge = if region.r0 == region.r1 || region.texts.is_empty() {
            VerticalMerge::None
        } else if row == region.r0 {
            VerticalMerge::Restart
        } else {
            VerticalMerge::Continue
        };
        let borders = Borders {
            top: majority(&self.horizontal[row][a..b]),
            bottom: majority(&self.horizontal[row + 1][a..b]),
            left: self.vertical[row][a],
            right: self.vertical[row][b],
        };
        let span = u32::try_from(b - a).unwrap_or(u32::MAX);
        let cell = TableCell::new(span, merge, borders);
        if merge == VerticalMerge::Continue || region.texts.is_empty() {
            return cell.with_content(vec![Paragraph::default()], row / 2, VerticalAlign::Center);
        }
        let (paragraphs, first_line, align) = region_content(region, xs[region.a]);
        cell.with_content(paragraphs, first_line, align)
    }
}

/// 列の半分以上に罫線があれば引く。
fn majority(ruled: &[bool]) -> bool {
    ruled.iter().filter(|value| **value).count() * 2 >= ruled.len() && !ruled.is_empty()
}

/// 各行の文字を、その中心が入る矩形へ置く。
fn place_texts(
    lines: &[RuledLine],
    xs: &[u32],
    grid: &Grid,
    layout: &[Vec<(usize, usize, usize)>],
    regions: &mut [Region],
) {
    let last = *xs.last().unwrap_or(&0);
    for (line, ruled) in lines.iter().enumerate() {
        for cell in &ruled.cells {
            if cell.text.is_empty() {
                continue;
            }
            let center = u32::midpoint(cell.left, cell.right.max(cell.left));
            let column = column_of(xs, center.min(last));
            // 上半分で見つからなければ下半分（横罫で割られた行の文字）。
            let found = [2 * line, 2 * line + 1]
                .into_iter()
                .filter(|row| *row < grid.half_rows)
                .find_map(|row| {
                    layout[row]
                        .iter()
                        .find(|(a, b, _)| *a <= column && column < *b)
                        .map(|(_, _, id)| *id)
                });
            if let Some(id) = found {
                regions[id]
                    .texts
                    .entry(line)
                    .or_default()
                    .push(cell.clone());
            }
        }
    }
}

/// 矩形の中身（原本の 1 行に 1 段落）、先頭段落の行番号、縦位置。
///
/// 矩形が行の途中（横罫の位置）から始まり行の途中で終わるときは、上下に半行ずつの
/// 空きができるので中央揃えで原本の位置に来る。片側だけなら反対側へ寄せる。
fn region_content(region: &Region, left_edge: u32) -> (Vec<Paragraph>, usize, VerticalAlign) {
    let first_full = region.r0.div_ceil(2);
    let last_full = region.r1.div_ceil(2);
    // 完全に含まれる行は first_full..last_full（半開区間）。
    if first_full >= last_full {
        let texts: Vec<&CellText> = region.texts.values().flatten().collect();
        let paragraph = join_texts(&texts, left_edge);
        return (vec![paragraph], region.r0 / 2, VerticalAlign::Center);
    }

    let mut per_line: Vec<Vec<&CellText>> = vec![Vec::new(); last_full - first_full];
    for (line, texts) in &region.texts {
        let index = line.clamp(&first_full, &(last_full - 1)) - first_full;
        per_line[index].extend(texts.iter());
    }
    let paragraphs = per_line
        .iter()
        .map(|texts| join_texts(texts, left_edge))
        .collect();

    let top_half = region.r0 % 2 == 1;
    let bottom_half = region.r1.is_multiple_of(2);
    let align = match (top_half, bottom_half) {
        (true, false) => VerticalAlign::Bottom,
        (false, true) => VerticalAlign::Top,
        _ => VerticalAlign::Center,
    };
    (paragraphs, first_full, align)
}

/// 同じ行・同じ矩形の文字を 1 段落にする。左揃えなら罫線からの字下げを全角空白で再現する。
fn join_texts(texts: &[&CellText], left_edge: u32) -> Paragraph {
    let Some(first) = texts.first() else {
        return Paragraph::default();
    };
    let mut text = String::new();
    if first.alignment == Alignment::Left {
        // 4 単位 ＝ 全角 1 文字。縦罫の幅（2 単位）を除いた残りを字下げにする。
        let indent = first
            .left
            .saturating_sub(left_edge.saturating_add(RULE_WIDTH))
            / 4;
        text.extend(std::iter::repeat_n('\u{3000}', indent.min(64) as usize));
    }
    for (index, cell) in texts.iter().enumerate() {
        if index > 0 {
            text.push('\u{3000}');
        }
        text.push_str(cell.text.trim_end_matches(['\n', '\r']));
    }
    Paragraph::new(vec![TextRun::new(text)]).with_alignment(first.alignment)
}

#[cfg(test)]
mod tests;
