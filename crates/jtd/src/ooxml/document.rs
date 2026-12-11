//! `word/document.xml` の生成。
//!
//! # 原本の格子に合わせる
//!
//! 一太郎の文書は「行送り × 字送り」の格子に乗っている。Word 側では
//!
//! - 段落の行間を**固定値＝原本の行送り**にし（既定値は `styles.xml`）、
//! - 罫線表の行を**行送りの半分の固定高**にする（[`crate::table`] の半行）。
//!
//! これで原本の 1 行が Word の 1 行にそのまま対応し、罫線と文字の縦位置が揃う。
//! 横方向は一太郎の単位（基本文字サイズの 1/4）を twip に直して列幅にする。
//!
//! # 余白
//!
//! 余白の実値はまだ読めない（`page.rs`）。左右は「最も広い罫線行が収まり、中央に来る」
//! ように、上下は「1 ページ目の行数が 1 ページに収まる」ように決める。原本の 1 ページの
//! 様式が Word で 2 ページにこぼれるのが、見た目の崩れとして最も目立つため。

use std::fmt::Write as _;

use crate::model::{
    Alignment, Block, JtdDocument, PageSetup, Paragraph, Table, TableCell, VerticalAlign,
    VerticalMerge,
};

/// 罫線の太さ（1/8pt 単位。4 = 0.5pt ＝ 一太郎の細線の印刷結果とほぼ同じ）。
const RULE_EIGHTHS: u32 = 4;
/// 既定の余白（0.01mm）。
const DEFAULT_MARGIN: u32 = 2_000;
/// 余白の下限（0.01mm）。これ以上は詰めない（プリンタの印字可能範囲）。
const MIN_MARGIN: u32 = 500;
/// 余白の上限（0.01mm）。表が狭い文書で本文の行幅を狭めすぎないため。
const MAX_MARGIN: u32 = 3_000;
/// 行の折り返しを防ぐための左右の遊び（0.01mm）。
const WIDTH_SLACK: u32 = 200;
/// 上下の計算に足す遊び（0.01mm）。
const HEIGHT_SLACK: u32 = 100;

/// 0.01mm → twip（1/1440 インチ）。1mm = 1440 / 25.4 twip。
pub(super) fn twips(hundredths_mm: f64) -> u32 {
    to_u32(hundredths_mm * 72.0 / 127.0)
}

/// 非負に丸めて `u32` へ。範囲外は端に寄せる（NaN は 0）。
#[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
pub(super) fn to_u32(value: f64) -> u32 {
    let value = value.round();
    if value.is_nan() || value <= 0.0 {
        0
    } else if value >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        value as u32
    }
}

/// 版面の寸法（twip）。
struct Geometry {
    page_width: u32,
    page_height: u32,
    margin_left: u32,
    margin_top: u32,
    /// 一太郎の横方向 1 単位の twip。
    unit: f64,
    /// 半行の高さ。
    half_row: u32,
}

impl Geometry {
    fn new(page: &PageSetup, widest_units: u32) -> Self {
        let mut unit = page.unit();
        let mut margin_lr = DEFAULT_MARGIN;
        if widest_units > 0 {
            let needed = f64::from(widest_units) * unit + f64::from(WIDTH_SLACK);
            let room = f64::from(page.width) - needed;
            if room >= f64::from(2 * MIN_MARGIN) {
                margin_lr = to_u32(room / 2.0).clamp(MIN_MARGIN, MAX_MARGIN);
            } else {
                // 用紙に収まらない: 字送りを縮めて収める。
                margin_lr = MIN_MARGIN;
                let available = f64::from(page.width.saturating_sub(2 * MIN_MARGIN + WIDTH_SLACK));
                unit = available / f64::from(widest_units);
            }
        }

        let mut margin_tb = DEFAULT_MARGIN;
        if let Some(lines) = page.lines_per_page {
            let needed = lines
                .saturating_mul(page.line_pitch)
                .saturating_add(HEIGHT_SLACK);
            if needed.saturating_add(2 * DEFAULT_MARGIN) > page.height {
                margin_tb = (page.height.saturating_sub(needed) / 2).max(MIN_MARGIN);
            }
        }

        Geometry {
            page_width: twips(f64::from(page.width)),
            page_height: twips(f64::from(page.height)),
            margin_left: twips(f64::from(margin_lr)),
            margin_top: twips(f64::from(margin_tb)),
            unit: unit * 72.0 / 127.0,
            half_row: twips(f64::from(page.line_pitch)) / 2,
        }
    }
}

/// [`JtdDocument`] を `word/document.xml` の文字列にする。
pub(super) fn render(document: &JtdDocument) -> String {
    let widest = document
        .blocks()
        .iter()
        .filter_map(|block| match block {
            Block::Table(table) => Some(table.width()),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let geometry = Geometry::new(document.page(), widest);

    let mut body = String::new();
    let mut after_table = false;
    for block in document.blocks() {
        match block {
            Block::Paragraph(paragraph) => {
                render_paragraph(&mut body, paragraph);
                after_table = false;
            }
            Block::Table(table) => {
                // 表が続くと Word は 1 つの表につないでしまう。高さを持たない段落で割る。
                if after_table {
                    body.push_str(SPACER);
                }
                render_table(&mut body, table, &geometry);
                after_table = true;
            }
            Block::PageBreak => {
                body.push_str(PAGE_BREAK);
                after_table = false;
            }
        }
    }
    // 本文は段落で終わる必要がある（表で終わると Word が空段落を足して 1 行増える）。
    if after_table || body.is_empty() {
        body.push_str(SPACER);
    }

    let Geometry {
        page_width: width,
        page_height: height,
        margin_left: side,
        margin_top: top,
        ..
    } = geometry;
    let orient = if width > height {
        r#" w:orient="landscape""#
    } else {
        ""
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:body>{body}<w:sectPr>
<w:pgSz w:w="{width}" w:h="{height}"{orient}/>
<w:pgMar w:top="{top}" w:right="{side}" w:bottom="{top}" w:left="{side}" w:header="0" w:footer="0" w:gutter="0"/>
</w:sectPr></w:body>
</w:document>"#
    )
}

/// 高さをほぼ持たない段落（表の区切り・本文の終端）。
const SPACER: &str = r#"<w:p><w:pPr><w:spacing w:line="20" w:lineRule="exact"/><w:rPr><w:sz w:val="2"/></w:rPr></w:pPr></w:p>"#;
/// 改ページ。改ページ後に 1 行分の空きを作らないよう、行の高さをほぼ 0 にする。
const PAGE_BREAK: &str = r#"<w:p><w:pPr><w:spacing w:line="20" w:lineRule="exact"/><w:rPr><w:sz w:val="2"/></w:rPr></w:pPr><w:r><w:rPr><w:sz w:val="2"/></w:rPr><w:br w:type="page"/></w:r></w:p>"#;

/// 段落 1 つを書き出す。
fn render_paragraph(out: &mut String, paragraph: &Paragraph) {
    out.push_str("<w:p>");
    match paragraph.alignment() {
        Alignment::Left => {}
        Alignment::Center => out.push_str(r#"<w:pPr><w:jc w:val="center"/></w:pPr>"#),
        Alignment::Right => out.push_str(r#"<w:pPr><w:jc w:val="right"/></w:pPr>"#),
    }
    for run in paragraph.runs() {
        render_run(out, run.text());
    }
    out.push_str("</w:p>");
}

/// 罫線表を書き出す。
fn render_table(out: &mut String, table: &Table, geometry: &Geometry) {
    // 列境界を累積で丸める（列ごとに丸めると誤差が溜まって右端がずれる）。
    let mut edges = Vec::with_capacity(table.columns().len() + 1);
    let mut position: u32 = 0;
    edges.push(0u32);
    for width in table.columns() {
        position = position.saturating_add(*width);
        edges.push(twips_from_units(position, geometry.unit));
    }
    let widths: Vec<u32> = edges.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let total: u32 = widths.iter().sum();

    let _ = write!(
        out,
        r#"<w:tbl><w:tblPr><w:tblW w:w="{total}" w:type="dxa"/><w:tblInd w:w="0" w:type="dxa"/><w:tblLayout w:type="fixed"/><w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:left w:w="0" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/><w:right w:w="0" w:type="dxa"/></w:tblCellMar></w:tblPr><w:tblGrid>"#
    );
    for width in &widths {
        let _ = write!(out, r#"<w:gridCol w:w="{width}"/>"#);
    }
    out.push_str("</w:tblGrid>");

    let height = geometry.half_row.max(1);
    for row in table.rows() {
        let _ = write!(
            out,
            r#"<w:tr><w:trPr><w:cantSplit/><w:trHeight w:val="{height}" w:hRule="exact"/></w:trPr>"#
        );
        let mut column = 0usize;
        for cell in row.cells() {
            let span = cell.span().max(1) as usize;
            let end = (column + span).min(widths.len());
            let width: u32 = widths
                .get(column..end)
                .map_or(0, |slice| slice.iter().sum());
            render_cell(out, cell, width);
            column = end;
        }
        out.push_str("</w:tr>");
    }
    out.push_str("</w:tbl>");
}

fn twips_from_units(units: u32, unit_twips: f64) -> u32 {
    to_u32(f64::from(units) * unit_twips)
}

/// セル 1 つを書き出す。
fn render_cell(out: &mut String, cell: &TableCell, width: u32) {
    let _ = write!(out, r#"<w:tc><w:tcPr><w:tcW w:w="{width}" w:type="dxa"/>"#);
    if cell.span() > 1 {
        let _ = write!(out, r#"<w:gridSpan w:val="{}"/>"#, cell.span());
    }
    match cell.merge() {
        VerticalMerge::None => {}
        VerticalMerge::Restart => out.push_str(r#"<w:vMerge w:val="restart"/>"#),
        VerticalMerge::Continue => out.push_str("<w:vMerge/>"),
    }
    let borders = cell.borders();
    out.push_str("<w:tcBorders>");
    for (side, on) in [
        ("top", borders.top),
        ("left", borders.left),
        ("bottom", borders.bottom),
        ("right", borders.right),
    ] {
        if on {
            let _ = write!(
                out,
                r#"<w:{side} w:val="single" w:sz="{RULE_EIGHTHS}" w:space="0" w:color="000000"/>"#
            );
        } else {
            let _ = write!(out, r#"<w:{side} w:val="nil"/>"#);
        }
    }
    out.push_str("</w:tcBorders>");
    let align = match cell.vertical_align() {
        VerticalAlign::Top => "top",
        VerticalAlign::Center => "center",
        VerticalAlign::Bottom => "bottom",
    };
    let _ = write!(out, r#"<w:vAlign w:val="{align}"/></w:tcPr>"#);

    // セルは段落を 1 つ以上持たなければならない。
    if cell.paragraphs().is_empty() {
        out.push_str("<w:p/>");
    }
    for paragraph in cell.paragraphs() {
        render_paragraph(out, paragraph);
    }
    out.push_str("</w:tc>");
}

/// ラン 1 つを書き出す。段落内の改行は `<w:br/>` にする。
fn render_run(out: &mut String, text: &str) {
    if text.is_empty() {
        return;
    }
    out.push_str("<w:r>");
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push_str("<w:br/>");
        }
        let line = sanitise(line);
        if line.is_empty() {
            continue;
        }
        // `xml:space="preserve"` は必須。畳まれるのは ASCII の空白で（XML 1.0 の空白は
        // `#x20` / `#x9` / `#xD` / `#xA` だけ）、申請書には ASCII 空白のインデントが実在する。
        let _ = write!(
            out,
            r#"<w:t xml:space="preserve">{}</w:t>"#,
            quick_xml::escape::escape(&line)
        );
    }
    out.push_str("</w:r>");
}

/// XML 1.0 で許されない文字を落とす。
///
/// パーサ側でも制御コードは本文に混ぜないようにしているが、**不正な XML を出せないことは
/// ライタが単独で保証すべき**。モデルに何が入っていても、生成物が開けなくなることはない。
/// 許されるのは `#x9 | #xA | #xD | [#x20-#xD7FF] | [#xE000-#xFFFD] | [#x10000-#x10FFFF]`。
fn sanitise(line: &str) -> String {
    line.chars()
        .filter(|ch| {
            matches!(*ch as u32,
                0x9 | 0xa | 0xd
                | 0x20..=0xd7ff
                | 0xe000..=0xfffd
                | 0x1_0000..=0x10_ffff)
        })
        .collect()
}
