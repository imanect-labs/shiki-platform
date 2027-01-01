//! HTML を Markdown にする（`htmd`）。
//!
//! 出力の大きさにも上限を置く（[`super::extract_limits`] の深さ・要素の数とは別に効く）:
//! - 表はここで組み立てる（[`super::extract_table`]）。列幅はそろえず、書き出す前に数えた大きさが
//!   [`MAX_TABLE_BYTES`] を超える表は、表の形にせずセルの中身を並べる。
//! - 引用とリストは入れ子の段ごとに行頭の記号や字下げが付く。[`MAX_PREFIX_DEPTH`] 段より内側では付けない。
//!
//! どちらも、上限を超えたことでは文字を落とさない。

use std::rc::Rc;

use htmd::element_handler::{HandlerResult, Handlers};
use htmd::{Element, HtmlToMarkdown, Node};
use markup5ever_rcdom::NodeData;

use super::extract_code::CodeGuard;
use super::extract_limits;
use super::extract_table::TableHandler;

/// 1 ページの表が Markdown で使ってよい大きさの合計（バイト）。
const MAX_TABLE_BYTES: usize = 8 * 1024 * 1024;

/// 行頭の記号や字下げを付ける、引用とリストの入れ子の段数。
const MAX_PREFIX_DEPTH: usize = 16;

/// HTML 断片を Markdown へ。htmd は失敗し得るが、その場合は空を返して呼び出し側に委ねる。
///
/// 渡す HTML は前の段で組み直しているので、htmd が読んだ後の木で深さを確かめる。コードの行には `guard` の
/// 目印が付いたまま返す。2 つ目は、切ったか。
pub(super) fn to_markdown(html: &str, guard: &CodeGuard) -> (String, bool) {
    let converter = converter(MAX_TABLE_BYTES, guard);
    let Ok(tree) = converter.html_to_tree(html) else {
        return (String::new(), false);
    };
    let pruned = extract_limits::prune_tree(&tree);
    (converter.tree_to_markdown(&tree), pruned)
}

pub(super) fn converter(max_table_bytes: usize, guard: &CodeGuard) -> HtmlToMarkdown {
    let code = guard.clone();
    HtmlToMarkdown::builder()
        // 本文特定の前の掃除で落とし切れなかった残骸への保険（属性由来のノイズを本文にしない）。
        .skip_tags(vec![
            "script", "style", "noscript", "template", "svg", "iframe",
        ])
        .add_handler(
            vec!["table"],
            TableHandler::new(max_table_bytes, guard.clone()),
        )
        .add_handler(
            vec!["code"],
            move |handlers: &dyn Handlers, element: Element<'_>| code.convert(handlers, element),
        )
        .add_handler(
            vec!["blockquote", "ul", "ol", "li"],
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

pub(super) fn parent(node: &Rc<Node>) -> Option<Rc<Node>> {
    let weak = node.parent.take();
    let parent = weak.as_ref().and_then(std::rc::Weak::upgrade);
    node.parent.set(weak);
    parent
}

pub(super) fn tag(node: &Node) -> Option<&str> {
    match &node.data {
        NodeData::Element { name, .. } => Some(&name.local),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 行頭の記号は、引用・番号付き・箇条書きを合わせて [`MAX_PREFIX_DEPTH`] 段まで。それより内側の本文も残る。
    #[test]
    fn prefixes_stop_at_the_limit_but_the_text_stays() {
        let nested = |kinds: &[(&str, &str)], n: usize| {
            let picked: Vec<_> = kinds.iter().cycle().take(n).collect();
            let open: String = picked.iter().map(|k| k.0).collect();
            let close: String = picked.iter().rev().map(|k| k.1).collect();
            to_markdown(&format!("{open}中の文。{close}"), &CodeGuard::new()).0
        };
        // 行頭の記号の数（字下げと本文を除いた語の数。`>>` のように続くものは 1 つずつ数える）。
        let marks = |markdown: &str| {
            let words = markdown.split_whitespace().filter(|w| *w != "中の文。");
            words.map(|w| w.matches('>').count().max(1)).sum::<usize>()
        };
        let (quote, ordered, bullets) = (
            ("<blockquote>", "</blockquote>"),
            ("<ol><li>", "</li></ol>"),
            ("<ul><li>", "</li></ul>"),
        );
        for kinds in [&[quote][..], &[ordered], &[bullets], &[ordered, bullets]] {
            for (n, expected) in [
                (MAX_PREFIX_DEPTH, MAX_PREFIX_DEPTH),
                (MAX_PREFIX_DEPTH + 1, MAX_PREFIX_DEPTH),
            ] {
                let markdown = nested(kinds, n);
                assert!(markdown.contains("中の文。"), "{kinds:?} {n}: {markdown}");
                assert_eq!(marks(&markdown), expected, "{kinds:?} {n}: {markdown}");
            }
        }
        // 引用とリストを混ぜても、段数は合わせて数える。
        let mixed = nested(&[ordered, quote], MAX_PREFIX_DEPTH + 2);
        let digits = mixed.matches("1.").count();
        assert_eq!(digits, MAX_PREFIX_DEPTH / 2, "{mixed}");
        assert!(mixed.contains("中の文。"), "{mixed}");
    }
}
