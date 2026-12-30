//! ノート AST ⇔ Yjs（XmlFragment / Map "meta"）の相互変換（Task 11P.2）。
//!
//! Yjs 側の構造は y-prosemirror / TipTap の慣例に合わせる:
//! - 本文はフラグメント **"default"**（TipTap Collaboration の既定 field）。
//! - ブロックノードは `XmlElement`（tag = PM ノード名: paragraph / heading / bulletList /
//!   orderedList / listItem / taskList / taskItem / codeBlock / blockquote / table /
//!   tableRow / tableHeader / tableCell / horizontalRule / shikiEmbed / hardBreak）。
//! - インラインは `XmlText`。マークは formatting attributes（キー = マーク名、
//!   値 = マーク attrs のマップ。link は `{href}`）。
//! - メタデータは Map **"meta"**（title/icon/thread_id: 文字列、tags: 文字列配列、
//!   その他キー: 文字列）。

use yrs::types::text::YChange;
use yrs::types::Attrs;
use yrs::{Any, Out, ReadTxn, Text, Xml, XmlElementRef, XmlFragment, XmlFragmentRef, XmlOut};

use super::ast::{Block, Inline, Marks, Table, TaskItem};
use super::nesting::{is_container, opens_level, Walk, MAX_NESTING};
use super::sections::visible_text;

// 書き込み（AST → Yjs）は yjs_write に分離（本ファイルの行数ゲート超過対策）。
pub use super::yjs_write::{insert_blocks_at, write_blocks};

/// TipTap Collaboration 既定の本文フラグメント名。
pub const FRAGMENT_NAME: &str = "default";
/// メタデータ Map 名（本プラットフォームの規約）。
pub const META_MAP_NAME: &str = "meta";

// ---------------------------------------------------------------------------
// Yjs → AST
// ---------------------------------------------------------------------------

/// フラグメント直下のブロック列を読む。
pub fn read_blocks<T: ReadTxn>(txn: &T, fragment: &XmlFragmentRef) -> Vec<Block> {
    children_to_blocks(txn, fragment.children(txn).collect(), 0)
}

/// フラグメント直下の `start..end` のブロックを読む（節の移動・#886）。
pub fn read_block_range<T: ReadTxn>(
    txn: &T,
    fragment: &XmlFragmentRef,
    start: u32,
    end: u32,
) -> Vec<Block> {
    let children = fragment
        .children(txn)
        .skip(start as usize)
        .take(end.saturating_sub(start) as usize)
        .collect();
    children_to_blocks(txn, children, 0)
}

/// `level` = 外側にある引用・リストの段数（[`MAX_NESTING`] で止める）。
fn children_to_blocks<T: ReadTxn>(txn: &T, children: Vec<XmlOut>, level: usize) -> Vec<Block> {
    let mut blocks = Vec::new();
    for child in children {
        match child {
            // 削除の提案が付いたブロックは、承認されたものとして md に出さない（#886）。
            XmlOut::Element(el) if is_deleted(txn, &el) => {}
            XmlOut::Element(el) if level >= MAX_NESTING && opens_level(el.tag()) => {
                flat_blocks(txn, &el, &mut blocks);
            }
            XmlOut::Element(el) => blocks.push(read_block(txn, &el, level)),
            // ブロック位置に裸の XmlText が来た場合は段落として救済する。
            XmlOut::Text(t) => {
                let inlines = text_to_inlines(txn, &t);
                if !inlines.is_empty() {
                    blocks.push(Block::Paragraph(inlines));
                }
            }
            XmlOut::Fragment(_) => {}
        }
    }
    blocks
}

/// 上限を超えた引用・リストの中身を、上限の段のブロックとして平らに読む。
fn flat_blocks<T: ReadTxn>(txn: &T, el: &XmlElementRef, blocks: &mut Vec<Block>) {
    let mut walk = Walk::new(txn);
    walk.enter(el);
    while let Some(node) = walk.next() {
        match node {
            XmlOut::Element(e) if is_container(e.tag()) => {
                // 文字ごとの印は中のブロックで見る。ここでは入れ物に付いた印だけを見る。
                if !is_on(attr_any(txn, &e, DELETION).as_ref()) {
                    walk.enter(&e);
                }
            }
            XmlOut::Element(e) if is_deleted(txn, &e) => {}
            XmlOut::Element(e) => blocks.push(read_block(txn, &e, MAX_NESTING)),
            XmlOut::Text(t) => {
                let inlines = text_to_inlines(txn, &t);
                if !inlines.is_empty() {
                    blocks.push(Block::Paragraph(inlines));
                }
            }
            XmlOut::Fragment(_) => {}
        }
    }
}

fn read_block<T: ReadTxn>(txn: &T, el: &XmlElementRef, level: usize) -> Block {
    let tag: &str = el.tag();
    match tag {
        "heading" => Block::Heading {
            level: attr_u8(txn, el, "level").unwrap_or(1).clamp(1, 6),
            content: read_inlines(txn, el),
        },
        "bulletList" => Block::BulletList(read_list_items(txn, el, level + 1)),
        "orderedList" => Block::OrderedList {
            start: attr_u64(txn, el, "start").unwrap_or(1),
            items: read_list_items(txn, el, level + 1),
        },
        "taskList" => Block::TaskList(read_task_items(txn, el, level + 1)),
        "codeBlock" => Block::CodeBlock {
            language: attr_string(txn, el, "language").unwrap_or_default(),
            code: visible_text(txn, el),
        },
        "shikiEmbed" => Block::Embed {
            payload: attr_string(txn, el, "payload").unwrap_or_default(),
        },
        "blockquote" => Block::Blockquote(children_to_blocks(
            txn,
            el.children(txn).collect(),
            level + 1,
        )),
        "table" => Block::Table(read_table(txn, el)),
        "horizontalRule" => Block::HorizontalRule,
        // paragraph・未知ブロックはインライン内容を段落として読む（情報を落とさない）。
        _ => Block::Paragraph(read_inlines(txn, el)),
    }
}

fn read_list_items<T: ReadTxn>(txn: &T, el: &XmlElementRef, level: usize) -> Vec<Vec<Block>> {
    el.children(txn)
        .filter_map(|c| match c {
            XmlOut::Element(item) if !is_deleted(txn, &item) => {
                Some(children_to_blocks(txn, item.children(txn).collect(), level))
            }
            _ => None,
        })
        .collect()
}

fn read_task_items<T: ReadTxn>(txn: &T, el: &XmlElementRef, level: usize) -> Vec<TaskItem> {
    el.children(txn)
        .filter_map(|c| match c {
            XmlOut::Element(item) if !is_deleted(txn, &item) => Some(TaskItem {
                checked: attr_bool(txn, &item, "checked").unwrap_or(false),
                content: children_to_blocks(txn, item.children(txn).collect(), level),
            }),
            _ => None,
        })
        .collect()
}

fn read_table<T: ReadTxn>(txn: &T, el: &XmlElementRef) -> Table {
    let mut header: Vec<Vec<Inline>> = Vec::new();
    let mut rows: Vec<Vec<Vec<Inline>>> = Vec::new();
    for row in el.children(txn) {
        let XmlOut::Element(row_el) = row else {
            continue;
        };
        if is_deleted(txn, &row_el) {
            continue;
        }
        let mut cells: Vec<Vec<Inline>> = Vec::new();
        let mut is_header_row = false;
        for cell in row_el.children(txn) {
            let XmlOut::Element(cell_el) = cell else {
                continue;
            };
            if &**cell_el.tag() == "tableHeader" {
                is_header_row = true;
            }
            cells.push(cell_inlines(txn, &cell_el));
        }
        if is_header_row && header.is_empty() {
            header = cells;
        } else {
            rows.push(cells);
        }
    }
    // GFM はヘッダ必須: ヘッダ行が無ければ先頭行を昇格する。
    if header.is_empty() && !rows.is_empty() {
        header = rows.remove(0);
    }
    Table { header, rows }
}

/// セル内容（tableCell > paragraph > inline）をフラットなインライン列へ。
fn cell_inlines<T: ReadTxn>(txn: &T, cell: &XmlElementRef) -> Vec<Inline> {
    let mut inlines = Vec::new();
    for child in cell.children(txn) {
        match child {
            XmlOut::Element(el) => inlines.extend(read_inlines(txn, &el)),
            XmlOut::Text(t) => inlines.extend(text_to_inlines(txn, &t)),
            XmlOut::Fragment(_) => {}
        }
    }
    inlines
}

/// 要素直下のインライン列（XmlText のマーク付きラン＋ hardBreak 等）。
fn read_inlines<T: ReadTxn>(txn: &T, el: &XmlElementRef) -> Vec<Inline> {
    let mut inlines = Vec::new();
    for child in el.children(txn) {
        match child {
            XmlOut::Text(t) => inlines.extend(text_to_inlines(txn, &t)),
            XmlOut::Element(inline_el) => {
                if &**inline_el.tag() == "hardBreak" {
                    inlines.push(Inline::HardBreak);
                } else {
                    // 未知のインライン要素はテキスト内容で保全する。
                    let text = visible_text(txn, &inline_el);
                    if !text.is_empty() {
                        inlines.push(Inline::Text {
                            text,
                            marks: Marks::default(),
                        });
                    }
                }
            }
            XmlOut::Fragment(_) => {}
        }
    }
    inlines
}

fn text_to_inlines<T: ReadTxn>(txn: &T, text: &yrs::XmlTextRef) -> Vec<Inline> {
    text.diff(txn, YChange::identity)
        .into_iter()
        .filter(|diff| {
            !diff
                .attributes
                .as_ref()
                .is_some_and(|a| is_on(a.get(DELETION)))
        })
        .filter_map(|diff| {
            let Out::Any(Any::String(s)) = diff.insert else {
                return None;
            };
            let marks = diff
                .attributes
                .map(|attrs| marks_from_attrs(&attrs))
                .unwrap_or_default();
            Some((s.to_string(), marks))
        })
        // md に出ない属性（提案の印）だけが違う隣り合うかたまりは 1 つにまとめる
        // （分けると `**前年**` `**比**` のように強調が割れる）。
        .fold(Vec::new(), |mut out: Vec<Inline>, (s, marks)| {
            match out.last_mut() {
                Some(Inline::Text { text, marks: prev }) if *prev == marks => text.push_str(&s),
                _ => out.push(Inline::Text { text: s, marks }),
            }
            out
        })
}

fn marks_from_attrs(attrs: &Attrs) -> Marks {
    let mut marks = Marks::default();
    for (key, value) in attrs {
        if matches!(value, Any::Null) {
            continue;
        }
        match &**key {
            "bold" | "strong" => marks.bold = true,
            "italic" | "em" => marks.italic = true,
            "strike" | "strikethrough" => marks.strike = true,
            "code" => marks.code = true,
            "link" => {
                marks.link = match value {
                    Any::Map(map) => map.get("href").and_then(|v| match v {
                        Any::String(s) => Some(s.to_string()),
                        _ => None,
                    }),
                    Any::String(s) => Some(s.to_string()),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    marks
}

/// AI の削除の提案の印（書式・要素の属性。`ai_text` と同じ名前）。
const DELETION: &str = "aiDeletion";

/// 提案の印が付いているか。サーバは `true` で書くが、人がその段落を編集すると y-prosemirror が
/// マークの属性（`{}`）で書き直すので、`null`・`false` 以外はすべて「付いている」とみなす。
pub(super) fn is_on(v: Option<&Any>) -> bool {
    !matches!(v, None | Some(Any::Null | Any::Bool(false)))
}

/// 削除の提案が付いた要素か（要素の属性に付いている、または文字がすべて印付き）。
///
/// md は「提案を承認したら」の形で書く（保存・RAG・document.read に旧文と新文が並ばない）。
/// 人が棄却すれば次の保存で元に戻る。
fn is_deleted<T: ReadTxn>(txn: &T, el: &XmlElementRef) -> bool {
    let mut any = false;
    let mut walk = Walk::new(txn);
    let mut next = Some(XmlOut::Element(el.clone()));
    while let Some(node) = next {
        match node {
            XmlOut::Element(e) => {
                if is_on(attr_any(txn, &e, DELETION).as_ref()) {
                    any = true;
                } else if matches!(
                    &**e.tag(),
                    "table" | "tableRow" | "tableCell" | "tableHeader"
                ) {
                    // 表の構造は要素の属性があるときだけ消す（セルの文字だけへの提案で行や表を
                    // 消さない）。
                    return false;
                } else {
                    walk.enter(&e);
                }
            }
            XmlOut::Text(t) => {
                for d in t.diff(txn, YChange::identity) {
                    if matches!(&d.insert, Out::Any(Any::String(s)) if s.is_empty()) {
                        continue;
                    }
                    if !d
                        .attributes
                        .as_ref()
                        .is_some_and(|a| is_on(a.get(DELETION)))
                    {
                        return false;
                    }
                    any = true;
                }
            }
            XmlOut::Fragment(_) => {}
        }
        next = walk.next();
    }
    any
}

// --- 属性読みの寛容ヘルパ（JS 側は number/string どちらもあり得る） ---

fn attr_any<T: ReadTxn>(txn: &T, el: &XmlElementRef, name: &str) -> Option<Any> {
    match el.get_attribute(txn, name)? {
        Out::Any(any) => Some(any),
        _ => None,
    }
}

fn attr_string<T: ReadTxn>(txn: &T, el: &XmlElementRef, name: &str) -> Option<String> {
    match attr_any(txn, el, name)? {
        Any::String(s) => Some(s.to_string()),
        Any::Number(n) => Some(n.to_string()),
        Any::BigInt(n) => Some(n.to_string()),
        Any::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

#[allow(clippy::cast_sign_loss)] // ガード付き（負値は None）。
fn attr_u64<T: ReadTxn>(txn: &T, el: &XmlElementRef, name: &str) -> Option<u64> {
    match attr_any(txn, el, name)? {
        Any::Number(n) if n >= 0.0 => Some(n as u64),
        Any::BigInt(n) if n >= 0 => Some(n as u64),
        Any::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn attr_u8<T: ReadTxn>(txn: &T, el: &XmlElementRef, name: &str) -> Option<u8> {
    attr_u64(txn, el, name).map(|v| v.min(u64::from(u8::MAX)) as u8)
}

fn attr_bool<T: ReadTxn>(txn: &T, el: &XmlElementRef, name: &str) -> Option<bool> {
    match attr_any(txn, el, name)? {
        Any::Bool(b) => Some(b),
        Any::String(s) => Some(&*s == "true"),
        _ => None,
    }
}
