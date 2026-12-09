//! 罫線表の組み立ての単体テスト（合成した罫線行で突く）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{build, merge_close, snap, CellText, RuledLine};
use crate::model::{Alignment, Table, VerticalAlign, VerticalMerge};
use crate::parse::ruling::Ruling;

/// 縦罫 `verticals`・横罫 `horizontals` の罫線行。
fn line(total: u32, verticals: &[u32], horizontals: &[(u32, u32)]) -> RuledLine {
    RuledLine {
        ruling: Ruling {
            total,
            verticals: verticals.to_vec(),
            horizontals: horizontals.to_vec(),
        },
        cells: Vec::new(),
    }
}

fn with_text(mut line: RuledLine, cells: &[(u32, u32, &str)]) -> RuledLine {
    line.cells = cells
        .iter()
        .map(|(left, right, text)| CellText {
            left: *left,
            right: *right,
            alignment: Alignment::Left,
            text: (*text).to_string(),
        })
        .collect();
    line
}

/// 「┌─┬─┐ / │A│B│ / └─┴─┘」の 3 行。
fn two_by_one() -> Vec<RuledLine> {
    vec![
        line(40, &[0, 20, 38], &[(0, 20), (20, 38)]),
        with_text(
            line(40, &[0, 20, 38], &[]),
            &[(4, 18, "左"), (24, 36, "右")],
        ),
        line(40, &[0, 20, 38], &[(0, 20), (20, 38)]),
    ]
}

fn texts(table: &Table) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    for (row, cells) in table.rows().iter().enumerate() {
        let mut column = 0;
        for cell in cells.cells() {
            for paragraph in cell.paragraphs() {
                if !paragraph.text().is_empty() {
                    out.push((row, column, paragraph.text()));
                }
            }
            column += cell.span() as usize;
        }
    }
    out
}

#[test]
fn boxes_become_vertically_merged_cells_on_half_rows() {
    let table = build(&two_by_one()).expect("表になる");

    // 列境界: 0, 20, 40（右端の縦罫 38 は全幅 40 に寄せる）。
    assert_eq!(table.columns(), &[20, 20]);
    // 3 行 × 2 半行。
    assert_eq!(table.rows().len(), 6);

    // 文字は罫線の囲みの中（半行 1〜4）に、縦結合の先頭で 1 回だけ入る。
    assert_eq!(
        texts(&table),
        vec![(1, 0, "左".to_string()), (1, 1, "右".to_string())]
    );
    let first = &table.rows()[1].cells()[0];
    assert_eq!(first.merge(), VerticalMerge::Restart);
    // 上下に半行ずつの空きがあるので中央。
    assert_eq!(first.vertical_align(), VerticalAlign::Center);
    let borders = first.borders();
    assert!(borders.top && borders.left && borders.right && !borders.bottom);
    for row in 2..=4 {
        assert_eq!(
            table.rows()[row].cells()[0].merge(),
            VerticalMerge::Continue
        );
    }
    assert!(table.rows()[4].cells()[0].borders().bottom, "下辺の罫線");
}

#[test]
fn corner_verticals_do_not_stick_out_of_the_frame() {
    let table = build(&two_by_one()).expect("表になる");

    // 1 行目の上半分（枠の外）と 3 行目の下半分（枠の外）には縦罫が無い。
    for row in [0, 5] {
        for cell in table.rows()[row].cells() {
            let borders = cell.borders();
            assert!(
                !borders.left && !borders.right,
                "半行 {row} に縦罫が出ている"
            );
        }
    }
}

#[test]
fn rows_with_different_splits_keep_their_own_columns() {
    // 上の囲みは 1 マス、下の囲みは 2 マス（中央の縦罫は 2 つ目の囲みだけ）。
    let lines = vec![
        line(40, &[0, 38], &[(0, 38)]),
        with_text(line(40, &[0, 38], &[]), &[(4, 36, "見出し")]),
        line(40, &[0, 20, 38], &[(0, 38)]),
        with_text(
            line(40, &[0, 20, 38], &[]),
            &[(4, 18, "左"), (24, 36, "右")],
        ),
        line(40, &[0, 20, 38], &[(0, 20), (20, 38)]),
    ];
    let table = build(&lines).expect("表になる");

    let header = &table.rows()[1];
    assert_eq!(header.cells()[0].span(), 2, "見出しは 2 列にまたがる");
    let body = &table.rows()[5];
    assert_eq!(body.cells()[0].span(), 1);
    assert_eq!(body.cells()[1].span(), 1);
    assert_eq!(
        texts(&table),
        vec![
            (1, 0, "見出し".to_string()),
            (5, 0, "左".to_string()),
            (5, 1, "右".to_string())
        ]
    );
}

#[test]
fn rule_on_part_of_a_text_line_splits_only_those_columns() {
    // 2 行目は左の囲みに文字があり、右の囲みには横罫が通る（同じ行に両方）。
    let lines = vec![
        line(40, &[0, 20, 38], &[(0, 38)]),
        with_text(line(40, &[0, 20, 38], &[(20, 38)]), &[(4, 18, "続く")]),
        line(40, &[0, 20, 38], &[(0, 38)]),
    ];
    let table = build(&lines).expect("表になる");

    // 左の囲みは 1 つ（半行 1〜4）、右は横罫で 2 つに割れる。
    let left = &table.rows()[1].cells()[0];
    assert_eq!(left.merge(), VerticalMerge::Restart);
    assert_eq!(texts(&table), vec![(1, 0, "続く".to_string())]);
    let right_lower = &table.rows()[3].cells()[1];
    assert!(right_lower.borders().top, "行の中央の横罫が右の囲みを割る");
    assert_eq!(table.rows()[3].cells()[0].merge(), VerticalMerge::Continue);
}

#[test]
fn text_lines_inside_a_tall_box_become_one_paragraph_each() {
    let lines = vec![
        line(20, &[0, 18], &[(0, 18)]),
        with_text(line(20, &[0, 18], &[]), &[(4, 16, "一")]),
        line(20, &[0, 18], &[]),
        with_text(line(20, &[0, 18], &[]), &[(4, 16, "三")]),
        line(20, &[0, 18], &[(0, 18)]),
    ];
    let table = build(&lines).expect("表になる");
    let cell = &table.rows()[1].cells()[0];
    let paragraphs: Vec<String> = cell
        .paragraphs()
        .iter()
        .map(crate::model::Paragraph::text)
        .collect();

    assert_eq!(
        paragraphs,
        vec!["一", "", "三"],
        "空の行も行送りのために残す"
    );
}

#[test]
fn indent_from_the_rule_is_kept_as_ideographic_spaces() {
    let lines = vec![
        line(40, &[0, 38], &[(0, 38)]),
        with_text(line(40, &[0, 38], &[]), &[(14, 36, "字下げ")]),
        line(40, &[0, 38], &[(0, 38)]),
    ];
    let table = build(&lines).expect("表になる");

    // 罫線 0 ＋ 罫線の幅 2 から 12 単位 ＝ 全角 3 文字。
    assert_eq!(texts(&table)[0].2, "\u{3000}\u{3000}\u{3000}字下げ");
}

#[test]
fn centred_text_is_not_indented() {
    let mut text_line = with_text(line(40, &[0, 38], &[]), &[(14, 36, "中央")]);
    text_line.cells[0].alignment = Alignment::Center;
    let lines = vec![
        line(40, &[0, 38], &[(0, 38)]),
        text_line,
        line(40, &[0, 38], &[(0, 38)]),
    ];
    let table = build(&lines).expect("表になる");
    let paragraph = &table.rows()[1].cells()[0].paragraphs()[0];

    assert_eq!(paragraph.text(), "中央");
    assert_eq!(paragraph.alignment(), Alignment::Center);
}

#[test]
fn plain_text_lists_cells_line_by_line() {
    let table = build(&two_by_one()).expect("表になる");
    let document = crate::model::JtdDocument::new(vec![crate::model::Block::Table(table)]);

    assert_eq!(document.plain_text(), "左\t右");
}

#[test]
fn degenerate_rulings_are_rejected() {
    assert!(build(&[]).is_none());
    assert!(build(&[line(0, &[], &[])]).is_none(), "全幅 0");
}

#[test]
fn column_count_is_capped_for_word() {
    // 列境界 200 本（細工された入力）。Word の上限 63 列に収める。
    let verticals: Vec<u32> = (0..200).map(|index| index * 5).collect();
    let lines = vec![
        line(1000, &verticals, &[(0, 1000)]),
        line(1000, &verticals, &[]),
    ];
    let table = build(&lines).expect("表になる");

    assert!(
        table.columns().len() <= 63,
        "列数 {}",
        table.columns().len()
    );
    assert_eq!(table.width(), 1000, "幅は保つ");
    for row in table.rows() {
        let span: u32 = row.cells().iter().map(crate::model::TableCell::span).sum();
        assert_eq!(
            span as usize,
            table.columns().len(),
            "各行のセルが格子を埋める"
        );
    }
}

#[test]
fn oversized_grids_fall_back() {
    let lines = vec![line(40, &[0, 20, 38], &[]); (1 << 20) + 1];
    assert!(build(&lines).is_none());
}

#[test]
fn merge_close_keeps_both_ends() {
    assert_eq!(merge_close(&[0, 1, 2, 10, 11, 40], 2), vec![0, 10, 40]);
    assert_eq!(
        merge_close(&[0, 39, 40], 2),
        vec![0, 40],
        "末尾は全幅を残す"
    );
    assert_eq!(merge_close(&[], 2), Vec::<u32>::new());
    assert_eq!(merge_close(&[5], 2), vec![5]);
}

#[test]
fn snap_picks_the_nearest_boundary() {
    let xs = [0, 10, 20];
    assert_eq!(snap(&xs, 0), 0);
    assert_eq!(snap(&xs, 4), 0);
    assert_eq!(snap(&xs, 6), 1);
    assert_eq!(snap(&xs, 19), 2);
    assert_eq!(snap(&xs, 99), 2);
}
