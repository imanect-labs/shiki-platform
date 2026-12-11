//! トークナイザの単体テスト。
//!
//! 合成した `DocumentText` ストリームでレコード構造を突く。実物に対する検証は
//! `tests/fidelity_it.rs` のゴールデン比較が担う。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::parse_document;
use crate::model::Block;

/// ユニット列を `DocumentText` のバイト列（マジック付き）にする。
fn stream(units: &[u16]) -> Vec<u8> {
    let mut bytes = b"SsmgV.01".to_vec();
    for unit in units {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    bytes
}

/// ヘッダ 6 ワード（内容は本文に影響しない）。
fn header() -> Vec<u16> {
    vec![0x0000, 0x0003, 0x0000, 0x0100, 0x0000, 0x011c]
}

/// `class` の段落レコードを `payload` 付きで組む。
fn record(class: u16, payload: &[u16]) -> Vec<u16> {
    let len = (payload.len() + super::MIN_RECORD_WORDS) as u16;
    let mut out = vec![0x001c, class, len];
    out.extend_from_slice(payload);
    out.extend_from_slice(&[len, 0x0000, class, 0x001f]);
    out
}

/// 文字列を UTF-16BE のユニット列にする。
fn text(value: &str) -> Vec<u16> {
    value.encode_utf16().collect()
}

fn paragraphs(raw: &[u8]) -> Vec<String> {
    parse_document(raw)
        .blocks()
        .iter()
        .filter_map(|block| match block {
            Block::Paragraph(paragraph) => Some(paragraph.text()),
            _ => None,
        })
        .collect()
}

#[test]
fn reads_text_before_the_first_record() {
    // 上流はここを落とす。`f1.jtd` の 1 行目「様式第１（第７条関係）」がこの位置にある。
    let mut units = header();
    units.extend(text("様式第１（第７条関係）"));
    units.push(0x000a);
    units.extend(record(
        0x0010,
        &[0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000],
    ));
    units.extend(text("本文"));

    assert_eq!(
        paragraphs(&stream(&units)),
        vec!["様式第１（第７条関係）", "本文"]
    );
}

#[test]
fn paragraph_record_starts_a_new_paragraph() {
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("いち"));
    units.push(0x000a);
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("に"));

    assert_eq!(paragraphs(&stream(&units)), vec!["いち", "に"]);
}

#[test]
fn non_paragraph_records_do_not_split_paragraphs() {
    // 0x0000（インライン文脈）と 0x0030（表セルヘッダ）は段落を割らない。
    // 表としての再構成は JTD.3 の範囲で、ここでは構造として消費するだけ。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("あ"));
    units.extend(record(0x0030, &[0x0000, 0x0006, 0x0082, 0x00ff, 0x0000]));
    units.extend(text("い"));
    units.extend(record(0x0000, &[0x0000, 0x0007, 0x00dc, 0x020d, 0x0000]));
    units.extend(text("う"));

    assert_eq!(paragraphs(&stream(&units)), vec!["あいう"]);
}

#[test]
fn row_delimiter_breaks_the_line_not_the_cell() {
    // 0x000E は表の**行**区切り（RFC 0003 / 上流 TEXT_ROW_DELIMITER）。セル区切りではない。
    // タブとして出すと行末にゴミが残る（実際 f1 のゴールデンは 688 行中 286 行が
    // タブだけの行になっていた）。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("上の行"));
    units.push(0x000e);
    units.extend(text("下の行"));

    assert_eq!(paragraphs(&stream(&units)), vec!["上の行\n下の行"]);
}

#[test]
fn row_delimiter_at_the_end_of_a_row_leaves_no_trailing_junk() {
    // 実データでは 0x000E の直後は必ず行ヘッダ（0x001C class=0x0010）。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("行"));
    units.push(0x000e);
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("次の行"));

    assert_eq!(paragraphs(&stream(&units)), vec!["行", "次の行"]);
}

#[test]
fn inline_record_needs_the_exact_shape() {
    // `0x001C 0x0001` が 2 ワード並ぶだけで入ると、非テキスト領域の偶然の一致で
    // 本文が消える。標準レコードにはエコー検査があるので、こちらも同じ厳しさで見る
    // ＝形が違えば標準レコードとして扱われ、同じ再同期の規則に乗る。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.extend_from_slice(&[0x001c, 0x0001]); // 形が違う（0x0007 も 0x001D も無い）
    units.extend(text("捨てられる"));
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("再同期後"));

    let joined = paragraphs(&stream(&units)).join("");

    assert!(joined.contains("前"), "手前の本文が残ること");
    assert!(
        joined.contains("再同期後"),
        "次の正しいレコードで再同期すること"
    );
    assert!(
        !joined.contains('\u{1}'),
        "レコードの生ワードが本文へ漏れないこと"
    );
}

#[test]
fn unterminated_inline_display_text_is_bounded() {
    // 閉じ 0x001E を末尾まで探すと、0x001D を敷き詰めた入力で O(n^2) になる
    // （実測 400,000 ユニットで 56 秒）。窓で切って有界にする。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(std::iter::repeat_n(0x001d_u16, 20_000));
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("後"));

    let started = std::time::Instant::now();
    let joined = paragraphs(&stream(&units)).join("");
    let elapsed = started.elapsed();

    assert!(joined.contains("後"), "再同期して本文が読めること");
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "有界な時間で返ること（実測 {elapsed:?}）"
    );
}

#[test]
fn keeps_ideographic_space_padding() {
    // 申請書の記入欄は全角スペースで組まれている。詰めると升目が消える。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("氏　　名　　　　　"));

    assert_eq!(paragraphs(&stream(&units)), vec!["氏　　名　　　　　"]);
}

#[test]
fn joins_surrogate_pairs() {
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("𠮷田と𩸽"));

    assert_eq!(paragraphs(&stream(&units)), vec!["𠮷田と𩸽"]);
}

#[test]
fn drops_lone_surrogates() {
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.push(0xd83d); // 対にならない high surrogate
    units.extend(text("後"));

    assert_eq!(paragraphs(&stream(&units)), vec!["前後"]);
}

#[test]
fn skips_inline_segments() {
    // ルビ・テンプレート差込は本文に混ぜない（取り込みは JTD.5）。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.push(0x001d);
    units.extend(text("ルビ"));
    units.push(0x001e);
    units.extend(text("後"));

    assert_eq!(paragraphs(&stream(&units)), vec!["前後"]);
}

#[test]
fn unterminated_inline_segment_does_not_swallow_the_document_body() {
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.push(0x001d);
    units.extend(text("閉じない"));

    // 閉じが無いので 1 ユニットだけ進む＝以降が本文として読まれる。
    // 大事なのは「全部消えない」こと。
    let result = paragraphs(&stream(&units));
    assert_eq!(result.len(), 1);
    assert!(result[0].starts_with('前'), "先頭の本文が残ること");
}

#[test]
fn resynchronises_after_a_record_with_an_inconsistent_length_echo() {
    // 長さを詐称したレコード。**ここで文書を打ち切らない。**
    // `0x001C` は埋め込みオブジェクト等の非テキスト領域にも偶然現れ、`f1.jtd` では
    // 883 件の表セルレコードのうち 1 件がこの偽陽性だった。打ち切ると本文の後半が消える。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.extend_from_slice(&[
        0x001c, 0x0010, 0x000a, 0, 0, 0, 0xffff, 0x0000, 0x0010, 0x001f,
    ]);
    units.extend(text("後"));

    let joined = paragraphs(&stream(&units)).join("");

    assert!(joined.contains('前'), "壊れたレコードの前が残ること");
    assert!(joined.contains('後'), "壊れたレコードの後も読むこと");
}

#[test]
fn resynchronises_after_a_record_with_an_inconsistent_class_echo() {
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.extend_from_slice(&[
        0x001c, 0x0010, 0x0008, 0x0000, 0x0008, 0x0000, 0x0030, 0x001f,
    ]);
    units.extend(text("後"));

    let joined = paragraphs(&stream(&units)).join("");

    assert!(joined.contains('前') && joined.contains('後'));
}

#[test]
fn record_longer_than_the_stream_does_not_truncate_the_document() {
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.extend_from_slice(&[0x001c, 0x0010, 0xffff]);
    // 壊れたレコードの後は、次の正しいレコードで再同期する（実物もこの形）。
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("後"));

    let joined = paragraphs(&stream(&units)).join("");

    assert!(joined.contains('前') && joined.contains('後'));
}

#[test]
fn record_shorter_than_its_footer_does_not_truncate_the_document() {
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.extend_from_slice(&[0x001c, 0x0010, 0x0003]);
    // 壊れたレコードの後は、次の正しいレコードで再同期する（実物もこの形）。
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("後"));

    let joined = paragraphs(&stream(&units)).join("");

    assert!(joined.contains('前') && joined.contains('後'));
}

#[test]
fn valid_record_payload_never_leaks_into_the_text() {
    // 正しいレコードのペイロードは本文ではない。文字として読めてしまう値を入れて確かめる。
    let mut units = header();
    units.extend(record(0x0010, &[0x6f22, 0x5b57, 0x0000]));
    units.extend(text("本文"));

    assert_eq!(paragraphs(&stream(&units)), vec!["本文"]);
}

#[test]
fn page_break_splits_paragraphs_without_losing_the_text_after_it() {
    // 0x000C は改ページ（RFC 0003）。制御コードとして扱うと直後の本文が落ちる。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前ページ"));
    units.push(0x000c);
    units.extend(text("次ページ"));

    let document = parse_document(&stream(&units));
    assert_eq!(paragraphs(&stream(&units)), vec!["前ページ", "次ページ"]);
    assert!(
        matches!(document.blocks()[1], Block::PageBreak),
        "段落の間に改ページが入る: {:?}",
        document.blocks()
    );
}

#[test]
fn leading_trailing_and_repeated_page_breaks_are_dropped() {
    // 本文ストリームの末尾には 0x000C が並ぶことが多い。白紙のページを付けない。
    let mut units = header();
    units.push(0x000c);
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.extend_from_slice(&[0x000c, 0x000c]);
    units.extend(text("後"));
    units.extend_from_slice(&[0x000c, 0x000c]);

    let blocks = parse_document(&stream(&units)).blocks().to_vec();
    let breaks = blocks
        .iter()
        .filter(|block| matches!(block, Block::PageBreak))
        .count();
    assert_eq!(breaks, 1, "{blocks:?}");
    assert!(!matches!(blocks.last(), Some(Block::PageBreak)));
}

#[test]
fn bare_text_run_marker_reopens_the_text() {
    // レコードのフッタ（0x0005 0x0000 0x0001 0x001F）の形。0x001F を条件付きにすると
    // 直後の本文（f1.jtd では欄見出しの続き）が落ちる。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.extend_from_slice(&[0x0005, 0x0000, 0x0001, 0x001f]);
    units.extend(text("後"));

    assert_eq!(paragraphs(&stream(&units)), vec!["前後"]);
}

#[test]
fn keeps_display_text_of_recognised_inline_segments() {
    // 申請書の欄見出し（「連絡先」等）はこの形で入っている。捨てると本文から消える。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend_from_slice(&[0x001c, 0x0001, 0x0007, 0x0000, 0x0000, 0x0003, 0x001d]);
    units.extend(text("連絡先"));
    units.push(0x001e);

    assert_eq!(paragraphs(&stream(&units)), vec!["連絡先"]);
}

#[test]
fn drops_display_text_of_unrecognised_inline_segments() {
    // セレクタが未知のものはルビ・テンプレート差込。本文には混ぜない。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("本文"));
    units.extend_from_slice(&[0x001c, 0x0001, 0x0007, 0x0000, 0x0000, 0x00ff, 0x001d]);
    units.extend(text("よみがな"));
    units.push(0x001e);

    assert_eq!(paragraphs(&stream(&units)), vec!["本文"]);
}

#[test]
fn strips_only_the_newline_that_precedes_the_next_record() {
    // JTD は「本文…改行、次の段落レコード」という並び。1 つ残ると全段落の末尾に
    // 空行が付くので落とす。**全部落とすと原本にある空行まで消える**ので 1 つだけ。
    let mut only_separator = header();
    only_separator.extend(record(0x0010, &[0x0000]));
    only_separator.extend(text("本文"));
    only_separator.push(0x000a);

    assert_eq!(paragraphs(&stream(&only_separator)), vec!["本文"]);

    let mut with_blank_line = header();
    with_blank_line.extend(record(0x0010, &[0x0000]));
    with_blank_line.extend(text("本文"));
    with_blank_line.push(0x000a);
    with_blank_line.push(0x000a);

    assert_eq!(
        paragraphs(&stream(&with_blank_line)),
        vec!["本文\n"],
        "原本の空行は残すこと"
    );
}

#[test]
fn keeps_line_breaks_inside_a_paragraph() {
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("上"));
    units.push(0x000a);
    units.extend(text("下"));

    assert_eq!(paragraphs(&stream(&units)), vec!["上\n下"]);
}

#[test]
fn handles_raw_text_segment_layout() {
    // セグメント数 0x0001 かつ TextV.01 が続く生テキスト形式は、
    // 名前 4 ワードと長さ 2 ワードを飛ばし、**宣言長で本文を切る**。
    let mut units = vec![0x0000, 0x0003, 0x0000, 0x0100, 0x0000, 0x0001];
    units.extend_from_slice(super::TEXT_SEGMENT_NAME);
    units.extend_from_slice(&[0x0000, 0x0005]); // 宣言長 = 5 ユニット
    units.extend(text("生テキスト"));
    units.extend(text("これはパディング")); // 宣言長の外

    assert_eq!(
        paragraphs(&stream(&units)),
        vec!["生テキスト"],
        "宣言長より後ろは本文に含めないこと"
    );
}

#[test]
fn declared_text_segment_length_ends_the_text_whatever_the_segment_count() {
    // セグメント数が 1 でなくても `TextV.01` の宣言長が本文の終わり。その後ろは別の
    // セグメントで、読むと末尾に文字化けした段落が付く（実物で再現）。宣言長は 32 ビット。
    let body = text("本文");
    let mut units = vec![0x0000, 0x0001, 0x0000, 0x0100, 0x0000, 0x00a8];
    units.extend_from_slice(super::TEXT_SEGMENT_NAME);
    units.extend_from_slice(&[0x0000, body.len() as u16]);
    units.extend(body);
    units.extend(text("後続セグメント"));

    assert_eq!(paragraphs(&stream(&units)), vec!["本文"]);

    // 上位ワードも長さに含める（0x0001_0000 ユニット ＞ ストリーム長なので末尾まで読む）。
    let mut long = vec![0x0000, 0x0001, 0x0000, 0x0100, 0x0000, 0x00a8];
    long.extend_from_slice(super::TEXT_SEGMENT_NAME);
    long.extend_from_slice(&[0x0001, 0x0000]);
    long.extend(text("長い本文"));
    assert_eq!(paragraphs(&stream(&long)), vec!["長い本文"]);
}

#[test]
fn ruled_lines_become_a_table_and_keep_their_text() {
    // 罫線行 3 行（上罫・文字・下罫）と、その後の地の文。
    let rule = [
        0x0000, 0x008f, 0x000b, 20, 0, 0, 0x26, 0, 0x24, 16, 0x22, 0, 0, 0, 0xffff,
    ];
    let wall = [
        0x0000, 0x008f, 0x000b, 20, 0, 0, 0x23, 0, 0, 16, 0x23, 0, 0, 0, 0xffff,
    ];
    let mut units = header();
    units.extend(record(0x0010, &rule));
    units.push(0x000e);
    units.extend(record(0x0010, &wall));
    units.extend(record(0x0030, &[0x0000, 0x0004, 0x0010, 0x0001, 0x0000]));
    units.extend(text("中身"));
    units.push(0x000e);
    units.extend(record(0x0010, &rule));
    units.push(0x000e);
    units.extend(record(0x0010, &[0x0000, 0x0024, 0x0001, 0x0001, 0xffff]));
    units.extend(text("地の文"));

    let document = parse_document(&stream(&units));
    let blocks = document.blocks();
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    let Block::Table(table) = &blocks[0] else {
        panic!("先頭は表: {blocks:?}");
    };
    assert_eq!(table.rows().len(), 6);
    let Block::Paragraph(paragraph) = &blocks[1] else {
        panic!("表の後は段落: {blocks:?}");
    };
    assert_eq!(paragraph.alignment(), crate::model::Alignment::Center);
    assert_eq!(document.plain_text(), "中身\n地の文");
}

#[test]
fn cell_records_outside_ruled_lines_do_not_split_text() {
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.extend(record(0x0030, &[0x0000, 0x0004, 0x0010, 0x0001, 0x0000]));
    units.extend(text("後"));

    assert_eq!(paragraphs(&stream(&units)), vec!["前後"]);
}

#[test]
fn empty_lines_are_kept_for_vertical_spacing() {
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("一"));
    units.push(0x000a);
    units.extend(record(0x0010, &[0x0000]));
    units.push(0x000a);
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("三"));

    assert_eq!(paragraphs(&stream(&units)), vec!["一", "", "三"]);
}

#[test]
fn tab_is_body_text_not_a_control_boundary() {
    // 0x0009 でテキストランを閉じると、タブ以降の本文が次のマーカーまで落ちる。
    let mut units = header();
    units.extend(record(0x0010, &[0x0000]));
    units.extend(text("前"));
    units.push(0x0009);
    units.extend(text("後"));

    assert_eq!(paragraphs(&stream(&units)), vec!["前\t後"]);
}

#[test]
fn empty_and_non_jtd_input_yield_empty_documents() {
    assert!(parse_document(b"").blocks().is_empty());
    assert!(parse_document(b"not a jtd stream").blocks().is_empty());
    assert!(parse_document(b"SsmgV.01").blocks().is_empty());
}
