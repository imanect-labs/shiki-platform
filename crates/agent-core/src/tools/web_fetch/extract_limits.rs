//! 本文抽出に掛ける HTML の入れ子の深さと量の上限（PIT-23）。
//!
//! - 解析の前: [`browser::text::clip_depth`]（エージェントブラウザと同じ関数）で、上限を超える手前まで残す。
//! - 解析の後と Markdown 化の直前: 実際の木の深さを上限に収める。
//! - 解析で作るノードの数と、本文特定に掛かる手間にも上限を置く。

use std::rc::Rc;
use std::sync::LazyLock;

use dom_query::{Document, NodeData, NodeId, NodeRef, Tree};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::TreeBuilderOpts;
use html5ever::{parse_document, ParseOpts};

/// HTML の入れ子の深さの上限（`html`・`body` は数えない）。ブラウザの上限とは別の値。
/// 実在のページは 100 段に満たない。
pub(super) const MAX_DEPTH: usize = 256;

/// 木の深さの上限。`html`・`body` のぶんを足す。
const MAX_TREE_DEPTH: usize = MAX_DEPTH + 2;

/// 本文特定と正規化が包む要素（`div`・`p`・`code`）のぶんの余裕。Markdown 化の直前の木にだけ足す。
const WRAPPER_DEPTH: usize = 8;

/// 解析で作るノードの数の上限。取得の上限（256KiB）で割ると 1 ノード 5 バイトほどで、実在のページは届かない。
const MAX_NODES: usize = 50_000;

/// [`MAX_NODES`] 番目のノードの ID。`dom_query` は番号から ID を作る手段を公開していないので、一度だけ数えて作る。
static LAST_NODE: LazyLock<NodeId> = LazyLock::new(|| nth_node(MAX_NODES));

/// 解析器へ一度に渡すバイト数。渡すたびにノードの数を確かめる。
const FEED_BYTES: usize = 64;

/// 本文特定に掛けてよい手間の上限（[`scoring_cost`]）。
const MAX_SCORING_COST: usize = 200_000_000;

/// 上限を掛けて解析する。2 つ目は、上限で一部を切ったか。
pub(super) fn parse(html: &str) -> (Document, bool) {
    let (html, clipped) = browser::text::clip_depth(html, MAX_DEPTH);
    let (doc, full) = parse_nodes(html, *LAST_NODE);
    let pruned = prune(&doc);
    (doc, clipped || full || pruned)
}

/// `n` 番目に作られるノードの ID（根は 0 番目）。
fn nth_node(n: usize) -> NodeId {
    let tree = Tree::new(NodeData::Document);
    (0..n).fold(tree.root().id, |_, _| tree.create_node(NodeData::Document))
}

/// `last` のノードまで作るか、開いている要素が上限より深くなったら、そこで読むのをやめる。解析の設定は `Document::from` と同じ。
fn parse_nodes(html: &str, last: NodeId) -> (Document, bool) {
    let opts = ParseOpts {
        tree_builder: TreeBuilderOpts {
            scripting_enabled: false,
            ..TreeBuilderOpts::default()
        },
        ..ParseOpts::default()
    };
    let mut parser = parse_document(Document::default(), opts);
    let mut rest = html;
    while !rest.is_empty() {
        let (chunk, tail) = rest.split_at(rest.ceil_char_boundary(FEED_BYTES));
        parser.process(StrTendril::from_slice(chunk));
        rest = tail;
        let tree = &parser.tokenizer.sink.sink.tree;
        if !rest.is_empty() && (tree.get(&last).is_some() || open_depth_exceeds(tree)) {
            return (parser.finish(), true);
        }
    }
    (parser.finish(), false)
}

/// 末尾の子を根からたどった深さ（＝いま開いている要素の深さ）が上限を超えたか。
fn open_depth_exceeds(tree: &Tree) -> bool {
    let last_children = std::iter::successors(Some(tree.root()), NodeRef::last_child);
    last_children
        .filter(|n| !n.is_text())
        .nth(MAX_TREE_DEPTH + 1)
        .is_some()
}

/// 上限より深い要素を DOM から外す。外したら `true`。
fn prune(doc: &Document) -> bool {
    let mut too_deep = Vec::new();
    walk(doc, |node, depth| {
        let over = depth > MAX_TREE_DEPTH && node.is_element();
        if over {
            too_deep.push(node.id);
        }
        !over
    });
    for id in &too_deep {
        doc.tree.remove_from_parent(id);
    }
    !too_deep.is_empty()
}

/// Markdown 化の直前の木を上限に収める。外したら `true`。
pub(super) fn prune_tree(root: &Rc<htmd::Node>) -> bool {
    let mut pruned = false;
    let mut stack = vec![(Rc::clone(root), 0usize)];
    while let Some((node, depth)) = stack.pop() {
        let mut children = node.children.borrow_mut();
        if depth >= MAX_TREE_DEPTH + WRAPPER_DEPTH {
            pruned |= !children.is_empty();
            children.clear();
        }
        stack.extend(children.iter().map(|c| (Rc::clone(c), depth + 1)));
    }
    pruned
}

/// 本文特定（Readability）に掛けてよい量か。超えるページは、掃除した DOM 全体の Markdown 化に回す。
pub(super) fn can_score(doc: &Document) -> bool {
    scoring_cost(doc) <= MAX_SCORING_COST
}

/// 本文特定の手間の見積もり（文字数と深さから出す目安）。
fn scoring_cost(doc: &Document) -> usize {
    /// 文字の無いノードをたどる手間（バイト換算）。
    const NODE_BYTES: usize = 16;
    let mut cost = 0usize;
    walk(doc, |node, depth| {
        let text = node.query_or(0, |n| match &n.data {
            NodeData::Text { contents } => contents.len(),
            _ => 0,
        });
        cost = cost.saturating_add((text + NODE_BYTES).saturating_mul(depth * depth));
        true
    });
    cost
}

/// 木を上からたどる。`visit` が `false` を返したノードの中には入らない。
fn walk<'a>(doc: &'a Document, mut visit: impl FnMut(&NodeRef<'a>, usize) -> bool) {
    let mut stack = vec![(doc.root(), 0usize)];
    while let Some((node, depth)) = stack.pop() {
        if visit(&node, depth) {
            stack.extend(node.children_it(false).map(|c| (c, depth + 1)));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::extract::{html_to_markdown, Article};
    use super::*;

    const URL: &str = "https://example.com/article";

    fn extract(html: &str) -> Article {
        html_to_markdown(html, URL)
    }

    /// `open`（`levels` 段ぶん）を、合わせて `depth` 段になるまで重ねる。
    fn nested(open: &str, close: &str, levels: usize, depth: usize) -> String {
        let n = depth / levels;
        format!(
            "<body><p>前の段落。</p>{}中の文。{}<p>後の段落。</p></body>",
            open.repeat(n),
            close.repeat(n)
        )
    }

    fn tree_depth(doc: &Document) -> usize {
        let mut max = 0;
        walk(doc, |node, depth| {
            if node.is_element() {
                max = max.max(depth);
            }
            true
        });
        max
    }

    #[test]
    fn nesting_at_the_limit_is_kept_and_one_more_is_clipped() {
        let at = extract(&nested("<div>", "</div>", 1, MAX_DEPTH));
        assert!(!at.clipped);
        assert!(at.markdown.contains("中の文。"), "{}", at.markdown);
        assert!(at.markdown.contains("後の段落。"), "{}", at.markdown);

        let over = extract(&nested("<div>", "</div>", 1, MAX_DEPTH + 1));
        assert!(over.clipped);
        assert!(over.markdown.contains("前の段落。"), "{}", over.markdown);
        assert!(!over.markdown.contains("中の文。"), "{}", over.markdown);
    }

    #[test]
    fn every_kind_of_element_is_limited() {
        for (open, close, levels) in [
            ("<span>", "</span>", 1),
            ("<div>", "", 1),
            ("<blockquote>", "</blockquote>", 1),
            ("<ul><li>", "</li></ul>", 2),
            ("<table><tbody><tr><td>", "</td></tr></tbody></table>", 4),
        ] {
            let at = extract(&nested(open, close, levels, MAX_DEPTH - levels));
            assert!(!at.clipped, "{open}");
            assert!(at.markdown.contains("中の文。"), "{open}: {}", at.markdown);
            let over = extract(&nested(open, close, levels, MAX_DEPTH + levels));
            assert!(over.clipped, "{open}");
            assert!(over.markdown.contains("前の段落。"), "{open}");
        }
    }

    /// 解析した後の木の深さも、同じ上限に収める。
    #[test]
    fn parsed_trees_are_limited() {
        let html = nested("<table><tr><td>", "</td></tr></table>", 3, MAX_DEPTH);
        let (doc, clipped) = parse(&html);
        assert!(clipped);
        assert_eq!(tree_depth(&doc), MAX_TREE_DEPTH);
        assert!(doc.text().contains("前の段落。"));
    }

    /// 後の段で HTML を組み直しても、Markdown 化の直前の木は上限に収まる。
    #[test]
    fn rebuilt_trees_are_limited_again() {
        let limit = MAX_TREE_DEPTH + WRAPPER_DEPTH;
        let converter = htmd::HtmlToMarkdown::new();
        let build = |depth: usize| {
            let n = depth - 3; // html・body と、中の文のぶん
            converter
                .html_to_tree(&format!("外の文。{}中の文。", "<div>".repeat(n)))
                .unwrap()
        };
        let at = build(limit);
        assert!(!prune_tree(&at));
        assert!(converter.tree_to_markdown(&at).contains("中の文。"));
        let over = build(limit + 1);
        assert!(prune_tree(&over));
        let markdown = converter.tree_to_markdown(&over);
        assert!(markdown.contains("外の文。"), "{markdown}");
        assert!(!markdown.contains("中の文。"), "{markdown}");
    }

    #[test]
    fn node_count_is_limited() {
        let html = "<p>段落</p>".repeat(1_000);
        let (doc, full) = parse_nodes(&html, *LAST_NODE);
        assert!(!full);
        assert_eq!(doc.select("p").length(), 1_000);
        let (doc, full) = parse_nodes(&html, nth_node(500));
        assert!(full);
        // 上限を確かめるのは渡した塊ごとなので、塊ひとつぶんは超えてよい。
        assert!((200..300).contains(&doc.select("p").length()));
    }

    /// 解析を小分けにしても、まとめて解析したときと同じ DOM になる。
    #[test]
    fn feeding_in_chunks_builds_the_same_document() {
        let html = format!(
            "<!DOCTYPE html><html><head><title>題&amp;名</title><script>if (a < b) {{}}</script></head>\
             <body>{}</body></html>",
            "<p class=\"段落\">本文 &lt;です&gt; &copy; <b>太字<i>斜体</b></i>\r\n<!-- 注 --><br/></p>"
                .repeat(50)
        );
        let (doc, clipped) = parse(&html);
        assert!(!clipped);
        assert_eq!(doc.html(), Document::from(html.as_str()).html());
    }

    /// 手間の見積もりが上限を超えるページは、本文特定を飛ばしても本文を返す。
    #[test]
    fn costly_pages_skip_scoring_but_keep_the_text() {
        let paragraph = "<p>本文として十分な長さを持つ、ふつうの段落です。</p>";
        let page = |depth: usize| {
            let body = paragraph.repeat(1_000);
            format!(
                "<body>{}{body}{}</body>",
                "<div>".repeat(depth),
                "</div>".repeat(depth)
            )
        };
        assert!(can_score(&parse(&page(8)).0));
        assert_eq!(extract(&page(8)).extractor, "readability");
        let deep = page(MAX_DEPTH - 1);
        assert!(!can_score(&parse(&deep).0));
        let article = extract(&deep);
        assert_eq!(article.extractor, "fallback");
        assert!(!article.clipped);
        assert_eq!(article.markdown.matches("ふつうの段落").count(), 1_000);
    }
}
