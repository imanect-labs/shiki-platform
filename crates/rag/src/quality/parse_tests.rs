#![allow(clippy::unwrap_used, clippy::expect_used, clippy::float_cmp)]

use super::*;
use uuid::Uuid;

const MAX: usize = 600;

fn chunk(kind: ChunkKind, len: usize, ordinal: i32) -> Chunk {
    Chunk {
        id: Uuid::new_v4(),
        parent_id: None,
        kind,
        ordinal,
        page: None,
        heading_path: vec!["秘密の章".into()],
        content: "あ".repeat(len),
        anchor: None,
        quote_prefix: String::new(),
        quote_suffix: String::new(),
        boxes: Vec::new(),
    }
}

fn leaves(lens: &[usize]) -> Vec<Chunk> {
    lens.iter()
        .enumerate()
        .map(|(i, &l)| chunk(ChunkKind::Leaf, l, i32::try_from(i).unwrap()))
        .collect()
}

/// 何の信号も出ない docling の数値（見出しあり・全ページに文字あり）。
fn healthy() -> ParseQuality {
    ParseQuality {
        parser: ParserKind::Docling,
        page_count: 10,
        pages_with_text: 10,
        heading_count: 3,
        ..ParseQuality::default()
    }
}

fn signals(parse: Option<ParseQuality>, lens: &[usize]) -> Vec<QualitySignal> {
    VersionQuality::new(parse, &leaves(lens), MAX).signals()
}

#[test]
fn healthy_document_has_no_signal() {
    assert!(signals(Some(healthy()), &[200, 300, 400, 500, 550]).is_empty());
    assert!(signals(None, &[]).is_empty());
}

#[test]
fn length_stats_count_only_leaves() {
    let mut chunks = leaves(&[10, 50, 100, 200, 300, 400, 500, 600, 700, 1000]);
    chunks.push(chunk(ChunkKind::Table, 5000, 99));
    chunks.push(chunk(ChunkKind::Parent, 4000, 100));
    let s = ChunkLengthStats::from_chunks(&chunks, MAX);
    assert_eq!(s.count, 10);
    assert_eq!(s.table_count, 1);
    assert_eq!(s.p50, 300);
    assert_eq!(s.p90, 700);
    assert_eq!(s.max, 1000);
    assert_eq!(s.long_threshold, 900);
    assert_eq!(s.short_ratio, 0.1);
    assert_eq!(s.long_ratio, 0.1);
}

#[test]
fn length_stats_of_no_leaf_is_zero() {
    let s = ChunkLengthStats::from_chunks(&[chunk(ChunkKind::Table, 3000, 0)], MAX);
    assert_eq!(
        s,
        ChunkLengthStats {
            long_threshold: 900,
            table_count: 1,
            ..ChunkLengthStats::default()
        }
    );
}

#[test]
fn no_text_pages_fires_at_ten_percent() {
    let mut q = healthy();
    q.pages_with_text = 9; // 1/10 = 0.1
    assert_eq!(signals(Some(q.clone()), &[]), [QualitySignal::NoTextPages]);
    q.page_count = 20;
    q.pages_with_text = 19; // 1/20 = 0.05
    assert!(signals(Some(q), &[]).is_empty());
}

#[test]
fn ocr_heavy_fires_at_half_the_pages() {
    let mut q = healthy();
    q.ocr_page_ratio = 0.5;
    assert_eq!(signals(Some(q.clone()), &[]), [QualitySignal::OcrHeavy]);
    q.ocr_page_ratio = 0.49;
    assert!(signals(Some(q), &[]).is_empty());
}

#[test]
fn table_structure_lost_fires_on_any_empty_table() {
    let mut q = healthy();
    q.table_count = 3;
    q.tables_without_cells = 1;
    assert_eq!(
        signals(Some(q.clone()), &[]),
        [QualitySignal::TableStructureLost]
    );
    q.tables_without_cells = 0;
    assert!(signals(Some(q), &[]).is_empty());
}

#[test]
fn no_headings_needs_enough_leaves_and_skips_plain_text() {
    let mut q = healthy();
    q.heading_count = 0;
    let five = [200; 5];
    assert_eq!(signals(Some(q.clone()), &five), [QualitySignal::NoHeadings]);
    assert!(signals(Some(q.clone()), &[200; 4]).is_empty());
    q.parser = ParserKind::PlainText;
    assert!(signals(Some(q), &five).is_empty());
}

#[test]
fn short_chunks_fires_at_thirty_percent_of_five_or_more() {
    let q = healthy();
    // 10 件中 3 件が 40 文字未満。
    let lens = [39, 39, 39, 40, 200, 200, 200, 200, 200, 200];
    assert_eq!(
        signals(Some(q.clone()), &lens),
        [QualitySignal::ShortChunks]
    );
    // 10 件中 2 件。
    let lens = [39, 39, 40, 40, 200, 200, 200, 200, 200, 200];
    assert!(signals(Some(q.clone()), &lens).is_empty());
    // 4 件しかないなら全部短くても出さない。
    assert!(signals(Some(q), &[1, 1, 1, 1]).is_empty());
}

#[test]
fn long_chunks_fires_above_one_and_half_times_the_limit() {
    let q = healthy();
    let mut lens = vec![200; 19];
    lens.push(901); // 1/20 = 0.05
    assert_eq!(signals(Some(q.clone()), &lens), [QualitySignal::LongChunks]);
    *lens.last_mut().unwrap() = 900; // ちょうど 1.5 倍は長いと数えない
    assert!(signals(Some(q), &lens).is_empty());
}

#[test]
fn garbled_text_fires_at_one_percent() {
    let mut q = healthy();
    q.replacement_char_ratio = 0.01;
    assert_eq!(signals(Some(q.clone()), &[]), [QualitySignal::GarbledText]);
    q.replacement_char_ratio = 0.009;
    assert!(signals(Some(q), &[]).is_empty());
}

#[test]
fn fallback_fires_on_any_non_none_fallback() {
    for fallback in [
        ParseFallback::PartialSuccess,
        ParseFallback::PlainText,
        ParseFallback::Other,
    ] {
        let mut q = healthy();
        q.fallback = fallback;
        assert_eq!(signals(Some(q), &[]), [QualitySignal::Fallback]);
    }
}

#[test]
fn signals_follow_the_canonical_order() {
    let q = ParseQuality {
        parser: ParserKind::Docling,
        fallback: ParseFallback::PartialSuccess,
        page_count: 2,
        pages_with_text: 0,
        ocr_page_ratio: 1.0,
        tables_without_cells: 1,
        replacement_char_ratio: 0.5,
        ..ParseQuality::default()
    };
    let lens = [1, 1, 1, 1, 2000];
    assert_eq!(signals(Some(q), &lens), QualitySignal::ALL);
    let names: Vec<_> = QualitySignal::ALL.iter().map(|s| s.as_str()).collect();
    let json: Vec<String> = QualitySignal::ALL
        .iter()
        .map(|s| {
            serde_json::to_value(s)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(names, json);
}

/// worker の応答（`/parse` の `quality`）をそのまま読める。未知のラベルは Other に寄る。
#[test]
fn parse_quality_reads_worker_json() {
    let q: ParseQuality = serde_json::from_value(serde_json::json!({
        "parser": "docling",
        "fallback": "partial_success",
        "page_count": 3,
        "pages_with_text": 2,
        "ocr_page_ratio": 0.33,
        "ocr_confidence": null,
        "table_count": 1,
        "table_cell_count": 12,
        "tables_without_cells": 0,
        "heading_count": 4,
        "heading_levels": {"1": 1, "2": 3},
        "replacement_char_ratio": 0.0
    }))
    .unwrap();
    assert_eq!(q.parser, ParserKind::Docling);
    assert_eq!(q.fallback, ParseFallback::PartialSuccess);
    assert_eq!(q.heading_levels.get(&2), Some(&3));

    let q: ParseQuality =
        serde_json::from_value(serde_json::json!({"parser": "新しい経路", "fallback": "x"}))
            .unwrap();
    assert_eq!(q.parser, ParserKind::Other);
    assert_eq!(q.fallback, ParseFallback::Other);

    // quality が無い応答（古い worker）・null でも ParsedDocument は読める。
    let doc: crate::types::ParsedDocument =
        serde_json::from_value(serde_json::json!({"blocks": []})).unwrap();
    assert!(doc.quality.is_none());
    let doc: crate::types::ParsedDocument =
        serde_json::from_value(serde_json::json!({"blocks": [], "quality": null})).unwrap();
    assert!(doc.quality.is_none());
}

/// quality の形が合わなくても、解析応答（ブロック）は読めて quality だけが None になる。
#[test]
fn malformed_quality_does_not_reject_the_parse_response() {
    for quality in [
        serde_json::json!({"page_count": "3"}),
        serde_json::json!({"page_count": -1}),
        serde_json::json!({"heading_levels": {"x": 1}}),
        serde_json::json!("壊れた値"),
        serde_json::json!([1, 2]),
    ] {
        let doc: crate::types::ParsedDocument = serde_json::from_value(serde_json::json!({
            "blocks": [{"type": "paragraph", "level": null, "text": "本文", "page": 1}],
            "used_ocr": false,
            "quality": quality,
        }))
        .unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert!(doc.quality.is_none(), "{quality}");
    }
}

/// 保存する metrics に本文（チャンク・見出し・ラベル以外の文字列）が入らない。
#[test]
fn metrics_json_has_no_document_text() {
    let parse: ParseQuality = serde_json::from_value(serde_json::json!({
        "parser": "社外秘の本文がここに来ても",
        "fallback": "部長の名前",
        "heading_levels": {"1": 2}
    }))
    .unwrap();
    let mut chunks = leaves(&[10, 700, 2000]);
    for c in &mut chunks {
        c.content = format!("社外秘の本文{}", c.content);
    }
    let v = VersionQuality::new(Some(parse), &chunks, MAX);
    let json = serde_json::to_value(&v).unwrap();
    let mut strings = Vec::new();
    collect_strings(&json, &mut strings);
    // 文字列の値はラベル（enum）だけ。
    for s in &strings {
        assert!(
            [
                "docling",
                "plain_text",
                "slide",
                "other",
                "none",
                "partial_success"
            ]
            .contains(&s.as_str()),
            "ラベル以外の文字列が入った: {s}"
        );
    }
    let text = json.to_string();
    assert!(!text.contains("社外秘"));
    assert!(!text.contains("秘密の章"));
    assert!(!text.contains("部長"));
}

fn collect_strings(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_strings(x, out)),
        serde_json::Value::Object(o) => o.values().for_each(|x| collect_strings(x, out)),
        _ => {}
    }
}
