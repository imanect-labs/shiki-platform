//! 用紙・行送りの読み取り（トラックJTD・JTD.4）。
//!
//! # どこに何があるか（実物の印刷結果との突き合わせで確かめたもの）
//!
//! - **用紙と向き**: `/DocumentViewStyles` に用紙名が Shift_JIS で入っている
//!   （`A4 単票・縦方向` / `A4 単票・横方向`）。寸法の数値も近くにあるが、向きに関わらず
//!   縦置きの値なので、向きは名前の「横方向」で決める。
//! - **行送りと基本の文字サイズ**: `/PageMark` の先頭の行（84 バイト）。0.01mm 単位で、
//!   ワード 19 が文字サイズ、ワード 21 が行送り（＝文字サイズ＋行間）。
//!   ワード 4〜5 / 6〜7（u32）の区間は、実物 9 件中 5 件で 1 ページ目の行数と一致した
//!   （残りは過大）。上下の余白を詰める方向にしか使わないので、過大でもページは増えない。
//!
//! 行ごとの行間の指定（行ヘッダのタグ `0x0020`）はまだ読めない。表の行だけ行送りを
//! 半分にした様式では、Word 側の表が原本より縦に伸びる（既知の制約）。
//!
//! 余白（`/PageLayoutStyle`）は複数の書式の定義が並んでおり、どれが使われているかが
//! まだ分からないので読まない。左右の余白は表の幅から、上下の余白は 1 ページ目の行数が
//! 収まるように決める（`ooxml/document.rs`）。
//!
//! # 入力は敵対的
//!
//! 読めない・値が範囲外なら既定値（A4 縦）に落とす。変換自体は失敗させない。

use rjtd_core::container::read_cfb_stream;

use crate::model::PageSetup;
use crate::JtdStream;

const PAGE_MARK: &str = "/PageMark";
const VIEW_STYLES: &str = "/DocumentViewStyles";
/// 読みに行くストリームの大きさの上限。実物は数 KB。
const MAX_STREAM_BYTES: u64 = 1 << 20;
/// `PageMark` のヘッダ（件数・ストライド・最終番号の u32 × 3）。
const PAGE_MARK_HEADER: usize = 12;
/// `PageMark` の 1 行のバイト数。
const PAGE_MARK_ROW: usize = 84;
/// 用紙名を探す範囲（`DocumentViewStyles` の先頭）。
const VIEW_STYLES_SCAN: usize = 512;
/// 文字サイズ・行送りとして受け付ける範囲（0.01mm）。1mm〜30mm。
const LENGTH_RANGE: std::ops::RangeInclusive<u32> = 100..=3000;
/// 1 ページの行数として受け付ける範囲。
const LINES_RANGE: std::ops::RangeInclusive<u32> = 1..=400;

/// Shift_JIS の「横方向」。
const LANDSCAPE: &[u8] = &[0x89, 0xa1, 0x95, 0xfb, 0x8c, 0xfc];

/// 用紙名と縦置きの寸法（0.01mm）。
const PAPERS: [(&[u8], u32, u32); 6] = [
    (b"A3 ", 29_700, 42_000),
    (b"A4 ", 21_000, 29_700),
    (b"A5 ", 14_800, 21_000),
    (b"B4 ", 25_700, 36_400),
    (b"B5 ", 18_200, 25_700),
    (b"B6 ", 12_800, 18_200),
];

/// CFB から用紙・行送りを読む。読めないものは既定値のまま。
pub(crate) fn read_page_setup(bytes: &[u8], streams: &[JtdStream]) -> PageSetup {
    let mut page = PageSetup::default();
    if let Some(view) = read_small_stream(bytes, streams, VIEW_STYLES) {
        apply_view_styles(&mut page, &view);
    }
    if let Some(mark) = read_small_stream(bytes, streams, PAGE_MARK) {
        apply_page_mark(&mut page, &mark);
    }
    page
}

/// 小さいストリームだけを読む（大きいもの・読めないものは `None`）。
fn read_small_stream(bytes: &[u8], streams: &[JtdStream], path: &str) -> Option<Vec<u8>> {
    let stream = streams.iter().find(|stream| stream.path() == path)?;
    if stream.size() > MAX_STREAM_BYTES {
        return None;
    }
    // 上流のパニックはここで止める（用紙が読めないだけで変換は続ける）。
    let read = std::panic::catch_unwind(|| read_cfb_stream(bytes, path)).ok()?;
    match read {
        Ok(data) => Some(data),
        Err(error) => {
            tracing::debug!(%error, path, "jtd: 用紙情報のストリームが読めません");
            None
        }
    }
}

/// 用紙名から寸法と向きを決める。
fn apply_view_styles(page: &mut PageSetup, view: &[u8]) {
    let head = &view[..view.len().min(VIEW_STYLES_SCAN)];
    let Some((width, height)) = PAPERS
        .iter()
        .find(|(name, _, _)| contains(head, name))
        .map(|(_, width, height)| (*width, *height))
    else {
        return;
    };
    if contains(head, LANDSCAPE) {
        page.width = height;
        page.height = width;
    } else {
        page.width = width;
        page.height = height;
    }
}

/// `PageMark` の先頭行から文字サイズ・行送り・1 ページ目の行数（の目安）を読む。
fn apply_page_mark(page: &mut PageSetup, mark: &[u8]) {
    let Some(row) = mark.get(PAGE_MARK_HEADER..PAGE_MARK_HEADER + PAGE_MARK_ROW) else {
        return;
    };
    let word = |index: usize| u32::from(u16::from_be_bytes([row[index * 2], row[index * 2 + 1]]));
    let long = |index: usize| (word(index) << 16) | word(index + 1);
    // 先頭行は番号 0。違えば形が想定外なので何も読まない。
    if long(0) != 0 {
        return;
    }
    let (font, pitch) = (word(19), word(21));
    if LENGTH_RANGE.contains(&font) && LENGTH_RANGE.contains(&pitch) && font <= pitch {
        page.font_size = font;
        page.line_pitch = pitch;
    }
    let (first, last) = (long(4), long(6));
    if let Some(lines) = last.checked_sub(first).and_then(|span| span.checked_add(1)) {
        if LINES_RANGE.contains(&lines) {
            page.lines_per_page = Some(lines);
        }
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::{apply_page_mark, apply_view_styles};
    use crate::model::PageSetup;

    fn view(name: &[u8]) -> Vec<u8> {
        let mut bytes = vec![
            0x00, 0x01, 0x00, 0x02, 0x10, 0, 0, 0, 0x03, 0x4c, 0x10, 1, 1,
        ];
        bytes.extend_from_slice(&[1, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 0, 0]);
        bytes.extend_from_slice(name);
        bytes.push(0);
        bytes
    }

    #[test]
    fn reads_paper_and_orientation_from_the_view_style_name() {
        // 「A4 単票・縦方向」/「A4 単票・横方向」（Shift_JIS）。
        let portrait = b"A4 \x92\x50\x95\x5b\x81\x45\x8f\x63\x95\xfb\x8c\xfc";
        let landscape = b"A4 \x92\x50\x95\x5b\x81\x45\x89\xa1\x95\xfb\x8c\xfc";

        let mut page = PageSetup::default();
        apply_view_styles(&mut page, &view(portrait));
        assert_eq!((page.width, page.height), (21_000, 29_700));

        apply_view_styles(&mut page, &view(landscape));
        assert_eq!((page.width, page.height), (29_700, 21_000));

        let mut page = PageSetup::default();
        apply_view_styles(&mut page, &view(b"B5 \x89\xa1\x95\xfb\x8c\xfc"));
        assert_eq!((page.width, page.height), (25_700, 18_200));
    }

    #[test]
    fn unknown_paper_keeps_the_default() {
        let mut page = PageSetup::default();
        apply_view_styles(&mut page, &view(b"Letter"));
        assert_eq!(page, PageSetup::default());
    }

    fn page_mark(words: &[u16]) -> Vec<u8> {
        let mut bytes = vec![0, 0, 0, 4, 0, 0, 0, 16, 0, 0, 0, 3];
        let mut row = [0u16; 42];
        row[..words.len()].copy_from_slice(words);
        bytes.extend(row.iter().flat_map(|word| word.to_be_bytes()));
        bytes
    }

    #[test]
    fn reads_font_size_pitch_and_lines_from_the_first_page_mark_row() {
        let mut words = vec![0u16; 22];
        words[2] = 1; // flags
        words[7] = 0x3d; // 最終行 61
        words[10] = 0x0172;
        words[19] = 0x0172; // 3.70mm = 10.5pt
        words[20] = 0x00ff;
        words[21] = 0x019e; // 行送り 4.14mm
        let mut page = PageSetup::default();
        apply_page_mark(&mut page, &page_mark(&words));

        assert_eq!(page.font_size, 370);
        assert_eq!(page.line_pitch, 414);
        assert_eq!(page.lines_per_page, Some(62));
    }

    #[test]
    fn rejects_out_of_range_or_misplaced_rows() {
        let mut page = PageSetup::default();
        apply_page_mark(&mut page, &page_mark(&[0, 1]));
        assert_eq!(
            page,
            PageSetup::default(),
            "先頭行の番号が 0 でなければ読まない"
        );

        let mut words = vec![0u16; 22];
        words[19] = 0x0172;
        words[21] = 0x0100; // 行送りが文字サイズより小さい
        words[6] = 0xffff; // 行数が上限超え
        apply_page_mark(&mut page, &page_mark(&words));
        assert_eq!(page, PageSetup::default());

        apply_page_mark(&mut page, &[0; 20]);
        assert_eq!(page, PageSetup::default(), "短すぎる入力は読まない");
    }
}
