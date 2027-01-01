//! 引用・リストの入れ子の上限（`nesting::MAX_NESTING`）のテスト。
//!
//! 上限ちょうどまでは形を保ち、超えた分は文字を残したまま上限の段に平らに置く。md から読んでも
//! Yjs から読んでも同じ形になる。入力はすべて上限の定数から組み立てる。

// テストコード: pedantic/安全系 lint は本番コードのみ厳格化する方針のため許容する。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::pedantic
)]

use collab::note::ast::{render_markdown, Block, Inline, Marks, TaskItem};
use collab::note::md_parse::parse_markdown;
use collab::note::nesting::MAX_NESTING;
use collab::note::{
    doc_to_markdown, import_markdown, normalize_markdown, yjs_map, EditMode, EditOp,
};
use collab::{DocKind, LiveDoc, PersistedDoc};
use yrs::{Doc, ReadTxn, StateVector, Transact};

#[derive(Clone, Copy, Debug)]
enum Kind {
    Quote,
    Bullet,
    Ordered,
    Task,
}

const KINDS: [&[Kind]; 5] = [
    &[Kind::Quote],
    &[Kind::Bullet],
    &[Kind::Ordered],
    &[Kind::Task],
    &[Kind::Quote, Kind::Bullet, Kind::Ordered, Kind::Task],
];

fn text(level: usize) -> String {
    format!("本文{level}。")
}

fn para(s: String) -> Block {
    Block::Paragraph(vec![Inline::Text {
        text: s,
        marks: Marks::default(),
    }])
}

/// 各段に 1 段落を持つ `levels` 段の入れ子（`kinds` を外側から順に繰り返す）。
fn nested(kinds: &[Kind], levels: usize) -> Block {
    let mut inner = para(text(levels));
    for level in (0..levels).rev() {
        let mut content = vec![inner];
        if level + 1 < levels {
            content.insert(0, para(text(level + 1)));
        }
        inner = match kinds[level % kinds.len()] {
            Kind::Quote => Block::Blockquote(content),
            Kind::Bullet => Block::BulletList(vec![content]),
            Kind::Ordered => Block::OrderedList {
                start: 1,
                items: vec![content],
            },
            Kind::Task => Block::TaskList(vec![TaskItem {
                checked: true,
                content,
            }]),
        };
    }
    inner
}

/// [`nested`] と同じ形の md（リストの中身は、どの種類でも記号 `- ` の幅だけ字下げする）。
fn nested_md(kinds: &[Kind], levels: usize) -> String {
    let mut inner = text(levels);
    for level in (0..levels).rev() {
        if level + 1 < levels {
            inner = format!("{}\n\n{inner}", text(level + 1));
        }
        let (first, rest) = match kinds[level % kinds.len()] {
            Kind::Quote => ("> ", "> "),
            Kind::Bullet => ("- ", "  "),
            Kind::Ordered => ("1. ", "   "),
            Kind::Task => ("- [x] ", "  "),
        };
        inner = format!("{first}{}", inner.replace('\n', &format!("\n{rest}")));
    }
    inner
}

fn read_yjs(doc: &Doc) -> Vec<Block> {
    let fragment = doc.get_or_insert_xml_fragment(yjs_map::FRAGMENT_NAME);
    yjs_map::read_blocks(&doc.transact(), &fragment)
}

/// 引用・リストの段数。
fn depth(blocks: &[Block]) -> usize {
    blocks
        .iter()
        .map(|b| match b {
            Block::Blockquote(inner) => 1 + depth(inner),
            Block::BulletList(items) | Block::OrderedList { items, .. } => {
                1 + items.iter().map(|i| depth(i)).max().unwrap_or(0)
            }
            Block::TaskList(items) => {
                1 + items.iter().map(|i| depth(&i.content)).max().unwrap_or(0)
            }
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

/// 1..=levels の文字が、順番どおりに 1 回ずつある。
fn assert_all_text(md: &str, levels: usize) {
    let mut from = 0;
    for level in 1..=levels {
        let t = text(level);
        assert_eq!(md.matches(&t).count(), 1, "{t} が 1 回だけある");
        let at = md[from..].find(&t).expect("順番どおりにある");
        from += at + t.len();
    }
}

fn yjs_of(block: &Block) -> Doc {
    let doc = Doc::new();
    let fragment = doc.get_or_insert_xml_fragment(yjs_map::FRAGMENT_NAME);
    yjs_map::write_blocks(
        &mut doc.transact_mut(),
        &fragment,
        std::slice::from_ref(block),
    );
    doc
}

fn state_of(doc: &Doc) -> Vec<u8> {
    doc.transact()
        .encode_state_as_update_v1(&StateVector::default())
}

fn persisted(snapshot: Option<Vec<u8>>, updates: Vec<Vec<u8>>) -> PersistedDoc {
    PersistedDoc {
        snapshot,
        snapshot_seq: 0,
        next_seq: updates.len() as i64 + 1,
        updates,
        saved_node_version: None,
        pending_save: false,
    }
}

fn restore(persisted: &PersistedDoc) -> LiveDoc {
    LiveDoc::restore(
        uuid::Uuid::new_v4(),
        "default",
        Some(DocKind::Note),
        persisted,
    )
    .expect("restore")
}

#[test]
fn nesting_up_to_the_limit_keeps_its_shape() {
    for kinds in KINDS {
        let md = nested_md(kinds, MAX_NESTING);
        let expected = vec![nested(kinds, MAX_NESTING)];
        assert_eq!(depth(&expected), MAX_NESTING);
        assert_eq!(parse_markdown(&md), expected, "{kinds:?}");
        let doc = Doc::new();
        import_markdown(&doc, &md);
        assert_eq!(read_yjs(&doc), expected, "{kinds:?}");
    }
}

#[test]
fn nesting_beyond_the_limit_is_flattened_without_losing_text() {
    for kinds in KINDS {
        for levels in [MAX_NESTING + 1, MAX_NESTING * 2] {
            let blocks = parse_markdown(&nested_md(kinds, levels));
            assert_eq!(depth(&blocks), MAX_NESTING, "{kinds:?} {levels}");
            assert_all_text(&render_markdown(&blocks), levels);
            // Yjs の側にある深い入れ子も、同じ形に読む。
            assert_eq!(read_yjs(&yjs_of(&nested(kinds, levels))), blocks);
        }
    }
}

/// 平らにした形は、もう一度正規化しても変わらない。
#[test]
fn flattened_markdown_is_stable() {
    for kinds in KINDS {
        // 平らになる所に、段落をまたぐ書式も置く。
        let last = text(MAX_NESTING * 2);
        let md = nested_md(kinds, MAX_NESTING * 2).replace(&last, &format!("**{last}**"));
        let once = normalize_markdown(&md);
        assert!(once.contains(&format!("**{last}**")), "{kinds:?}");
        assert_eq!(normalize_markdown(&once), once, "{kinds:?}");
        let doc = Doc::new();
        import_markdown(&doc, &once);
        assert_eq!(doc_to_markdown(&doc), once, "{kinds:?}");
    }
}

/// チェックリストの中のリストや段落も、書き出して読み直すと同じ形になる。
#[test]
fn blocks_inside_checklists_survive_the_round_trip() {
    let md = "- [ ] 親\n  - [x] 子\n    - 孫\n\n  **続き**の段落\n";
    let blocks = parse_markdown(md);
    assert_eq!(depth(&blocks), 3);
    let out = render_markdown(&blocks);
    assert_eq!(out, md);
    assert_eq!(parse_markdown(&out), blocks);
}

/// 項目の中の段落のすぐ後に来るリストは、開始番号や中身にかかわらずリストのまま残る。
#[test]
fn lists_after_a_paragraph_in_an_item_stay_lists() {
    let ordered = |start, content| Block::OrderedList {
        start,
        items: vec![content],
    };
    let task = |content| {
        Block::TaskList(vec![TaskItem {
            checked: false,
            content,
        }])
    };
    let x = || vec![para("子".into())];
    for (list, tight) in [
        (ordered(1, x()), true),
        (ordered(2, x()), false),
        (ordered(0, x()), false),
        (ordered(10, x()), false),
        (ordered(1, vec![]), false),
        (Block::BulletList(vec![x()]), true),
        (Block::BulletList(vec![vec![]]), false),
        (Block::BulletList(vec![vec![], x()]), false),
        (task(x()), true),
    ] {
        let content = vec![para("親".into()), list.clone(), para("続き。".into())];
        for outer in [
            Block::BulletList(vec![content.clone()]),
            ordered(1, content.clone()),
            ordered(3, content.clone()),
            task(content.clone()),
        ] {
            let md = render_markdown(std::slice::from_ref(&outer));
            assert_eq!(parse_markdown(&md), vec![outer], "{md}");
            assert_eq!(normalize_markdown(&md), md);
            let second = md.lines().nth(1).unwrap();
            assert_eq!(!second.is_empty(), tight, "空行は要るときだけ: {md}");
        }
    }
}

/// 段落の先頭が記号でも、上限の中でも平らになる所でも、段落の文字のまま残る。
#[test]
fn paragraphs_that_start_with_a_marker_stay_paragraphs() {
    for head in [
        "- 納期",
        "+ 納期",
        "1. 納期",
        "3) 納期",
        "## 納期",
        "---",
        "- - -",
        "-",
        "--",
        "===",
    ] {
        for levels in [1, MAX_NESTING, MAX_NESTING + 2] {
            for kinds in KINDS {
                // 一番深い段の本文を、記号で始まる文字に替える（md ではエスケープして書く）。
                let at = head.find(['.', ')']).unwrap_or(0);
                let escaped = format!("{}\\{}", &head[..at], &head[at..]);
                let md = nested_md(kinds, levels).replace(&text(levels), &escaped);
                let once = normalize_markdown(&md);
                assert_eq!(normalize_markdown(&once), once, "{head} {levels} {kinds:?}");
                assert_eq!(
                    parse_markdown(&once),
                    parse_markdown(&md),
                    "{head} {levels}"
                );
            }
        }
        let block = para(head.into());
        for block in [Block::BulletList(vec![vec![block.clone()]]), block] {
            let md = render_markdown(std::slice::from_ref(&block));
            assert_eq!(parse_markdown(&md), vec![block], "{md}");
        }
    }
}

/// 強制改行の後の行頭が記号でも、段落の続きのまま残る。
#[test]
fn lines_after_a_hard_break_stay_in_the_paragraph() {
    for second in [
        "- B", "+ B", "-", "--", "---", "- - -", "===", "# B", "### B", "1. B", "12) B", "2026年",
        "-B",
    ] {
        let text = |s: &str| Inline::Text {
            text: s.into(),
            marks: Marks::default(),
        };
        // 改行が何回あっても、どの行も見る。
        let para = Block::Paragraph(vec![
            text("A"),
            Inline::HardBreak,
            text(second),
            Inline::HardBreak,
            text("B"),
            Inline::HardBreak,
            Inline::HardBreak,
            text(second),
        ]);
        for block in [
            para.clone(),
            Block::BulletList(vec![vec![para.clone()]]),
            Block::TaskList(vec![TaskItem {
                checked: true,
                content: vec![para.clone()],
            }]),
        ] {
            let md = render_markdown(std::slice::from_ref(&block));
            assert_eq!(parse_markdown(&md), vec![block], "{second}: {md}");
            assert_eq!(normalize_markdown(&md), md);
        }
    }
}

/// 上限を超えた項目のチェックが、外側の項目のチェックを書き換えない。
#[test]
fn checkbox_beyond_the_limit_does_not_change_the_outer_item() {
    let marker = |i: usize| if i < MAX_NESTING { "- [ ] " } else { "- [x] " };
    let md: String = (0..=MAX_NESTING)
        .map(|i| format!("{}{}項目{i}\n", " ".repeat(2 * i), marker(i)))
        .collect();
    let out = normalize_markdown(&md);
    assert!(!out.contains("[x]"), "{out}");
    assert_eq!(out.matches("[ ]").count(), MAX_NESTING);
    assert!(out.contains(&format!("項目{MAX_NESTING}")));
}

/// 上限を超えたあとに浅い段へ戻った本文は、元の段に置かれる。
#[test]
fn content_after_the_deep_part_returns_to_its_level() {
    let deep = render_markdown(&[nested(&[Kind::Quote], MAX_NESTING + 3)]);
    let md = format!("{deep}\n外の段落。\n\n- 次のリスト\n");
    let blocks = parse_markdown(&md);
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[1], para("外の段落。".into()));
    assert_eq!(
        blocks[2],
        Block::BulletList(vec![vec![para("次のリスト".into())]])
    );
}

/// snapshot と update のどちらに記録されていても、復元して読める。
#[test]
fn recorded_state_beyond_the_limit_can_be_restored_and_read() {
    for kinds in KINDS {
        let levels = MAX_NESTING * 2;
        let doc = yjs_of(&nested(kinds, levels));
        let expected = doc_to_markdown(&doc);
        let state = state_of(&doc);
        for p in [
            persisted(Some(state.clone()), vec![]),
            persisted(None, vec![state.clone()]),
        ] {
            assert_eq!(restore(&p).to_markdown().unwrap(), expected, "{kinds:?}");
        }
    }
}

/// 上限を超えた所を含むノートでも、消す・置き換えるの各操作が使える。
#[test]
fn edits_work_on_notes_beyond_the_limit() {
    let levels = MAX_NESTING * 4;
    let heading = |s: &str| Block::Heading {
        level: 1,
        content: vec![Inline::Text {
            text: s.into(),
            marks: Marks::default(),
        }],
    };
    let doc = Doc::new();
    let fragment = doc.get_or_insert_xml_fragment(yjs_map::FRAGMENT_NAME);
    yjs_map::write_blocks(
        &mut doc.transact_mut(),
        &fragment,
        &[
            heading("深い節"),
            nested(KINDS[4], levels),
            heading("次の節"),
            para("残る段落。".into()),
        ],
    );
    let p = persisted(Some(state_of(&doc)), vec![]);

    let edit = |op: EditOp, mode: EditMode| {
        let live = restore(&p);
        let (_, report) = live.apply_ai_edit(&[op], mode).unwrap();
        assert_eq!(report.applied, 1, "{:?}", report.skipped);
        live.to_markdown().unwrap()
    };

    let last = text(levels);
    let md = edit(
        EditOp::ReplaceText {
            find: last.clone(),
            replace: "差し替え。".into(),
            heading: None,
        },
        EditMode::Direct,
    );
    assert!(md.contains("差し替え。") && !md.contains(&last));

    for mode in [EditMode::Direct, EditMode::Suggest] {
        let md = edit(
            EditOp::DeleteSection {
                heading: "深い節".into(),
            },
            mode,
        );
        assert_eq!(md, "# 次の節\n\n残る段落。\n", "{mode:?}");
    }
}

/// 並行する変更（update）で深い所を消しても、残りが読める。
#[test]
fn updates_can_remove_the_deep_part() {
    let levels = MAX_NESTING * 4;
    let client = yjs_of(&nested(KINDS[4], levels));
    let live = restore(&persisted(None, vec![]));
    live.apply_update_bytes(&state_of(&client)).unwrap();
    assert_all_text(&live.to_markdown().unwrap(), levels);

    let before = client.transact().state_vector();
    import_markdown(&client, "残り。\n");
    let update = client.transact().encode_state_as_update_v1(&before);
    live.apply_update_bytes(&update).unwrap();
    assert_eq!(live.to_markdown().unwrap(), "残り。\n");

    live.import_content("取り込み。\n").unwrap();
    assert_eq!(live.to_markdown().unwrap(), "取り込み。\n");
}
