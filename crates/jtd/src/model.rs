//! JTD の中間モデル（トラックJTD）。
//!
//! 上流 `rjtd_core` の `ParsedDocumentText` は「読み順のテキスト」までしか持たず、
//! 表もページも表現できない。ここは**我々が OOXML へ写すために必要な形**を定義する場所で、
//! 後続タスク（表・罫線 → ページ幾何 → 文字書式 → 画像）が素直に伸ばせるよう、
//! 段階ごとに列挙子とフィールドを足していく前提で置いている。
//!
//! 本文・段落（行揃え）・罫線表・改ページ・用紙と行送りまでを持つ。
//! 文字書式と画像は後続タスクで足す。

/// 1 つの JTD 文書。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JtdDocument {
    blocks: Vec<Block>,
    page: PageSetup,
}

impl JtdDocument {
    /// ブロック列から組む（用紙は既定値）。
    pub fn new(blocks: Vec<Block>) -> Self {
        JtdDocument {
            blocks,
            page: PageSetup::default(),
        }
    }

    /// 用紙・行送りを差し替える。
    #[must_use]
    pub(crate) fn with_page(mut self, page: PageSetup) -> Self {
        self.page = page;
        self
    }

    /// 読み順のブロック列。
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// 用紙・行送り。
    pub fn page(&self) -> &PageSetup {
        &self.page
    }

    /// ブロック列を取り出す（断片ごとに読んだ結果をつなぐため）。
    pub(crate) fn into_blocks(self) -> Vec<Block> {
        self.blocks
    }

    /// 読み順のプレーンテキスト（ブロック間は改行 1 つ）。
    ///
    /// 比較・検索用の平坦化であって、レイアウトは表現しない。表は 1 行（Word の行ではなく
    /// 原本の 1 行）ごとに、セルの文字をタブでつないで出す。改ページは何も出さない。
    pub fn plain_text(&self) -> String {
        let mut pieces: Vec<String> = Vec::new();
        for block in &self.blocks {
            match block {
                Block::Paragraph(paragraph) => pieces.push(paragraph.text()),
                Block::Table(table) => pieces.extend(table.text_lines()),
                Block::PageBreak => {}
            }
        }
        // 区切りは「出力が空かどうか」ではなく位置で決める。空段落が先頭にあると
        // 前者では区切りが落ち、段落数と改行数が合わなくなる。
        pieces.join("\n")
    }
}

/// 文書を構成するブロック。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// 段落（原本の 1 行。`0x001C class=0x0010` レコードが始点）。
    Paragraph(Paragraph),
    /// 罫線で囲まれた領域（罫線行が連続する範囲）。
    Table(Table),
    /// 改ページ（`0x000C`）。
    PageBreak,
}

/// 段落の行揃え。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Alignment {
    /// 左揃え（既定）。
    #[default]
    Left,
    /// センタリング。
    Center,
    /// 右寄せ。
    Right,
}

/// 段落。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Paragraph {
    runs: Vec<TextRun>,
    alignment: Alignment,
}

impl Paragraph {
    /// ラン列から組む。
    pub fn new(runs: Vec<TextRun>) -> Self {
        Paragraph {
            runs,
            alignment: Alignment::Left,
        }
    }

    /// 文字列 1 本の段落を組む（テスト・単純な変換用）。
    pub fn from_text(text: impl Into<String>) -> Self {
        Paragraph::new(vec![TextRun::new(text)])
    }

    /// 行揃えを指定する。
    #[must_use]
    pub fn with_alignment(mut self, alignment: Alignment) -> Self {
        self.alignment = alignment;
        self
    }

    /// ラン列。
    pub fn runs(&self) -> &[TextRun] {
        &self.runs
    }

    /// 行揃え。
    pub fn alignment(&self) -> Alignment {
        self.alignment
    }

    /// 段落が文字を 1 つも持たないか。
    ///
    /// 全角スペースだけの行は**空ではない**。申請書の記入欄はそれで組まれているので、
    /// 空白を落とすと升目が消える。
    pub fn is_empty(&self) -> bool {
        self.runs.iter().all(|run| run.text().is_empty())
    }

    /// 段落のテキストを連結する。
    pub fn text(&self) -> String {
        self.runs.iter().map(TextRun::text).collect()
    }
}

/// 連続する 1 続きの文字列。
///
/// 文字書式（フォント・太字・サイズ）は JTD.5 でここに足す。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextRun {
    text: String,
}

impl TextRun {
    /// 文字列からランを作る。
    pub fn new(text: impl Into<String>) -> Self {
        TextRun { text: text.into() }
    }

    /// 文字列。
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// 罫線表。
///
/// **行は原本の 1 行ではなく半行（行送りの 1/2）。** 一太郎の横罫は行の中央に引かれるので、
/// 半行を単位にすると罫線位置と文字位置の両方を原本の格子どおりに置ける
/// （構造の決め方は `table.rs`）。列幅は一太郎の横方向の単位（半角の半分）で持つ。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    columns: Vec<u32>,
    rows: Vec<TableRow>,
}

impl Table {
    /// 列幅と行から組む。
    pub fn new(columns: Vec<u32>, rows: Vec<TableRow>) -> Self {
        Table { columns, rows }
    }

    /// 列幅（一太郎の横方向の単位）。
    pub fn columns(&self) -> &[u32] {
        &self.columns
    }

    /// 半行ごとの行。
    pub fn rows(&self) -> &[TableRow] {
        &self.rows
    }

    /// 表の幅（一太郎の横方向の単位）。
    pub fn width(&self) -> u32 {
        self.columns.iter().sum()
    }

    /// 検索・比較用に、原本の 1 行ごとにセルの文字をタブでつないだ列を返す。
    fn text_lines(&self) -> Vec<String> {
        let mut lines: Vec<Vec<(usize, String)>> = Vec::new();
        for row in &self.rows {
            let mut column = 0;
            for cell in &row.cells {
                if cell.merge != VerticalMerge::Continue {
                    for (offset, paragraph) in cell.paragraphs.iter().enumerate() {
                        let text = paragraph.text();
                        if text.trim().is_empty() {
                            continue;
                        }
                        let line = cell.first_line + offset;
                        if lines.len() <= line {
                            lines.resize_with(line + 1, Vec::new);
                        }
                        lines[line].push((column, text));
                    }
                }
                column += cell.span as usize;
            }
        }
        lines
            .into_iter()
            .filter(|cells| !cells.is_empty())
            .map(|mut cells| {
                cells.sort_by_key(|(column, _)| *column);
                cells
                    .into_iter()
                    .map(|(_, text)| text)
                    .collect::<Vec<_>>()
                    .join("\t")
            })
            .collect()
    }
}

/// 表の 1 行（半行）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableRow {
    cells: Vec<TableCell>,
}

impl TableRow {
    /// セル列から組む。セルの `span` の合計は列数と一致させること。
    pub fn new(cells: Vec<TableCell>) -> Self {
        TableRow { cells }
    }

    /// セル列（左から）。
    pub fn cells(&self) -> &[TableCell] {
        &self.cells
    }
}

/// 縦方向の結合状態（OOXML の `w:vMerge`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VerticalMerge {
    /// 結合しない。
    #[default]
    None,
    /// 結合の先頭。文字はここに入る。
    Restart,
    /// 上のセルとつながる。
    Continue,
}

/// セル内の縦位置。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VerticalAlign {
    /// 上。
    Top,
    /// 中央。
    #[default]
    Center,
    /// 下。
    Bottom,
}

/// セルの四辺に罫線があるか。
///
/// 四辺は OOXML の `w:tcBorders` と 1 対 1 で、独立に有無が決まるので bool を 4 つ持つ。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Borders {
    /// 上辺。
    pub top: bool,
    /// 下辺。
    pub bottom: bool,
    /// 左辺。
    pub left: bool,
    /// 右辺。
    pub right: bool,
}

/// 表のセル。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableCell {
    span: u32,
    merge: VerticalMerge,
    borders: Borders,
    vertical_align: VerticalAlign,
    /// 原本の 1 行に 1 段落。結合の先頭以外は空。
    paragraphs: Vec<Paragraph>,
    /// `paragraphs[0]` が原本の何行目か（表の先頭行を 0 とする）。
    first_line: usize,
}

impl TableCell {
    /// セルを組む。
    pub fn new(span: u32, merge: VerticalMerge, borders: Borders) -> Self {
        TableCell {
            span,
            merge,
            borders,
            vertical_align: VerticalAlign::Center,
            paragraphs: Vec::new(),
            first_line: 0,
        }
    }

    /// 中身（原本の行ごとの段落）と縦位置を与える。
    #[must_use]
    pub(crate) fn with_content(
        mut self,
        paragraphs: Vec<Paragraph>,
        first_line: usize,
        vertical_align: VerticalAlign,
    ) -> Self {
        self.paragraphs = paragraphs;
        self.first_line = first_line;
        self.vertical_align = vertical_align;
        self
    }

    /// 横に結合する列数（1 以上）。
    pub fn span(&self) -> u32 {
        self.span
    }

    /// 縦方向の結合。
    pub fn merge(&self) -> VerticalMerge {
        self.merge
    }

    /// 四辺の罫線。
    pub fn borders(&self) -> Borders {
        self.borders
    }

    /// 縦位置。
    pub fn vertical_align(&self) -> VerticalAlign {
        self.vertical_align
    }

    /// 段落列。
    pub fn paragraphs(&self) -> &[Paragraph] {
        &self.paragraphs
    }
}

/// 用紙と行送り。長さはすべて 0.01mm 単位（一太郎の内部単位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageSetup {
    /// 用紙の幅（向きを反映済み）。
    pub width: u32,
    /// 用紙の高さ（向きを反映済み）。
    pub height: u32,
    /// 行送り（行ピッチ）。
    pub line_pitch: u32,
    /// 基本の文字サイズ。
    pub font_size: u32,
    /// 1 ページ目に入る行数の目安（分かれば）。上下余白をこれが収まるように詰める。
    /// 過大なことがあるので、余白を広げる向きには使わない。
    pub lines_per_page: Option<u32>,
}

impl PageSetup {
    /// A4 縦。
    pub const A4_PORTRAIT: PageSetup = PageSetup {
        width: 21_000,
        height: 29_700,
        // 10.5pt ＝ 3.70mm、行送りはその 1.5 倍強（一太郎の既定に近い値）。
        line_pitch: 600,
        font_size: 370,
        lines_per_page: None,
    };

    /// 一太郎の横方向の単位（半角の半分）の長さ（0.01mm）。
    ///
    /// 罫線の位置は全角の 1/4 刻みで記録されている。実物の印刷結果と突き合わせると、
    /// 1 単位 ≒ 基本文字サイズの 1/4 で、ずれは 1〜数 % に収まる。
    pub fn unit(&self) -> f64 {
        f64::from(self.font_size) / 4.0
    }
}

impl Default for PageSetup {
    fn default() -> Self {
        PageSetup::A4_PORTRAIT
    }
}

#[cfg(test)]
mod tests {
    use super::{Block, JtdDocument, Paragraph, TextRun};

    #[test]
    fn plain_text_joins_paragraphs_with_newlines() {
        let document = JtdDocument::new(vec![
            Block::Paragraph(Paragraph::from_text("一行目")),
            Block::Paragraph(Paragraph::from_text("二行目")),
        ]);

        assert_eq!(document.plain_text(), "一行目\n二行目");
    }

    #[test]
    fn paragraph_concatenates_runs() {
        let paragraph = Paragraph::new(vec![TextRun::new("あ"), TextRun::new("い")]);

        assert_eq!(paragraph.text(), "あい");
        assert!(!paragraph.is_empty());
    }

    #[test]
    fn ideographic_space_is_not_empty() {
        // 申請書の記入欄は全角スペースで組まれている。空扱いにすると升目が消える。
        let paragraph = Paragraph::from_text("　　　");

        assert!(!paragraph.is_empty(), "全角スペースだけの段落は空ではない");
    }

    #[test]
    fn paragraph_without_runs_is_empty() {
        assert!(Paragraph::default().is_empty());
        assert!(Paragraph::from_text("").is_empty());
    }

    #[test]
    fn empty_document_has_empty_text() {
        assert_eq!(JtdDocument::default().plain_text(), "");
        assert!(JtdDocument::default().blocks().is_empty());
    }

    #[test]
    fn empty_leading_paragraph_still_separates() {
        // 区切りを「出力が空か」で決めると、先頭の空段落で区切りが落ちる。
        let document = JtdDocument::new(vec![
            Block::Paragraph(Paragraph::default()),
            Block::Paragraph(Paragraph::from_text("二行目")),
        ]);

        assert_eq!(document.plain_text(), "\n二行目");
    }
}
