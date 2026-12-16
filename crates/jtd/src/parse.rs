//! `DocumentText` のユニット列 → [`JtdDocument`]（トラックJTD）。
//!
//! # レコード構造
//!
//! 本文ストリームは UTF-16BE のテキストと、自己記述型の可変長レコードが交互に並ぶ。
//! 構造は所有フォークに vendor 済みの
//! `vendor/openjtd/openjtd-spec/rfc/0009-document-text-paragraph-record.ja.md` が正本。
//!
//! ```text
//! w0        0x001C  レコードオープナー
//! w1        class   0x0000 / 0x0010 / 0x0020 / 0x0030
//! w2        len     総ワード数（w0 とフッタを含む）
//! w3…               ペイロード（len - 7 ワード）
//! w[len-4]  len エコー
//! w[len-3]  0x0000
//! w[len-2]  class エコー
//! w[len-1]  0x001F  ターミネータ ＝ テキストラン開始
//! ```
//!
//! **`len` と `class` のエコーが整合検査になる。** 長さを詐称した入力はここで弾けるので、
//! 「`0x001F` を探して読み飛ばす」ような当てずっぽうの走査をしないで済む。
//!
//! # 上流と違えている点
//!
//! 上流 `parse_document_text` は「最初の `0x001F` を見るまで本文を読まない」ため、
//! **ヘッダ直後・最初のレコードより前にある本文を落とす**。`f1.jtd` では 1 行目の
//! 「様式第１（第７条関係）」がまるごと消える（厚労省が同じ様式で配布している
//! text 版の 1 行目と一致するので、これは本文である）。ここではヘッダを読み飛ばした
//! 直後から本文として読む。
//!
//! # 行と表
//!
//! `class=0x0010` は**原本の 1 行**の始まりで、ペイロードに行揃えと罫線を持つ
//! （[`ruling`]）。罫線を持つ行が続く範囲は `0x0030`（文字の置き場所 `b0`/`b1`）と
//! 合わせて [`crate::table`] で表に組み直し、`0x000E` は罫線行の終わりを示す。
//! 文字の無い行も行送りのために空段落として残す（原本の縦位置を保つため）。

pub(crate) mod ruling;

use crate::model::{Alignment, Block, JtdDocument, Paragraph, TextRun};
use crate::table::{self, CellText, RuledLine};
use ruling::decode_line_header;

/// `DocumentText` ストリーム先頭のマジック。
const MAGIC: &[u8; 8] = b"SsmgV.01";
/// マジックの後に続くヘッダのワード数（ストリーム先頭から数えて 10 ワード − マジック 4 ワード）。
const HEADER_WORDS_AFTER_MAGIC: usize = 6;
/// 生テキストセグメント形式の名前。
const TEXT_SEGMENT_NAME: &[u16; 4] = &[0x5465, 0x7874, 0x562e, 0x3031]; // "TextV.01"

/// レコードオープナー。
const RECORD_OPEN: u16 = 0x001c;
/// レコードターミネータ。テキストランの開始でもある。
const RECORD_END: u16 = 0x001f;
/// ルビ等のインライン形式の開始（`class=0x0001`・ターミネータが別物）。
const INLINE_OPEN: u16 = 0x001d;
/// インライン形式の終了。
const INLINE_CLOSE: u16 = 0x001e;
/// 表の**行**区切り（RFC 0003 `TABLE_ROW_DELIMITER_CONTROL`・上流 `TEXT_ROW_DELIMITER`）。
///
/// **セル区切りではない。** セルはクラス `0x0030` のレコードが 1 セル 1 件で区切る
/// （RFC 0009）。実データでも `0x000E` の直後は必ず `0x001C class=0x0010` の行ヘッダで、
/// 行の末尾にしか現れない。タブとして出すと行末にゴミが残る。
const ROW_DELIMITER: u16 = 0x000e;
/// 段落内の改行。
const LINE_BREAK: u16 = 0x000a;
/// タブと復帰。制御コードではなく本文の文字として扱う
/// （上流 `is_control_boundary` も `0x09` / `0x0A` / `0x0D` を除外している）。
const TAB: u16 = 0x0009;
const CARRIAGE_RETURN: u16 = 0x000d;
/// 改ページ（RFC 0003: 一太郎の COM エクスポートが `Chr(12)` を改ページ文字に使う）。
///
/// **テキストランを閉じない。** 制御コードとして扱うと、改ページの直後から次の
/// テキストランマーカーまでの本文が落ちる（`f1.jtd` では「作成上の留意事項」から
/// 「５．「２．当該年度の計画経費」について」までの 283 文字。以降は復帰する）。
const PAGE_BREAK: u16 = 0x000c;

/// 行の開始を表すレコードクラス。
const CLASS_PARAGRAPH: u16 = 0x0010;
/// 罫線行の中の文字の置き場所を表すレコードクラス（ペイロード `[0, b0, b1, b2, …]`）。
const CLASS_CELL: u16 = 0x0030;
/// レコードの固定ヘッダ（`0x001C class len`）のワード数。
const RECORD_HEADER_WORDS: usize = 3;
/// レコードのフッタ（len エコー・0・class エコー・`0x001F`）のワード数。
const RECORD_FOOTER_WORDS: usize = 4;
/// 表示テキストとして取り込むインラインセレクタ。
///
/// このセレクタを持つインラインセグメントは本文の一部（申請書の欄見出し「連絡先」
/// 「所属施設」などがこの形で入っている）。認識できないセレクタはルビ・テンプレート
/// 差込なので本文には混ぜない。
const INLINE_TEXT_SELECTORS: [u16; 3] = [0x0001, 0x0003, 0x0013];
/// インラインレコードの固定ヘッダ（`0x001C class=0x0001 len=0x0007 0x0000 0x0000`）。
///
/// **このクラスだけフッタを持たない。** 終端が `0x001D` で、以降 `0x001E` までが表示テキスト。
/// 標準レコードとして読もうとすると整合検査に落ち、そこで本文全体が途切れる
/// （実際 `f1.jtd` は 9,984 文字が 223 文字になっていた）。
const INLINE_HEADER: [u16; 5] = [0x001c, 0x0001, 0x0007, 0x0000, 0x0000];
/// インラインレコードの固定長（`0x001C 0x0001 0x0007 … 0x001D` の 7 ワード・RFC 0009）。
const INLINE_RECORD_WORDS: usize = 7;
/// 表示テキストの最大ユニット数。
///
/// **有界性のために要る。** 閉じ `0x001E` を末尾まで探すと、`0x001D` を敷き詰めた入力で
/// 走査が O(n²) になる（実測 400,000 ユニットで 56 秒・8 MiB なら 1.7 時間）。
/// 上流 `read_skipped_inline_segment` も同じ 256 ユニットで打ち切っている。
const INLINE_MAX_UNITS: usize = 256;

/// フッタの固定ワード（len エコーの次）。
const FOOTER_PAD: u16 = 0x0000;
/// フッタ（len エコー・0x0000・class エコー・0x001F）を含む最小のレコード長。
const MIN_RECORD_WORDS: usize = 7;

/// `DocumentText` の生バイト列を [`JtdDocument`] へ組み上げる。
///
/// マジックが違う場合は空文書を返す（入力の妥当性は呼び出し側の
/// [`crate::JtdFile`] が既に判定している）。
pub(crate) fn parse_document(raw: &[u8]) -> JtdDocument {
    // 埋め込み変種の本文は `SsmgV.01` で始まる断片が `0x0000` 区切りで並んだもので、
    // **単一ストリームではない**。断片ごとにヘッダを飛ばして読まないと、2 本目以降の
    // マジックとヘッダが本文に混ざるか、逆に本文の頭が切れる。
    // 通常の単一ストリームは先頭 1 件だけがヒットするので、同じ経路で扱える。
    let mut blocks = Vec::new();
    for fragment in fragments(raw) {
        let units: Vec<u16> = fragment
            .chunks_exact(2)
            .map(|chunk| u16::from_be_bytes([chunk[0], chunk[1]]))
            .collect();
        let start = text_start(&units);
        let end = text_end(&units, start);
        if start >= end {
            continue;
        }
        blocks.extend(Builder::new().run(&units[..end], start).into_blocks());
    }
    JtdDocument::new(tidy_page_breaks(blocks))
}

/// 改ページを整える: 先頭・末尾・連続するものを落とす。
///
/// 実物では本文ストリームの末尾（本文の後ろのバイナリ領域）に `0x000C` が並ぶことが多く、
/// そのまま出すと白紙のページが付く。
fn tidy_page_breaks(blocks: Vec<Block>) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::with_capacity(blocks.len());
    for block in blocks {
        let is_break = matches!(block, Block::PageBreak);
        if is_break
            && out
                .last()
                .is_none_or(|last| matches!(last, Block::PageBreak))
        {
            continue;
        }
        out.push(block);
    }
    while matches!(out.last(), Some(Block::PageBreak)) {
        out.pop();
    }
    out
}

/// `SsmgV.01` で始まる断片へ切り分ける（マジックの次のバイトから返す）。
fn fragments(raw: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<usize> = Vec::new();
    let mut offset = 0;
    while let Some(found) = raw
        .get(offset..)
        .and_then(|rest| rest.windows(MAGIC.len()).position(|w| w == MAGIC))
    {
        let at = offset + found;
        starts.push(at + MAGIC.len());
        offset = at + MAGIC.len();
    }

    starts
        .iter()
        .enumerate()
        .map(|(index, from)| {
            let to = starts
                .get(index + 1)
                .map_or(raw.len(), |next| next - MAGIC.len());
            &raw[*from..to]
        })
        .collect()
}

/// 本文が始まるユニット位置を返す。
///
/// 通常形式はヘッダ 6 ワードの直後。生テキストセグメント形式（`TextV.01` が続くもの）は
/// さらに名前 4 ワードと長さ 2 ワードを飛ばす。
fn text_start(units: &[u16]) -> usize {
    let after_header = HEADER_WORDS_AFTER_MAGIC;
    let follows_text_segment = units
        .get(after_header..after_header + TEXT_SEGMENT_NAME.len())
        .is_some_and(|name| name == TEXT_SEGMENT_NAME);

    if follows_text_segment {
        after_header + TEXT_SEGMENT_NAME.len() + 2
    } else {
        after_header
    }
}

/// 本文の終端ユニット位置。
///
/// ヘッダの直後に `TextV.01` があれば、その後ろの 32 ビットの宣言長が本文セグメントの長さ。
/// **セグメント数に関わらずここで切る。** 宣言長の後ろには別のセグメント（行の高さの表など）が
/// 続き、本文として読むと末尾に文字化けした段落と白紙のページが付く（実物で 9 件中 3 件）。
/// `TextV.01` が無い形式は宣言長を持たないのでストリーム末尾まで。
fn text_end(units: &[u16], start: usize) -> usize {
    let has_text_segment = units
        .get(HEADER_WORDS_AFTER_MAGIC..HEADER_WORDS_AFTER_MAGIC + TEXT_SEGMENT_NAME.len())
        .is_some_and(|name| name == TEXT_SEGMENT_NAME);
    if !has_text_segment {
        return units.len();
    }
    let high = units.get(start - 2).copied().unwrap_or(0) as usize;
    let low = units.get(start - 1).copied().unwrap_or(0) as usize;
    start.saturating_add((high << 16) | low).min(units.len())
}

/// レコードの読み取り結果。
struct Record {
    class: u16,
    /// レコード全体が占めるワード数。
    words: usize,
}

/// 組み立て途中の 1 行。
#[derive(Default)]
struct OpenLine {
    alignment: Alignment,
    /// 罫線行なら罫線と、確定したセル。
    ruled: Option<RuledLine>,
    /// 現在の文字の置き場所（`0x0030` で開いたもの）。
    cell: Option<CellText>,
    /// 行ヘッダを持たない行（先頭・`0x000E` や改ページの後）。空なら出さない。
    implicit: bool,
}

/// 行の並び（表へまとめる前）。
enum Line {
    Text(Paragraph),
    Ruled(RuledLine),
    PageBreak,
}

/// ユニット列を舐めて行を組み立てる。
struct Builder {
    lines: Vec<Line>,
    line: OpenLine,
    /// 現在の行（またはセル）に積まれた文字。
    current: String,
    /// テキストランの内側にいるか。
    reading_text: bool,
}

impl Builder {
    fn new() -> Self {
        Builder {
            lines: Vec::new(),
            line: OpenLine {
                implicit: true,
                ..OpenLine::default()
            },
            current: String::new(),
            reading_text: false,
        }
    }

    fn run(mut self, units: &[u16], start: usize) -> JtdDocument {
        // ヘッダ直後は本文。上流のように「最初の 0x001F を待つ」ことはしない。
        self.reading_text = true;

        let mut index = start;
        while index < units.len() {
            let unit = units[index];

            if unit == RECORD_OPEN {
                if let Some(open) = inline_record_open(units, index) {
                    index = self.read_inline_record(units, open);
                    continue;
                }
                let Some(record) = read_record(units, index) else {
                    // 自己記述が整合しない。**ここで文書を打ち切らない。**
                    // `0x001C` は埋め込みオブジェクト等の非テキスト領域にも偶然現れ、
                    // `f1.jtd` では 883 件の表セルレコードのうち 1 件がこの偽陽性だった。
                    // 打ち切ると本文の後半 5,000 文字超がまるごと消える。
                    // 制御コードとして 1 ユニットだけ進み、次の正しいレコードで再同期する。
                    self.reading_text = false;
                    index += 1;
                    continue;
                };
                let payload =
                    &units[index + RECORD_HEADER_WORDS..index + record.words - RECORD_FOOTER_WORDS];
                match record.class {
                    CLASS_PARAGRAPH => self.start_line(payload),
                    CLASS_CELL => self.start_cell(payload),
                    _ => {}
                }
                index += record.words;
                // レコードのターミネータ 0x001F がテキストランを開く。
                self.reading_text = true;
                continue;
            }

            if unit == INLINE_OPEN {
                // ルビ・テンプレート差込。表示テキストの取り込みは JTD.5 の範囲。
                index = skip_inline(units, index);
                continue;
            }

            // テキストランマーカーは `reading_text` の状態に関わらず本文を開き直す。
            // レコードのフッタ（`0x0005 0x0000 0x0001 0x001F` 等）がこの形で現れるので、
            // ここを条件付きにすると直後の本文が落ちる。
            if unit == RECORD_END {
                self.reading_text = true;
                index += 1;
                continue;
            }

            if !self.reading_text {
                index += 1;
                continue;
            }

            index += self.push_text(units, index);
        }

        self.finish_line();
        JtdDocument::new(assemble(self.lines))
    }

    /// 行ヘッダ: 前の行を確定し、新しい行を開く。
    fn start_line(&mut self, payload: &[u16]) {
        self.finish_line();
        let header = decode_line_header(payload);
        self.line = OpenLine {
            alignment: header.alignment,
            ruled: header.ruling.map(|ruling| RuledLine {
                ruling,
                cells: Vec::new(),
            }),
            cell: None,
            implicit: false,
        };
    }

    /// 文字の置き場所: 罫線行の中でだけ意味を持つ。
    fn start_cell(&mut self, payload: &[u16]) {
        if self.line.ruled.is_none() {
            return;
        }
        self.close_cell();
        let word = |index: usize| u32::from(payload.get(index).copied().unwrap_or(0));
        let alignment = match word(3) {
            1 => Alignment::Center,
            2 => Alignment::Right,
            _ => Alignment::Left,
        };
        self.line.cell = Some(CellText {
            left: word(1),
            right: word(2),
            alignment,
            text: String::new(),
        });
    }

    /// 積まれた文字を現在のセルへ移す。セルが開く前の文字は左端のセルとして持つ。
    fn close_cell(&mut self) {
        let text = std::mem::take(&mut self.current);
        let Some(ruled) = self.line.ruled.as_mut() else {
            self.current = text;
            return;
        };
        match self.line.cell.take() {
            Some(mut cell) => {
                cell.text = text;
                ruled.cells.push(cell);
            }
            None if !text.is_empty() => ruled.cells.push(CellText {
                text,
                ..CellText::default()
            }),
            None => {}
        }
    }

    /// 開いている行を確定する。
    fn finish_line(&mut self) {
        if self.line.ruled.is_some() {
            self.close_cell();
        }
        let line = std::mem::replace(
            &mut self.line,
            OpenLine {
                implicit: true,
                ..OpenLine::default()
            },
        );
        if let Some(ruled) = line.ruled {
            self.lines.push(Line::Ruled(ruled));
            return;
        }

        // 末尾の改行は **1 つだけ** 落とす。JTD は「本文…改行、次の行レコード」という
        // 並びなので 1 つ残ると全行の末尾に空行が付くが、全部落とすと原本にある
        // 空行まで消えて詰まって見える。行内部の改行は当然残す。
        let text = std::mem::take(&mut self.current);
        let text = text.strip_suffix('\n').unwrap_or(&text);
        if line.implicit && text.is_empty() {
            return;
        }
        self.lines.push(Line::Text(
            Paragraph::new(vec![TextRun::new(text)]).with_alignment(line.alignment),
        ));
    }

    /// 改ページ: 行を割り、改ページを挟んで同じ揃えの行を続ける。
    fn page_break(&mut self) {
        self.finish_line();
        self.lines.push(Line::PageBreak);
    }

    /// 罫線行の終わり（`0x000E`）。罫線行でなければ改行として扱う。
    fn row_delimiter(&mut self) {
        if self.line.ruled.is_some() {
            self.finish_line();
        } else {
            self.current.push('\n');
        }
    }

    /// テキストランの中の 1 文字を処理し、消費したユニット数を返す。
    fn push_text(&mut self, units: &[u16], index: usize) -> usize {
        let unit = units[index];
        match unit {
            // 改行・復帰は行を割るが、本文は続く。
            LINE_BREAK | CARRIAGE_RETURN => {
                self.current.push('\n');
                return 1;
            }
            // 改ページもテキストランを閉じない。閉じると直後の本文が次のマーカーまで落ちる。
            PAGE_BREAK => {
                self.page_break();
                return 1;
            }
            ROW_DELIMITER => {
                self.row_delimiter();
                return 1;
            }
            // タブもテキストランを閉じない。閉じると以降の本文が次のマーカーまで落ちる。
            TAB => {
                self.current.push('\t');
                return 1;
            }
            0x0000..=0x001f => {
                self.reading_text = false;
                return 1;
            }
            _ => {}
        }

        // 上位面の文字はサロゲート対で来る。片方だけを文字にすると
        // 「𠮷田」が「田」になるので、対で組み直す。
        if (0xd800..=0xdbff).contains(&unit) {
            let low = units.get(index + 1).copied().unwrap_or(0);
            if (0xdc00..=0xdfff).contains(&low) {
                let scalar = 0x1_0000 + (u32::from(unit - 0xd800) << 10) + u32::from(low - 0xdc00);
                if let Some(character) = char::from_u32(scalar) {
                    self.current.push(character);
                    return 2;
                }
            }
            // 対になっていない孤立サロゲートは文字にできない。捨てる。
            return 1;
        }

        // 非文字（U+FFFE / U+FFFF）は本文ではない。レコードのパディングに現れる。
        if unit == 0xfffe || unit == 0xffff {
            return 1;
        }

        if let Some(character) = char::from_u32(u32::from(unit)) {
            self.current.push(character);
        }
        1
    }

    /// インラインレコードの表示テキストを処理し、次の位置を返す。
    ///
    /// `open` は終端 `0x001D` の位置。そこから `0x001E` までが表示テキストで、
    /// セレクタが [`INLINE_TEXT_SELECTORS`] のものは本文に取り込み、それ以外
    /// （ルビ・テンプレート差込）は捨てる。
    fn read_inline_record(&mut self, units: &[u16], open: usize) -> usize {
        let Some(close) = find_inline_close(units, open) else {
            // 閉じが無い（＝インラインではなかった）。`0x001D` を制御コードとして
            // 1 ユニットだけ進める。ここで末尾まで走査すると O(n²) になる。
            self.reading_text = false;
            return open + 1;
        };

        if is_display_text(units, open) {
            let mut index = open + 1;
            while index < close {
                index += self.push_text(units, index);
            }
        }
        // 表示テキストの直後はレコードのフッタ。単独の `0x001F` が
        // テキストランを開き直すので、そのまま本文の続きへ戻れる。
        close + 1
    }
}

/// 行の並びをブロックにする。罫線行が続く範囲は表にまとめる。
fn assemble(lines: Vec<Line>) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut ruled: Vec<RuledLine> = Vec::new();
    for line in lines {
        match line {
            Line::Ruled(line) => ruled.push(line),
            Line::Text(paragraph) => {
                flush_table(&mut blocks, &mut ruled);
                blocks.push(Block::Paragraph(paragraph));
            }
            Line::PageBreak => {
                flush_table(&mut blocks, &mut ruled);
                blocks.push(Block::PageBreak);
            }
        }
    }
    flush_table(&mut blocks, &mut ruled);
    blocks
}

/// 溜まった罫線行を表にする。表にできなければ文字だけを段落で残す（本文を落とさない）。
fn flush_table(blocks: &mut Vec<Block>, ruled: &mut Vec<RuledLine>) {
    if ruled.is_empty() {
        return;
    }
    let lines = std::mem::take(ruled);
    if let Some(table) = table::build(&lines) {
        blocks.push(Block::Table(table));
        return;
    }
    for line in lines {
        let text: Vec<&str> = line.cells.iter().map(|cell| cell.text.as_str()).collect();
        blocks.push(Block::Paragraph(Paragraph::from_text(text.join("\t"))));
    }
}

/// `0x001C` から始まるレコードを読む。自己記述が整合しなければ `None`。
fn read_record(units: &[u16], start: usize) -> Option<Record> {
    let class = *units.get(start + 1)?;
    let len = *units.get(start + 2)? as usize;
    if len < MIN_RECORD_WORDS {
        return None;
    }
    let end = start.checked_add(len)?;
    if end > units.len() {
        return None;
    }

    // フッタ: [len エコー][0x0000][class エコー][0x001F]
    if units[end - 4] as usize != len
        || units[end - 3] != FOOTER_PAD
        || units[end - 2] != class
        || units[end - 1] != RECORD_END
    {
        return None;
    }

    Some(Record { class, words: len })
}

/// `0x001C` がインラインレコードの開始なら、その終端 `0x001D` の位置を返す。
///
/// **形が完全に一致するときだけ受ける。** 標準レコードには len/class のエコー検査が
/// あるのに、こちらは `0x001C 0x0001` の 2 ワードが並ぶだけで入っていた。
/// `0x001C` は非テキスト領域にも偶然現れるので、同じ厳しさで見ないと
/// 偽陽性 1 件で本文が丸ごと消える（標準レコード側は再同期できるのに、
/// こちらだけ壊れ方が非対称だった）。
fn inline_record_open(units: &[u16], start: usize) -> Option<usize> {
    let open = start + INLINE_RECORD_WORDS - 1;
    let header = units.get(start..=open)?;
    (header[..INLINE_HEADER.len()] == INLINE_HEADER
        && header[INLINE_RECORD_WORDS - 1] == INLINE_OPEN)
        .then_some(open)
}

/// 表示テキストの閉じ `0x001E` を、`INLINE_MAX_UNITS` の窓の中だけ探す。
fn find_inline_close(units: &[u16], open: usize) -> Option<usize> {
    let end = units.len().min(open + 1 + INLINE_MAX_UNITS);
    units
        .get(open + 1..end)?
        .iter()
        .position(|unit| *unit == INLINE_CLOSE)
        .map(|offset| open + 1 + offset)
}

/// `0x001D` の直前のヘッダを見て、続く表示テキストを本文に取り込むべきか判定する。
fn is_display_text(units: &[u16], open: usize) -> bool {
    let Some(context) = open.checked_sub(6).and_then(|from| units.get(from..open)) else {
        return false;
    };
    context[..INLINE_HEADER.len()] == INLINE_HEADER
        && INLINE_TEXT_SELECTORS.contains(&context[INLINE_HEADER.len()])
}

/// 単独で現れた `0x001D`…`0x001E` を読み飛ばし、次の位置を返す。
///
/// 閉じが窓の中に無ければ 1 ユニットだけ進める。末尾まで探すと、`0x001D` を
/// 敷き詰めた入力で走査が O(n²) になる。
fn skip_inline(units: &[u16], start: usize) -> usize {
    find_inline_close(units, start).map_or(start + 1, |close| close + 1)
}

#[cfg(test)]
mod tests;
