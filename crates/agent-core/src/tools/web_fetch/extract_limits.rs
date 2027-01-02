//! 本文抽出に掛ける HTML の入れ子の深さと量の上限（PIT-23）。
//!
//! - 解析の前: [`browser::text::clip_depth`]（エージェントブラウザと同じ関数）で、上限を超える手前まで残す。
//! - 解析の後と Markdown 化の直前: 実際の木の深さを上限に収める。
//! - 解析で作る要素の数と、本文特定に掛かる手間にも上限を置く。

use std::rc::Rc;

use dom_query::{Document, NodeData, NodeRef, Tree};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::TreeBuilderOpts;
use html5ever::{parse_document, ParseOpts};

use super::extract_sink::CountingSink;

/// Markdown に変える木の深さの上限（`html`・`body` と文字を含む）。ブラウザの上限とは別の値。
const MAX_TREE_DEPTH: usize = 96;

/// 本文特定と正規化が包む要素（`div`・`p`・`code`）のために空けておく段数。
const WRAPPER_DEPTH: usize = 8;

/// 読み込む HTML の入れ子の深さの上限（`html`・`body` は数えない）。実在のページは 30 段ほどまで。
pub(crate) const MAX_DEPTH: usize = MAX_PARSED_DEPTH - 2;

/// 解析した直後の木の深さの上限。後の段で要素を足しても [`MAX_TREE_DEPTH`] に収まる。
const MAX_PARSED_DEPTH: usize = MAX_TREE_DEPTH - WRAPPER_DEPTH;

/// 次の 2 つの上限を決めるときの基準の長さ（`web_fetch` の取得の上限）。長いページは長さに比例して広げる。
const BASE_BYTES: usize = 256 * 1024;

/// 解析で作る要素の数の上限（[`BASE_BYTES`] まで）。1 要素 6 バイトほどで、実在のページは届かない。
const MAX_PARSED_ELEMENTS: usize = 40_000;

/// 解析器へ一度に渡すバイト数。渡すたびに要素の数を確かめる。
const FEED_BYTES: usize = 64;

/// 本文特定に掛けてよい手間の上限（[`scoring_cost`]・[`BASE_BYTES`] まで）。
const MAX_SCORING_COST: usize = 200_000_000;

/// 上限を掛けて解析する。2 つ目は、上限で一部を切ったか。
pub(super) fn parse(html: &str) -> (Document, bool) {
    let (html, clipped) = browser::text::clip_depth(html, MAX_DEPTH);
    let (doc, full) = parse_limited(html, scaled(MAX_PARSED_ELEMENTS, html.len()));
    let pruned = prune(&doc);
    (doc, clipped || full || pruned)
}

/// [`BASE_BYTES`] に対する上限を、ページの長さに合わせて広げる。
pub(super) fn scaled(limit: usize, bytes: usize) -> usize {
    limit.saturating_mul(bytes.max(BASE_BYTES)) / BASE_BYTES
}

/// 要素を `max_elements` 個まで作るか、属性の長さの合計が上限を超えるか、上限より深い要素ができたら、そこで読むのをやめる。
/// 解析の設定は `Document::from` と同じ。
fn parse_limited(html: &str, max_elements: usize) -> (Document, bool) {
    let opts = ParseOpts {
        tree_builder: TreeBuilderOpts {
            scripting_enabled: false,
            ..TreeBuilderOpts::default()
        },
        ..ParseOpts::default()
    };
    // ページに書かれた属性の合計は HTML の長さに収まる。解析器が要素を補うぶんの余裕を足す。
    let max_attr_bytes = html.len().saturating_mul(2);
    let mut parser = parse_document(CountingSink::default(), opts);
    let mut rest = html;
    while !rest.is_empty() {
        let (chunk, tail) = rest.split_at(rest.ceil_char_boundary(FEED_BYTES));
        parser.process(StrTendril::from_slice(chunk));
        rest = tail;
        let sink = &parser.tokenizer.sink.sink;
        let over = sink.created() >= max_elements
            || sink.attr_bytes() > max_attr_bytes
            || depth_exceeds(&sink.doc.tree);
        if !rest.is_empty() && over {
            return (parser.finish(), true);
        }
    }
    (parser.finish(), false)
}

/// いま読んでいる所の要素（根から末尾の子をたどる）が上限より深いか。文字とコメントは数えない。
fn depth_exceeds(tree: &Tree) -> bool {
    let last_children = std::iter::successors(Some(tree.root()), NodeRef::last_child);
    last_children
        .filter(NodeRef::is_element)
        .nth(MAX_PARSED_DEPTH)
        .is_some()
}

/// 上限より深い要素を DOM から外す。外したら `true`。
fn prune(doc: &Document) -> bool {
    let mut too_deep = Vec::new();
    walk(doc, |node, depth| {
        let over = depth > MAX_PARSED_DEPTH && node.is_element();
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
        if depth >= MAX_TREE_DEPTH {
            pruned |= !children.is_empty();
            children.clear();
        }
        stack.extend(children.iter().map(|c| (Rc::clone(c), depth + 1)));
    }
    pruned
}

/// 本文特定（Readability）に掛けてよい量か（`bytes` は元の HTML の長さ）。超えるページは、掃除した DOM 全体の Markdown 化に回す。
pub(super) fn can_score(doc: &Document, bytes: usize) -> bool {
    scoring_cost(doc) <= scaled(MAX_SCORING_COST, bytes)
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

    /// 上限ちょうどの要素の中に文字とコメントがあっても、後ろの本文は残る。
    #[test]
    fn text_and_comments_do_not_count_as_depth() {
        let inner = format!("<!-- 注 -->中の文。<!-- {} -->", "注".repeat(FEED_BYTES));
        let page = |depth: usize| {
            format!(
                "<body><p>前の段落。</p>{}{inner}{}<p>後の段落。</p></body>",
                "<div>".repeat(depth),
                "</div>".repeat(depth)
            )
        };
        let at = extract(&page(MAX_DEPTH));
        assert!(!at.clipped);
        assert!(at.markdown.contains("中の文。"), "{}", at.markdown);
        assert!(at.markdown.contains("後の段落。"), "{}", at.markdown);
        assert!(extract(&page(MAX_DEPTH + 1)).clipped);
    }

    /// 解析した後の木の深さも、同じ上限に収める。
    #[test]
    fn parsed_trees_are_limited() {
        let html = nested("<table><tr><td>", "</td></tr></table>", 3, MAX_DEPTH);
        let (doc, clipped) = parse(&html);
        assert!(clipped);
        assert_eq!(tree_depth(&doc), MAX_PARSED_DEPTH);
        assert!(doc.text().contains("前の段落。"));
    }

    /// 後の段で HTML を組み直しても、Markdown 化の直前の木は上限に収まる。
    #[test]
    fn rebuilt_trees_are_limited_again() {
        let converter = htmd::HtmlToMarkdown::new();
        // `depth` 段目に「中の文」が来る木（html・body と、その文のぶんを引く）。
        let build = |depth: usize| {
            converter
                .html_to_tree(&format!("外の文。{}中の文。", "<div>".repeat(depth - 3)))
                .unwrap()
        };
        let at = build(MAX_TREE_DEPTH);
        assert!(!prune_tree(&at));
        assert!(converter.tree_to_markdown(&at).contains("中の文。"));
        let over = build(MAX_TREE_DEPTH + 1);
        assert!(prune_tree(&over));
        let markdown = converter.tree_to_markdown(&over);
        assert!(markdown.contains("外の文。"), "{markdown}");
        assert!(!markdown.contains("中の文。"), "{markdown}");
    }

    /// 後の段が要素を足しても（`<pre>` の中の `<code>`）、上限ちょうどの本文は残る。
    #[test]
    fn wrappers_added_later_fit_in_the_reserved_depth() {
        let open = format!("{}<pre>", "<div>".repeat(MAX_DEPTH - 1));
        let at = extract(&format!("<body>{open}中の文。</pre></body>"));
        assert!(!at.clipped);
        assert!(at.markdown.contains("中の文。"), "{}", at.markdown);
    }

    #[test]
    fn element_count_is_limited() {
        let html = "<p>段落</p>".repeat(1_000);
        let (doc, full) = parse_limited(&html, MAX_PARSED_ELEMENTS);
        assert!(!full);
        assert_eq!(doc.select("p").length(), 1_000);
        let (doc, full) = parse_limited(&html, 500);
        assert!(full);
        // 上限を確かめるのは渡した塊ごとなので、塊ひとつぶんは超えてよい。
        assert!((490..510).contains(&doc.select("p").length()));
    }

    /// 属性の長さの合計も、ページの長さに応じた上限で止める。ふつうのページの属性では止まらない。
    #[test]
    fn attribute_bytes_are_limited() {
        let long = "x".repeat(1_000);
        let (doc, full) = parse_limited(
            &format!("<p title={long}>一</p><p title={long}>二</p>"),
            MAX_PARSED_ELEMENTS,
        );
        assert!(!full);
        assert_eq!(doc.select("p").length(), 2);
        let html = format!("<p><b title={long}>一</p>{}", "<p>二</p>".repeat(200));
        let (doc, full) = parse_limited(&html, MAX_PARSED_ELEMENTS);
        assert!(full);
        assert!(doc.html().len() < html.len() * 4);
        assert!(doc.text().contains('一'));
    }

    /// 翻訳が読む長いページでは、量の上限も長さに比例して広がる。
    #[test]
    fn volume_limits_grow_with_the_page() {
        assert_eq!(scaled(MAX_PARSED_ELEMENTS, 10), MAX_PARSED_ELEMENTS);
        assert_eq!(scaled(MAX_PARSED_ELEMENTS, BASE_BYTES), MAX_PARSED_ELEMENTS);
        assert_eq!(
            scaled(MAX_PARSED_ELEMENTS, BASE_BYTES * 8),
            MAX_PARSED_ELEMENTS * 8
        );
        // 基準の数を超えても、広げた上限までは読む。
        let html = "<p>段落</p>".repeat(MAX_PARSED_ELEMENTS + 1_000);
        assert!(parse_limited(&html, MAX_PARSED_ELEMENTS).1);
        assert!(!parse_limited(&html, MAX_PARSED_ELEMENTS * 2).1);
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
            let body = format!(
                "{}<p><a href=\"next\">次</a><img src=\"/fig.png\" alt=\"図\"></p>",
                paragraph.repeat(1_000)
            );
            format!(
                "<body>{}{body}{}</body>",
                "<div>".repeat(depth),
                "</div>".repeat(depth)
            )
        };
        assert!(can_score(&parse(&page(8)).0, 0));
        assert_eq!(extract(&page(8)).extractor, "readability");
        let deep = page(MAX_DEPTH - 2);
        assert!(!can_score(&parse(&deep).0, 0));
        let article = extract(&deep);
        assert_eq!(article.extractor, "fallback");
        assert!(!article.clipped);
        assert_eq!(article.markdown.matches("ふつうの段落").count(), 1_000);
        // 本文特定を省いても、リンクと画像は本文特定をしたときと同じ絶対 URL になる。
        for markdown in [extract(&page(8)).markdown, article.markdown] {
            assert!(markdown.contains("[次](https://example.com/next)"));
            assert!(markdown.contains("![図](https://example.com/fig.png)"));
        }
    }

    /// `BASE_BYTES` ちょうどの長さのページ（余りは文字で埋める）。
    fn full_size_page(open: &str, unit: &str, close: &str) -> String {
        let (head, tail) = (format!("<body>{open}"), format!("{close}</body>"));
        let room = BASE_BYTES - head.len() - tail.len();
        let html = format!(
            "{head}{}{}{tail}",
            unit.repeat(room / unit.len()),
            "x".repeat(room % unit.len())
        );
        assert_eq!(html.len(), BASE_BYTES);
        html
    }

    /// 取得の上限ちょうどの長さで、上限までの深さのページを 1 秒以内に抽出する。最適化したビルドで回す:
    /// `cargo test --release -p shiki-agent-core --lib extraction_time -- --ignored --nocapture`
    #[test]
    #[ignore = "最適化したビルドで計測する"]
    fn extraction_time_at_the_limits() {
        let paragraph = "<p>本文、です。長い、長い、文章を、書きます。</p>";
        for (open, close, levels) in [
            ("<div>", "</div>", 1),
            ("<div>", "", 1),
            ("<span>", "</span>", 1),
            ("<code>", "</code>", 1),
            ("<blockquote>", "</blockquote>", 1),
            ("<ul><li>", "</li></ul>", 2),
            ("<ol><li>", "</li></ol>", 2),
            ("<table><tbody><tr><td>", "</td></tr></tbody></table>", 4),
        ] {
            for depth in [
                MAX_DEPTH / 8,
                MAX_DEPTH / 4,
                MAX_DEPTH / 2,
                MAX_DEPTH - levels,
            ] {
                let name = open;
                let (open, close) = (open.repeat(depth / levels), close.repeat(depth / levels));
                // 本文の置き方を変えた 3 通り。Markdown 化まで含めて測る。
                let branch = format!("{open}{paragraph}{close}");
                for (shape, html) in [
                    ("gathered", full_size_page(&open, paragraph, &close)),
                    ("spread", full_size_page("", &branch, "")),
                    ("lines", full_size_page(&open, "<h2>x</h2>x", &close)),
                ] {
                    timed(&format!("{shape} {depth} {name}"), &html);
                }
            }
        }
        // 相対リンクの並ぶページ（本文特定をする場合としない場合）。
        for depth in [1, MAX_DEPTH - 2] {
            let base = format!("<base href=\"/{}/\">", "b".repeat(BASE_BYTES / 16));
            let open = format!("{base}{}{}", "<div>".repeat(depth), paragraph.repeat(20));
            let html = full_size_page(&open, "<a href=\"x\">y</a> ", "");
            timed(&format!("links {depth}"), &html);
        }
        // 表の 2 通り。
        let wide_cell = format!("<table><tr><th>{}</th></tr>", "x".repeat(BASE_BYTES / 2));
        let many_columns = format!("<table><tr>{}</tr>", "<th>x</th>".repeat(BASE_BYTES / 20));
        for (name, open) in [("wide", &wide_cell), ("columns", &many_columns)] {
            let html = full_size_page(open, "<tr><td>x</td></tr>", "</table>");
            timed(&format!("table {name}"), &html);
        }
    }

    fn timed(name: &str, html: &str) {
        let started = std::time::Instant::now();
        let article = extract(html);
        let elapsed = started.elapsed();
        println!("{elapsed:>12.1?} {} {name}", article.extractor);
        assert!(elapsed.as_secs_f64() < 1.0, "{name}: {elapsed:?}");
    }
}
