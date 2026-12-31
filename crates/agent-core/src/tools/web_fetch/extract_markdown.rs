//! HTML を Markdown にする（`htmd`）。
//!
//! 出力の大きさにも上限を置く（[`super::extract_limits`] の深さ・要素の数とは別に効く）:
//! - 表は、Markdown にしたときの大きさを先に見積もり、[`MAX_TABLE_BYTES`] を超える表は、
//!   表の形にせずセルの中身を並べる。
//! - 引用とリストは入れ子の段ごとに行頭の記号や字下げが付く。[`MAX_PREFIX_DEPTH`] 段より内側では付けない。
//!
//! どちらも文字は落とさない。

use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use htmd::element_handler::{HandlerResult, Handlers};
use htmd::{Element, HtmlToMarkdown, Node};
use markup5ever_rcdom::NodeData;

use super::extract_limits;

/// 1 ページの表が Markdown で使ってよい大きさの合計（列幅合わせの空白を含む見積もり・バイト）。
const MAX_TABLE_BYTES: usize = 8 * 1024 * 1024;

/// 行頭の記号や字下げを付ける、引用とリストの入れ子の段数。
const MAX_PREFIX_DEPTH: usize = 16;

/// HTML 断片を Markdown へ。htmd は失敗し得るが、その場合は空を返して呼び出し側に委ねる。
///
/// 渡す HTML は前の段で組み直しているので、htmd が読んだ後の木で深さを確かめる。2 つ目は、切ったか。
pub(super) fn to_markdown(html: &str) -> (String, bool) {
    let converter = converter(MAX_TABLE_BYTES);
    let Ok(tree) = converter.html_to_tree(html) else {
        return (String::new(), false);
    };
    let pruned = extract_limits::prune_tree(&tree);
    (converter.tree_to_markdown(&tree), pruned)
}

fn converter(max_table_bytes: usize) -> HtmlToMarkdown {
    let table_room = AtomicUsize::new(max_table_bytes);
    HtmlToMarkdown::builder()
        // 本文特定の前の掃除で落とし切れなかった残骸への保険（属性由来のノイズを本文にしない）。
        .skip_tags(vec![
            "script", "style", "noscript", "template", "svg", "iframe",
        ])
        .add_handler(
            vec!["table"],
            move |handlers: &dyn Handlers, element: Element<'_>| {
                let bytes = table_bytes(element.node);
                let room = table_room.load(Ordering::Relaxed);
                if bytes > room {
                    return Some(plain_block(handlers, element.node));
                }
                table_room.store(room - bytes, Ordering::Relaxed);
                handlers.fallback(element)
            },
        )
        .add_handler(
            vec!["blockquote", "li"],
            |handlers: &dyn Handlers, element: Element<'_>| {
                if prefix_depth(element.node) >= MAX_PREFIX_DEPTH {
                    return Some(plain_block(handlers, element.node));
                }
                handlers.fallback(element)
            },
        )
        .build()
}

/// 記号を付けず、中身だけを段落として出す。
fn plain_block(handlers: &dyn Handlers, node: &Rc<Node>) -> HandlerResult {
    let content = handlers.walk_children(node).content;
    format!("\n\n{}\n\n", content.trim_matches('\n')).into()
}

/// 外側にある引用とリストの項目の数。
fn prefix_depth(node: &Rc<Node>) -> usize {
    std::iter::successors(parent(node), parent)
        .filter(|n| matches!(tag(n), Some("blockquote" | "li")))
        .count()
}

fn parent(node: &Rc<Node>) -> Option<Rc<Node>> {
    let weak = node.parent.take();
    let parent = weak.as_ref().and_then(std::rc::Weak::upgrade);
    node.parent.set(weak);
    parent
}

fn tag(node: &Node) -> Option<&str> {
    match &node.data {
        NodeData::Element { name, .. } => Some(&name.local),
        _ => None,
    }
}

/// 表を Markdown にしたときの大きさの見積もり（多めに見る）。
///
/// どの行も、各列の一番長いセルの幅まで空白で埋まる: 行の数 × 列幅の合計。
fn table_bytes(table: &Rc<Node>) -> usize {
    /// 列ごとの区切り（`|` と前後の空白）。
    const SEPARATOR_BYTES: usize = 3;
    // 見出しの下の区切り行のぶんを 1 行足す。
    let mut rows = 1usize;
    let mut widths: Vec<usize> = Vec::new();
    let mut add_row = |row: &Rc<Node>| {
        rows += 1;
        let cells = row.children.borrow();
        let cells = cells.iter().filter(|c| matches!(tag(c), Some("td" | "th")));
        for (i, cell) in cells.enumerate() {
            let bytes = markdown_bytes(cell) + SEPARATOR_BYTES;
            match widths.get_mut(i) {
                Some(width) => *width = bytes.max(*width),
                None => widths.push(bytes),
            }
        }
    };
    for child in table.children.borrow().iter() {
        match tag(child) {
            Some("tr") => add_row(child),
            Some("thead" | "tbody" | "tfoot") => {
                for row in child.children.borrow().iter() {
                    if tag(row) == Some("tr") {
                        add_row(row);
                    }
                }
            }
            _ => {}
        }
    }
    let line = widths.iter().fold(0usize, |sum, w| sum.saturating_add(*w));
    rows.saturating_mul(line)
}

/// 要素の中身を Markdown にしたときの大きさの見積もり（多めに見る）。
fn markdown_bytes(root: &Rc<Node>) -> usize {
    /// 要素ひとつに付く記号（強調・見出し・改行など）。
    const MARK_BYTES: usize = 8;
    /// 引用とリストの 1 段ごとに、行頭に付く記号と字下げ。
    const PREFIX_BYTES: usize = 4;
    let mut bytes = 0usize;
    let mut stack = vec![(Rc::clone(root), 0usize)];
    while let Some((node, depth)) = stack.pop() {
        let line = MARK_BYTES + PREFIX_BYTES * depth;
        bytes += match &node.data {
            NodeData::Text { contents } => {
                let text = contents.borrow();
                // `|` は表の中で文字参照（6 バイト）になり、改行した行には行頭の記号が付く。
                text.len()
                    + text
                        .bytes()
                        .map(|b| match b {
                            b'|' => 5,
                            b'\n' => line,
                            b if b.is_ascii_punctuation() => 1,
                            _ => 0,
                        })
                        .sum::<usize>()
            }
            NodeData::Element { attrs, .. } => {
                let attrs = attrs.borrow();
                let shown = attrs
                    .iter()
                    .filter(|a| matches!(&*a.name.local, "href" | "src" | "alt" | "title"));
                line + shown.map(|a| a.value.len()).sum::<usize>()
            }
            _ => 0,
        };
        let inner = depth + usize::from(matches!(tag(&node), Some("blockquote" | "li")));
        stack.extend(node.children.borrow().iter().map(|c| (Rc::clone(c), inner)));
    }
    bytes
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn table(rows: usize) -> String {
        format!(
            "<table><tr><th>名前</th><th>値</th></tr>{}</table><p>後の段落。</p>",
            "<tr><td>項目</td><td>一</td></tr>".repeat(rows)
        )
    }

    fn table_node(tree: &Rc<Node>) -> Rc<Node> {
        let mut stack = vec![Rc::clone(tree)];
        while let Some(node) = stack.pop() {
            if tag(&node) == Some("table") {
                return node;
            }
            stack.extend(node.children.borrow().iter().cloned());
        }
        panic!("表が無い");
    }

    /// 見積もりは実際の出力より小さくならない。
    #[test]
    fn table_estimate_covers_the_output() {
        let converter = converter(MAX_TABLE_BYTES);
        for html in [
            table(3),
            "<table><tr><th>a</th></tr><tr><td>1</td><td>2</td><td>3</td></tr></table>".into(),
            format!(
                "<table><tr><th>a</th><th>b</th></tr><tr><td>{}</td><td>x</td></tr></table>",
                "a|b*c_d ".repeat(20)
            ),
            "<table><tr><th>a</th></tr><tr><td><ul><li>一<ul><li>二</li></ul></li></ul>\
             <blockquote><p>三</p><p>四</p></blockquote></td></tr></table>"
                .into(),
            "<table><tr><th>a</th></tr><tr><td><a href=\"https://example.com/a\" title=\"題\">\
             <b>リンク</b></a><img src=\"/i.png\" alt=\"図\"><code>x</code></td></tr></table>"
                .into(),
        ] {
            let tree = converter.html_to_tree(&html).unwrap();
            let estimate = table_bytes(&table_node(&tree));
            let markdown = converter.tree_to_markdown(&tree);
            let markdown = markdown.trim_end_matches("後の段落。").trim();
            assert!(markdown.starts_with('|'), "{markdown}");
            assert!(estimate >= markdown.len(), "{estimate}: {markdown}");
        }
    }

    /// 上限ちょうどの表は表のまま。1 つ超えたら、セルの中身を落とさずに並べる。
    #[test]
    fn a_table_over_the_limit_becomes_plain_text() {
        let html = table(3);
        let tree = converter(MAX_TABLE_BYTES).html_to_tree(&html).unwrap();
        let bytes = table_bytes(&table_node(&tree));

        let at = converter(bytes).convert(&html).unwrap();
        assert!(at.contains("| 名前"), "{at}");

        let over = converter(bytes - 1).convert(&html).unwrap();
        assert!(!over.contains("| 名前"), "{over}");
        assert_eq!(over.matches("項目").count(), 3, "{over}");
        assert!(over.contains("後の段落。"), "{over}");
    }

    /// 上限はページの表の合計に掛かる。
    #[test]
    fn the_table_limit_covers_the_whole_page() {
        let html = table(3);
        let tree = converter(MAX_TABLE_BYTES).html_to_tree(&html).unwrap();
        let bytes = table_bytes(&table_node(&tree));
        let twice = converter(bytes).convert(&html.repeat(2)).unwrap();
        assert_eq!(twice.matches("| 名前").count(), 1, "{twice}");
        assert_eq!(twice.matches("項目").count(), 6, "{twice}");
    }

    /// 行頭の記号は [`MAX_PREFIX_DEPTH`] 段まで。それより内側の本文も残る。
    #[test]
    fn prefixes_stop_at_the_limit_but_the_text_stays() {
        let quoted = |n: usize| {
            to_markdown(&format!(
                "{}中の文。{}",
                "<blockquote>".repeat(n),
                "</blockquote>".repeat(n)
            ))
            .0
        };
        for (n, marks) in [
            (MAX_PREFIX_DEPTH, MAX_PREFIX_DEPTH),
            (MAX_PREFIX_DEPTH + 1, MAX_PREFIX_DEPTH),
        ] {
            let markdown = quoted(n);
            let line = markdown.lines().find(|l| l.contains("中の文。")).unwrap();
            assert_eq!(line.matches('>').count(), marks, "{markdown}");
        }
    }
}
