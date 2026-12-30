//! ノートの入れ子の上限と、要素の木を辿る共通部品。
//!
//! 引用とリストの入れ子は、合わせて [`MAX_NESTING`] 段まで。超えた分は**上限の段に平らに置く**
//! （文字は残し、引用・リストという形だけがなくなる）。md の読み取り（[`super::md_parse`]）と
//! Yjs の読み取り（[`super::yjs_map`]）が同じ上限を使い、同じ形になる。

use yrs::types::text::YChange;
use yrs::types::xml::XmlNodes;
use yrs::types::Delta;
use yrs::{
    Any, In, Out, ReadTxn, Text, TransactionMut, Xml, XmlElementPrelim, XmlElementRef, XmlFragment,
    XmlFragmentRef, XmlOut, XmlTextPrelim, XmlTextRef,
};

use super::ai_text::{DELETION, SUGGESTION};
use super::yjs_map::is_on;

/// 引用・リストの入れ子の上限（段）。リストは「リスト＋項目」で 1 段と数える。
pub const MAX_NESTING: usize = 64;

/// 記録された Yjs をそのままにしておく深さの上限（引用の段数に換算）。
///
/// 要素を置き直すと、切断中の利用者が元の要素に加えた編集の行き先が無くなる。そのため、これ
/// 以下の枝には手を付けず、読むときにだけ平らにする。これを超える枝はエディタで編集できず
/// （実測）、送られていない編集も無いので、開けるように直す。
pub const MAX_STORED_DEPTH: usize = 1000;
/// 直した枝の深さ（引用の段数に換算）。エディタで余裕をもって編集できる深さにする。
pub const REPAIRED_DEPTH: usize = 800;

/// 引用 1 段の重さ。
const QUOTE_COST: usize = 10;

/// 入れ物 1 段の重さ。エディタの負担は種類で違うので、編集できる段数の実測の比で揃える。
fn cost(tag: &str) -> usize {
    match tag {
        "blockquote" => QUOTE_COST,
        "bulletList" | "orderedList" => 22,
        _ => 23,
    }
}

/// 1 回の書き込みで増えうる要素の段数の上限。1 段は最大 2 要素（リストと項目）で、
/// 一番内側に表（表・行・セル・段落・改行）が入る。
pub(crate) const MAX_WRITTEN_DEPTH: usize = 2 * MAX_NESTING + 8;

/// 入れ子を 1 段深くする要素か。
pub(super) fn opens_level(tag: &str) -> bool {
    matches!(
        tag,
        "blockquote" | "bulletList" | "orderedList" | "taskList"
    )
}

/// 引用・リストとその項目（中身がブロックの入れ物）か。
pub(super) fn is_container(tag: &str) -> bool {
    opens_level(tag) || matches!(tag, "listItem" | "taskItem")
}

fn is_table_part(tag: &str) -> bool {
    matches!(tag, "table" | "tableRow" | "tableCell" | "tableHeader")
}

fn is_cell(tag: &str) -> bool {
    matches!(tag, "tableCell" | "tableHeader")
}

/// 要素の子孫を文書の順に辿る。どの要素の中へ入るかは、呼び出し側が [`Walk::enter`] で決める。
pub(super) struct Walk<'a, T: ReadTxn> {
    txn: &'a T,
    stack: Vec<XmlNodes<'a, T>>,
}

impl<'a, T: ReadTxn> Walk<'a, T> {
    pub(super) fn new(txn: &'a T) -> Self {
        Walk {
            txn,
            stack: Vec::new(),
        }
    }

    /// 次は `el` の子から辿る。
    pub(super) fn enter(&mut self, el: &XmlElementRef) {
        self.stack.push(el.children(self.txn));
    }

    pub(super) fn next(&mut self) -> Option<XmlOut> {
        while let Some(children) = self.stack.last_mut() {
            if let Some(child) = children.next() {
                return Some(child);
            }
            self.stack.pop();
        }
        None
    }
}

/// [`MAX_STORED_DEPTH`] を超える枝を、エディタで開ける形に直す。直した枝の数を返す
/// （0 なら何も書かない）。
pub(crate) fn repair_depth(txn: &mut TransactionMut<'_>, fragment: &XmlFragmentRef) -> usize {
    flatten_deep(
        txn,
        fragment,
        MAX_STORED_DEPTH * QUOTE_COST,
        REPAIRED_DEPTH * QUOTE_COST,
    )
}

/// 重さの合計が `limit` を超える枝の、`keep` より深い所を、`keep` の段に平らに置き直す。
/// 超えていない枝と、`keep` までの要素はそのまま残す。
///
/// AST を経由せず要素ごと写すので、提案の印・書式・要素の属性は残る（ほどいた入れ物に付いて
/// いた提案の印は、中のブロックへ移す）。
fn flatten_deep(
    txn: &mut TransactionMut<'_>,
    fragment: &XmlFragmentRef,
    limit: usize,
    keep: usize,
) -> usize {
    let branches = deep_branches(txn, fragment, limit, keep);
    let fixed = branches.len();
    // 後ろの枝から直す（同じ親の、前の枝の位置を動かさない）。
    for b in branches.into_iter().rev() {
        copy_flat(txn, &b.el, &b.parent, b.index + 1, b.in_table);
        b.parent.remove_range(txn, b.index, 1);
    }
    fixed
}

/// 平らにする枝（`parent` の `index` 番目の子 `el`）。
struct Branch {
    parent: XmlElementRef,
    index: u32,
    el: XmlElementRef,
    in_table: bool,
}

/// `limit` を超える枝のうち、重さの合計が初めて `keep` を超える入れ物を、文書の順に集める。
fn deep_branches<T: ReadTxn>(
    txn: &T,
    fragment: &XmlFragmentRef,
    limit: usize,
    keep: usize,
) -> Vec<Branch> {
    struct Node {
        el: XmlElementRef,
        /// 親の位置と、その中の何番目か（最上位は None）。
        parent: Option<(usize, u32)>,
        in_table: bool,
        /// ここまでの重さの合計と、この中で一番深い所の合計。
        depth: usize,
        deepest: usize,
    }
    let node = |el: XmlElementRef, parent, in_table: bool, outer: usize| {
        let opened = opens_level(el.tag()) || (in_table && &**el.tag() == "table");
        let depth = outer + if opened { cost(el.tag()) } else { 0 };
        Node {
            el,
            parent,
            in_table,
            depth,
            deepest: depth,
        }
    };
    let mut nodes: Vec<Node> = fragment
        .children(txn)
        .filter_map(|c| match c {
            XmlOut::Element(el) => Some(node(el, None, false, 0)),
            _ => None,
        })
        .collect();
    // 子は必ず親より後ろに、兄弟は文書の順に並ぶ。
    let mut i = 0;
    while i < nodes.len() {
        let (el, depth) = (nodes[i].el.clone(), nodes[i].depth);
        // 表の中の表も 1 段と数える（表だけで深くできる）。
        let in_table = nodes[i].in_table || &**el.tag() == "table";
        for (index, child) in el.children(txn).enumerate() {
            if let XmlOut::Element(child) = child {
                nodes.push(node(child, Some((i, index as u32)), in_table, depth));
            }
        }
        i += 1;
    }
    for i in (0..nodes.len()).rev() {
        if let Some((parent, _)) = nodes[i].parent {
            nodes[parent].deepest = nodes[parent].deepest.max(nodes[i].deepest);
        }
    }
    nodes
        .iter()
        .filter(|n| n.deepest > limit && n.depth > keep)
        .filter_map(|n| {
            let (parent, index) = n.parent?;
            let parent = &nodes[parent];
            (parent.depth <= keep).then(|| Branch {
                parent: parent.el.clone(),
                index,
                el: n.el.clone(),
                in_table: n.in_table,
            })
        })
        .collect()
}

/// 写すノードと、ほどいた入れ物から引き継ぐ提案の印。
type Unwrapped = (XmlOut, Vec<&'static str>);

/// 要素の属性に付いている提案の印。
fn marks_of<T: ReadTxn>(txn: &T, el: &XmlElementRef) -> impl Iterator<Item = &'static str> {
    [SUGGESTION, DELETION]
        .into_iter()
        .filter(|key| match el.get_attribute(txn, key) {
            Some(Out::Any(v)) => is_on(Some(&v)),
            _ => false,
        })
        .collect::<Vec<_>>()
        .into_iter()
}

/// 入れ物をほどいて、中のブロックを文書の順に集める（`tables` なら表もほどく）。
fn unwrapped<T: ReadTxn>(txn: &T, el: &XmlElementRef, tables: bool) -> Vec<Unwrapped> {
    let mut out = Vec::new();
    let mut stack = vec![(el.children(txn), marks_of(txn, el).collect::<Vec<_>>())];
    while let Some((children, marks)) = stack.last_mut() {
        let Some(node) = children.next() else {
            stack.pop();
            continue;
        };
        let mut marks = marks.clone();
        match &node {
            XmlOut::Element(e) if is_container(e.tag()) || (tables && is_table_part(e.tag())) => {
                for mark in marks_of(txn, e) {
                    if !marks.contains(&mark) {
                        marks.push(mark);
                    }
                }
                stack.push((e.children(txn), marks));
            }
            _ => out.push((node, marks)),
        }
    }
    out
}

/// `src` の中のブロックを、`dst` の `at` 番目から平らに写す。
fn copy_flat(
    txn: &mut TransactionMut<'_>,
    src: &XmlElementRef,
    dst: &XmlElementRef,
    at: u32,
    in_table: bool,
) {
    let mut jobs = vec![(unwrapped(txn, src, in_table), dst.clone(), at, true)];
    while let Some((nodes, dst, at, blocks)) = jobs.pop() {
        // 後ろから同じ位置へ入れる（位置は先頭から数えるので、前から入れると O(n²) になる）。
        for (node, marks) in nodes.into_iter().rev() {
            match node {
                XmlOut::Element(el) => {
                    let copy = dst.insert(txn, at, XmlElementPrelim::empty(el.tag().clone()));
                    copy_attributes(txn, &el, &copy);
                    add_marks(txn, &copy, marks);
                    // セルの中の入れ物もほどく。セル自身の印は属性として写し済み。
                    let cell = is_cell(el.tag());
                    let children = if cell {
                        unwrapped(txn, &el, true)
                    } else {
                        el.children(txn).map(|c| (c, Vec::new())).collect()
                    };
                    jobs.push((children, copy, 0, cell));
                }
                // ブロックの位置にある裸の文字は段落に入れる。
                XmlOut::Text(text) if blocks => {
                    let para = dst.insert(txn, at, XmlElementPrelim::empty("paragraph"));
                    add_marks(txn, &para, marks);
                    copy_text(txn, &text, &para, 0);
                }
                XmlOut::Text(text) => copy_text(txn, &text, &dst, at),
                XmlOut::Fragment(_) => {}
            }
        }
    }
}

fn add_marks(txn: &mut TransactionMut<'_>, el: &XmlElementRef, marks: Vec<&'static str>) {
    for mark in marks {
        el.insert_attribute(txn, mark, Any::Bool(true));
    }
}

fn copy_attributes(txn: &mut TransactionMut<'_>, src: &XmlElementRef, dst: &XmlElementRef) {
    let attrs: Vec<(String, Any)> = src
        .attributes(txn)
        .filter_map(|(key, value)| match value {
            Out::Any(any) => Some((key.to_string(), any)),
            _ => None,
        })
        .collect();
    for (key, value) in attrs {
        dst.insert_attribute(txn, key, value);
    }
}

/// 書式（提案の印を含む）ごと文字を写す。
fn copy_text(txn: &mut TransactionMut<'_>, src: &XmlTextRef, dst: &XmlElementRef, at: u32) {
    let delta: Vec<Delta<In>> = src
        .diff(txn, YChange::identity)
        .into_iter()
        .filter_map(|d| match d.insert {
            Out::Any(any) => Some(Delta::Inserted(In::Any(any), d.attributes)),
            _ => None,
        })
        .collect();
    let copy = dst.insert(txn, at, XmlTextPrelim::new(""));
    copy.apply_delta(txn, delta);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use yrs::{Doc, Transact, XmlTextPrelim};

    use super::super::yjs_map::{read_blocks, FRAGMENT_NAME};
    use super::*;

    /// `tags` を外側から順に繰り返して `levels` 段入れ子にし、一番内側の要素を返す。
    fn nest(
        txn: &mut TransactionMut<'_>,
        fragment: &XmlFragmentRef,
        tags: &[&str],
        levels: usize,
    ) -> XmlElementRef {
        let mut cur = fragment.push_back(txn, XmlElementPrelim::empty(tags[0]));
        for tag in tags.iter().cycle().skip(1).take(levels * tags.len() - 1) {
            cur = cur.push_back(txn, XmlElementPrelim::empty(*tag));
        }
        cur
    }

    /// リスト [`MAX_NESTING`] 段分の重さで平らにする。
    fn flatten(txn: &mut TransactionMut<'_>, fragment: &XmlFragmentRef) -> usize {
        let limit = MAX_NESTING * cost("taskList");
        flatten_deep(txn, fragment, limit, limit)
    }

    /// 引用 [`MAX_NESTING`] 段分の重さで平らにする。
    fn flatten_quotes(txn: &mut TransactionMut<'_>, fragment: &XmlFragmentRef) -> usize {
        let limit = MAX_NESTING * QUOTE_COST;
        flatten_deep(txn, fragment, limit, limit)
    }

    fn attrs(key: &str) -> yrs::types::Attrs {
        [(key.into(), Any::Bool(true))].into_iter().collect()
    }

    #[test]
    fn notes_within_the_limit_are_left_as_they_are() {
        let doc = Doc::new();
        let fragment = doc.get_or_insert_xml_fragment(FRAGMENT_NAME);
        let mut txn = doc.transact_mut();
        for tags in [&["blockquote"][..], &["bulletList", "listItem"][..]] {
            let inner = nest(&mut txn, &fragment, tags, MAX_NESTING);
            inner.push_back(&mut txn, XmlElementPrelim::empty("table"));
        }
        let before = txn.state_vector();
        assert_eq!(flatten(&mut txn, &fragment), 0);
        assert_eq!(txn.state_vector(), before);
    }

    /// 編集できない深さの枝だけを直し、ほかの枝と、直した枝の浅い所の要素はそのまま残す。
    #[test]
    fn only_branches_too_deep_to_edit_are_rewritten() {
        for (levels, rewritten) in [(MAX_STORED_DEPTH, 0), (MAX_STORED_DEPTH + 1, 1)] {
            let doc = Doc::new();
            let fragment = doc.get_or_insert_xml_fragment(FRAGMENT_NAME);
            let mut txn = doc.transact_mut();
            let mut texts = Vec::new();
            // 別の最上位の枝と、同じ最上位の枝の中で分かれる枝。どちらも編集できる深さ。
            let other = nest(&mut txn, &fragment, &["blockquote"], MAX_STORED_DEPTH);
            texts.push(other.push_back(&mut txn, XmlElementPrelim::empty("paragraph")));
            let deep = fragment.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
            let mut sibling = deep.clone();
            for _ in 1..MAX_STORED_DEPTH {
                sibling = sibling.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
            }
            texts.push(sibling.push_back(&mut txn, XmlElementPrelim::empty("paragraph")));
            let mut cur = deep;
            for _ in 1..levels {
                cur = cur.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
            }
            let bottom = cur.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            bottom.push_back(&mut txn, XmlTextPrelim::new("奥の文字"));

            let blocks = read_blocks(&txn, &fragment);
            assert_eq!(repair_depth(&mut txn, &fragment), rewritten, "{levels}");
            assert_eq!(repair_depth(&mut txn, &fragment), 0, "{levels}");
            // 残した要素に、あとから届いた文字も読める。
            for (i, para) in texts.iter().enumerate() {
                para.push_back(&mut txn, XmlTextPrelim::new(format!("追記{i}")));
            }
            let after = format!("{:?}", read_blocks(&txn, &fragment));
            assert!(
                after.contains("追記0") && after.contains("追記1"),
                "{levels}"
            );
            assert_eq!(after.matches("奥の文字").count(), 1);
            assert_eq!(format!("{blocks:?}").matches("奥の文字").count(), 1);
        }
    }

    /// 種類ごとの重さで、編集できる段数に揃える。
    #[test]
    fn lists_count_for_more_than_quotes() {
        let tags = ["taskList", "taskItem"];
        let most = MAX_STORED_DEPTH * QUOTE_COST / cost(tags[0]);
        for (levels, rewritten) in [(most, 0), (most + 1, 1)] {
            let doc = Doc::new();
            let fragment = doc.get_or_insert_xml_fragment(FRAGMENT_NAME);
            let mut txn = doc.transact_mut();
            nest(&mut txn, &fragment, &tags, levels);
            assert_eq!(repair_depth(&mut txn, &fragment), rewritten, "{levels}");
        }
    }

    #[test]
    fn flattening_keeps_text_marks_and_attributes() {
        let doc = Doc::new();
        let fragment = doc.get_or_insert_xml_fragment(FRAGMENT_NAME);
        let mut txn = doc.transact_mut();
        let inner = nest(
            &mut txn,
            &fragment,
            &["taskList", "taskItem"],
            MAX_NESTING + 1,
        );
        let heading = inner.push_back(&mut txn, XmlElementPrelim::empty("heading"));
        heading.insert_attribute(&mut txn, "level", Any::Number(2.0));
        let t = heading.push_back(&mut txn, XmlTextPrelim::new(""));
        t.insert_with_attributes(&mut txn, 0, "太字", attrs("bold"));
        t.insert_with_attributes(&mut txn, 6, "消す案", attrs("aiDeletion"));
        t.insert_with_attributes(
            &mut txn,
            15,
            "素",
            [("aiDeletion".into(), Any::Null)].into(),
        );
        heading.push_back(&mut txn, XmlElementPrelim::empty("hardBreak"));
        inner.push_back(&mut txn, XmlTextPrelim::new("裸の文字"));
        let text_before = t.diff(&txn, YChange::identity);
        let blocks = read_blocks(&txn, &fragment);

        assert_eq!(flatten(&mut txn, &fragment), 1);
        assert_eq!(
            read_blocks(&txn, &fragment),
            blocks,
            "読んだ結果は変わらない"
        );
        assert_eq!(flatten(&mut txn, &fragment), 0, "2 回目は何もしない");

        // 上限の段の項目の中に、見出しと段落が平らに並ぶ。
        let mut cur = fragment.get(&txn, 0);
        for _ in 0..2 * MAX_NESTING - 1 {
            let Some(XmlOut::Element(el)) = cur else {
                panic!("入れ物が続く")
            };
            cur = el.get(&txn, 0);
        }
        let Some(XmlOut::Element(item)) = cur else {
            panic!("項目がある")
        };
        let tags: Vec<String> = item
            .children(&txn)
            .filter_map(|c| match c {
                XmlOut::Element(e) => Some(e.tag().to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(tags, ["heading", "paragraph"]);
        let Some(XmlOut::Element(heading)) = item.get(&txn, 0) else {
            panic!("見出しがある")
        };
        assert_eq!(
            heading.get_attribute(&txn, "level"),
            Some(Out::Any(Any::Number(2.0)))
        );
        assert_eq!(heading.len(&txn), 2, "文字と改行");
        let Some(XmlOut::Text(copy)) = heading.get(&txn, 0) else {
            panic!("文字がある")
        };
        assert_eq!(copy.diff(&txn, YChange::identity), text_before);
    }

    /// ほどいた入れ物に付いていた提案の印は、中のブロックへ移る。
    #[test]
    fn marks_on_unwrapped_containers_move_to_their_blocks() {
        let doc = Doc::new();
        let fragment = doc.get_or_insert_xml_fragment(FRAGMENT_NAME);
        let mut txn = doc.transact_mut();
        let outer = nest(&mut txn, &fragment, &["blockquote"], MAX_NESTING);
        let keep = outer.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
        keep.push_back(&mut txn, XmlTextPrelim::new("残る"));
        let deep = outer.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
        deep.insert_attribute(&mut txn, DELETION, Any::Bool(true));
        deep.push_back(&mut txn, XmlElementPrelim::empty("horizontalRule"));
        deep.push_back(&mut txn, XmlTextPrelim::new("裸の文字"));
        let blocks = read_blocks(&txn, &fragment);
        assert_eq!(flatten_quotes(&mut txn, &fragment), 1);
        assert_eq!(read_blocks(&txn, &fragment), blocks);
        let Some(XmlOut::Element(rule)) = outer.get(&txn, 1) else {
            panic!("区切り線がある")
        };
        assert_eq!(&**rule.tag(), "horizontalRule");
        let Some(XmlOut::Element(para)) = outer.get(&txn, 2) else {
            panic!("裸の文字を入れた段落がある")
        };
        assert_eq!(&**para.tag(), "paragraph");
        for el in [rule, para] {
            assert_eq!(
                el.get_attribute(&txn, DELETION),
                Some(Out::Any(Any::Bool(true)))
            );
        }
    }

    /// 表の中の表も数える。セルの中のブロックは平らになって残る。
    #[test]
    fn tables_inside_cells_are_flattened() {
        let doc = Doc::new();
        let fragment = doc.get_or_insert_xml_fragment(FRAGMENT_NAME);
        let mut txn = doc.transact_mut();
        let table = ["table", "tableRow", "tableCell"];
        let cell = nest(&mut txn, &fragment, &table, MAX_NESTING + 3);
        let para = cell.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
        para.push_back(&mut txn, XmlTextPrelim::new("奥の文字"));
        let blocks = read_blocks(&txn, &fragment);
        assert_eq!(flatten(&mut txn, &fragment), 1);
        assert_eq!(read_blocks(&txn, &fragment), blocks);
        assert_eq!(flatten(&mut txn, &fragment), 0);
    }

    /// 上限を超えた所にある表は、表のまま残る。セルの中の入れ物はほどく。
    #[test]
    fn tables_beyond_the_limit_stay_tables() {
        let doc = Doc::new();
        let fragment = doc.get_or_insert_xml_fragment(FRAGMENT_NAME);
        let mut txn = doc.transact_mut();
        let inner = nest(&mut txn, &fragment, &["blockquote"], MAX_NESTING + 1);
        let table = inner.push_back(&mut txn, XmlElementPrelim::empty("table"));
        let row = table.push_back(&mut txn, XmlElementPrelim::empty("tableRow"));
        let cell = row.push_back(&mut txn, XmlElementPrelim::empty("tableHeader"));
        let quote = cell.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
        let para = quote.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
        para.push_back(&mut txn, XmlTextPrelim::new("セル"));
        let blocks = read_blocks(&txn, &fragment);
        assert_eq!(flatten_quotes(&mut txn, &fragment), 1);
        assert_eq!(read_blocks(&txn, &fragment), blocks);
    }
}
