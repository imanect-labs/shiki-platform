//! 表を Markdown にする（[`super::extract_markdown`] が使う）。
//!
//! どのセルを見出し・行にするかは `htmd` の表の規則と同じ。違うのは、列幅を空白でそろえないことと、
//! 書き出す前に大きさを数え、上限を超える表は表の形にせずセルの中身を並べること。

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use htmd::element_handler::{ElementHandler, HandlerResult, Handlers};
use htmd::{Element, Node};

use super::extract_code::CodeGuard;
use super::extract_markdown::{parent, tag};

/// 1 ページの表を変換する。上限はページの表の合計に掛かる。
pub(super) struct TableHandler {
    room: AtomicUsize,
    guard: CodeGuard,
}

impl TableHandler {
    pub(super) fn new(max_bytes: usize, guard: CodeGuard) -> Self {
        Self {
            room: AtomicUsize::new(max_bytes),
            guard,
        }
    }

    /// 残りから `bytes` を引く。足りなければ引かずに `false`。
    fn take(&self, bytes: usize) -> bool {
        self.room
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |room| {
                room.checked_sub(bytes)
            })
            .is_ok()
    }
}

impl ElementHandler for TableHandler {
    fn handle(&self, handlers: &dyn Handlers, element: Element<'_>) -> Option<HandlerResult> {
        // 見出しの無い表とセルの中の表は、htmd も表にしない（中身を並べる）。
        if !has_header(element.node) || in_cell(element.node) {
            return handlers.fallback(element);
        }
        let cells = Cells::of(element.node);
        if cells.headers.is_empty() && cells.rows.is_empty() {
            let content = handlers.walk_children(element.node).content;
            let content = content.trim_matches('\n');
            return (!content.is_empty()).then(|| format!("\n\n{content}\n\n").into());
        }
        let mut texts = Texts::new(handlers);
        let table = Table::convert(&mut texts, &cells, &self.guard);
        let content = if self.take(table.bytes()) {
            table.markdown()
        } else {
            plain(&mut texts, &cells)
        };
        Some(content.into())
    }
}

/// 表のセルのノード（まだ変換していない）。
#[derive(Default)]
struct Cells {
    captions: Vec<Rc<Node>>,
    headers: Vec<Rc<Node>>,
    rows: Vec<Vec<Rc<Node>>>,
    /// すべてのセル（出てくる順）。表の形では使わないもの（データの行の `th` など）も含む。
    all: Vec<Rc<Node>>,
}

impl Cells {
    /// `thead` の最初の行か、`thead` が無ければ `th` のある最初の行を見出しにする。ほかの行は `td` を取る。
    fn of(table: &Rc<Node>) -> Self {
        let mut out = Self::default();
        let mut has_header = false;
        for part in table.children.borrow().iter() {
            for row in children(part, "tr") {
                let cells = row.children.borrow();
                let cells = cells.iter().filter(|c| matches!(tag(c), Some("td" | "th")));
                out.all.extend(cells.cloned());
            }
            match tag(part) {
                Some("caption") => out.captions.push(Rc::clone(part)),
                Some("thead") => {
                    has_header = true;
                    let row = children(part, "tr").into_iter().next();
                    out.headers = row.map_or_else(Vec::new, |row| {
                        let headers = children(&row, "th");
                        if headers.is_empty() {
                            children(&row, "td")
                        } else {
                            headers
                        }
                    });
                }
                Some("tbody" | "tfoot") => {
                    for row in children(part, "tr") {
                        if !has_header {
                            out.headers = children(&row, "th");
                            has_header = !out.headers.is_empty();
                            if has_header {
                                continue;
                            }
                        }
                        let row = children(&row, "td");
                        if !row.is_empty() {
                            out.rows.push(row);
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }
}

/// 変換したセルの控え。同じセルを 2 回変換しない（中に表があると、変換のたびに手間が重なる）。
struct Texts<'a> {
    handlers: &'a dyn Handlers,
    done: HashMap<*const Node, String>,
}

impl<'a> Texts<'a> {
    fn new(handlers: &'a dyn Handlers) -> Self {
        Self {
            handlers,
            done: HashMap::new(),
        }
    }

    fn get(&mut self, node: &Rc<Node>) -> &str {
        self.done.entry(Rc::as_ptr(node)).or_insert_with(|| {
            let content = self.handlers.handle(node).map(|r| r.content);
            content
                .unwrap_or_default()
                .trim_matches(is_space)
                .to_string()
        })
    }
}

/// 表の形にせず、題とすべてのセルを順に段落として並べる。セルの中の改行もそのまま残す。
fn plain(texts: &mut Texts<'_>, cells: &Cells) -> String {
    let mut out = String::from("\n\n");
    for node in cells.captions.iter().chain(&cells.all) {
        let text = texts.get(node);
        if !text.is_empty() {
            out.push_str(text);
            out.push_str("\n\n");
        }
    }
    out
}

/// 変換済みの表。セルは 1 行の文字列。
struct Table {
    captions: Vec<String>,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    /// 見出しの下の区切り（`---`）。列の数だけある。
    separators: Vec<String>,
}

impl Table {
    fn convert(texts: &mut Texts<'_>, cells: &Cells, guard: &CodeGuard) -> Self {
        let captions = cells.captions.iter();
        let captions = captions.map(|c| texts.get(c).to_string()).collect();
        // 区切りの長さは、列の一番長いセルの文字数（3 文字まで）。
        let mut widths: Vec<usize> = Vec::new();
        let mut row = |nodes: &Vec<Rc<Node>>| -> Vec<String> {
            let mut line = Vec::with_capacity(nodes.len());
            for (i, node) in nodes.iter().enumerate() {
                let text = texts.get(node);
                let width = text.chars().take(3).count();
                match widths.get_mut(i) {
                    Some(w) => *w = width.max(*w),
                    None => widths.push(width),
                }
                line.push(one_line(&guard.remove(text)));
            }
            line
        };
        let headers = row(&cells.headers);
        let rows = cells.rows.iter().map(&mut row).collect();
        Self {
            captions,
            headers,
            rows,
            separators: widths.into_iter().map(|w| "-".repeat(w)).collect(),
        }
    }

    /// 書き出す行（見出し・区切り・データ）。
    fn lines(&self) -> impl Iterator<Item = &Vec<String>> {
        let head = (!self.headers.is_empty()).then_some([&self.headers, &self.separators]);
        head.into_iter().flatten().chain(&self.rows)
    }

    /// [`Self::markdown`] の長さ（書き出さずに数える）。
    fn bytes(&self) -> usize {
        let columns = self.separators.len();
        let captions: usize = self.captions.iter().map(|c| c.len() + 1).sum();
        let lines: usize = self
            .lines()
            .map(|cells| {
                let filled: usize = cells
                    .iter()
                    .filter(|c| !c.is_empty())
                    .map(|c| c.len() + 1)
                    .sum();
                // 行頭の `|` と改行、列ごとの ` |`。
                2 + 2 * columns + filled
            })
            .sum();
        captions + lines + 3
    }

    fn markdown(&self) -> String {
        let mut out = String::with_capacity(self.bytes());
        out.push_str("\n\n");
        for caption in &self.captions {
            out.push_str(caption);
            out.push('\n');
        }
        for cells in self.lines() {
            out.push('|');
            for i in 0..self.separators.len() {
                if let Some(cell) = cells.get(i).filter(|c| !c.is_empty()) {
                    out.push(' ');
                    out.push_str(cell);
                }
                out.push_str(" |");
            }
            out.push('\n');
        }
        out.push('\n');
        out
    }
}

/// セルの中身を表の 1 行に収める（改行は空白に、`|` は文字参照にする）。
fn one_line(text: &str) -> String {
    let text = text
        .replace('\n', " ")
        .replace('\r', "")
        .replace('|', "&#124;");
    text.trim_matches(is_space).to_string()
}

fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' ')
}

fn children(node: &Rc<Node>, name: &str) -> Vec<Rc<Node>> {
    let children = node.children.borrow();
    let named = children.iter().filter(|c| tag(c) == Some(name));
    named.cloned().collect()
}

/// 見出し（`th`・`thead`）があるか。中の表の見出しは数えない。
fn has_header(table: &Rc<Node>) -> bool {
    let mut stack = vec![Rc::clone(table)];
    while let Some(node) = stack.pop() {
        for child in node.children.borrow().iter() {
            match tag(child) {
                Some("th" | "thead") => return true,
                Some("table") => {}
                _ => stack.push(Rc::clone(child)),
            }
        }
    }
    false
}

/// セルの中にあるか。
fn in_cell(node: &Rc<Node>) -> bool {
    std::iter::successors(parent(node), parent).any(|n| matches!(tag(&n), Some("td" | "th")))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::extract_markdown::converter;
    use super::*;

    fn convert(html: &str, max_bytes: usize) -> String {
        htmd::HtmlToMarkdown::builder()
            .add_handler(
                vec!["table"],
                TableHandler::new(max_bytes, CodeGuard::new()),
            )
            .build()
            .convert(html)
            .unwrap()
    }

    /// コードの目印も付け、整えるところまで通す。
    fn finish(html: &str, max_bytes: usize) -> String {
        let guard = CodeGuard::new();
        let markdown = converter(max_bytes, &guard).convert(html).unwrap();
        super::super::extract::normalize(&markdown, &guard)
    }

    fn normalize(markdown: &str) -> String {
        super::super::extract::normalize(markdown, &CodeGuard::new())
    }

    fn tables() -> Vec<String> {
        [
            "<tr><th>名前</th><th>値</th></tr><tr><td>項目</td><td>1</td></tr>",
            // 列の数がそろわない・空のセル・見出しの行の `td`・データの行の `th`。
            "<tr><th>a</th><td>x</td></tr><tr><td>1</td><td></td><td>3</td></tr><tr><th>行</th><td>2</td></tr>",
            "<caption>題 <b>太字</b></caption><thead><tr><td>a</td><td>b</td></tr><tr><td>c</td></tr></thead>\
             <tbody><tr><td>1</td></tr></tbody><tfoot><tr><td>計</td><td>9</td></tr></tfoot>",
            "<thead></thead><tbody><tr><td>1</td><td>2</td></tr></tbody>",
            "<tr><th>a</th></tr><tr><td>a|b<br>c <a href=\"https://example.com/a\" title=\"題\">リンク</a>\
             <code>x | y</code><ul><li>一</li><li>二</li></ul></td></tr>",
            "<tr><th>a</th></tr><tr><td><table><tr><th>中</th></tr><tr><td>1</td></tr></table></td></tr>",
            "<caption>題だけ</caption><thead></thead>",
        ]
        .iter()
        .map(|inner| format!("<p>前。</p><table>{inner}</table><p>後。</p>"))
        .collect()
    }

    /// 整えた後の結果は、htmd の表と同じ。
    #[test]
    fn matches_the_library_after_normalizing() {
        for html in tables() {
            let library = htmd::HtmlToMarkdown::new().convert(&html).unwrap();
            assert_eq!(
                normalize(&convert(&html, usize::MAX)),
                normalize(&library),
                "{html}"
            );
        }
    }

    /// 数えた大きさは、書き出した長さと同じ。
    #[test]
    fn counted_bytes_equal_the_output() {
        let text = |s: &str| s.to_string();
        for table in [
            Table {
                captions: vec![text("題")],
                headers: vec![text("名前"), text("")],
                rows: vec![vec![text("a")], vec![text("b"), text("c"), text("d")]],
                separators: vec![text("--"), text(""), text("-")],
            },
            Table {
                captions: vec![],
                headers: vec![],
                rows: vec![vec![text("1")]],
                separators: vec![text("-")],
            },
        ] {
            assert_eq!(table.bytes(), table.markdown().len());
        }
    }

    const TABLE: &str = "<table><caption>題</caption><tr><th>名前</th><th>値</th></tr>\
         <tr><td>項目</td><td>一</td></tr><tr><td>項目</td></tr></table><p>後の段落。</p>";

    /// [`TABLE`] を書き出した大きさ。
    fn table_bytes() -> usize {
        "\n\n題\n| 名前 | 値 |\n| -- | - |\n| 項目 | 一 |\n| 項目 | |\n\n".len()
    }

    /// 上限ちょうどの表は表のまま。1 つ超えたら、題とセルの中身を落とさずに並べる。
    #[test]
    fn a_table_over_the_limit_becomes_plain_text() {
        let at = convert(TABLE, table_bytes());
        assert!(at.contains("| 名前 | 値 |\n| -- | - |\n"), "{at}");

        let over = convert(TABLE, table_bytes() - 1);
        assert!(!over.contains('|'), "{over}");
        assert_eq!(over.matches("項目").count(), 2, "{over}");
        for text in ["題", "名前", "値", "一", "後の段落。"] {
            assert!(over.contains(text), "{text}: {over}");
        }
    }

    /// 並べるときは、表の形では使わないセル（データの行の `th`・見出しの行の `td` など）と、
    /// セルの中の改行・コードも残す。
    #[test]
    fn plain_text_keeps_every_cell_and_its_lines() {
        let html = "<table><thead><tr><th>見出し一</th><td>見出し二</td></tr><tr><th>見出し三</th></tr></thead>\
             <tbody><tr><th>行見出し</th><td><pre><code>fn a() {\n    b|c\n}</code></pre></td></tr>\
             <tr><td>一行目<br>二行目</td></tr></tbody><tfoot><tr><th>計</th><td>9</td></tr></tfoot></table>";
        let out = convert(html, 0);
        assert!(!out.contains("| "), "{out}");
        assert!(out.contains("```\nfn a() {\n    b|c\n}\n```"), "{out}");
        let mut rest = out.as_str();
        for text in [
            "見出し一",
            "見出し二",
            "見出し三",
            "行見出し",
            "fn a()",
            "一行目",
            "\n二行目",
            "計",
            "9",
        ] {
            let at = rest.find(text);
            assert!(at.is_some(), "{text}: {out}");
            rest = &rest[at.unwrap_or_default() + text.len()..];
        }
    }

    /// 並べた後に整えても、行見出しとコードの中身は 1 文字も変わらない。コードが引用やリストの中にあっても同じ。
    #[test]
    fn plain_text_keeps_code_exactly_inside_quotes_and_lists() {
        for (open, close) in CONTAINERS {
            let html = format!(
                "<table><tr><th>名</th></tr><tr><th>行見出し</th><td>{open}<pre><code>{}</code></pre>{close}</td></tr></table>",
                CODE.replace('>', "&gt;")
            );
            let out = finish(&html, 0);
            assert!(out.contains("行見出し"), "{open}: {out}");
            assert!(!out.contains("| 名"), "{open}: {out}");
            assert_eq!(code_blocks(&out), [CODE], "{open}: {out:?}");
        }
    }

    /// 表の外のコードも同じ。コードの後ろの本文は、これまでどおり整える。
    #[test]
    fn code_is_kept_exactly_outside_tables_too() {
        for (open, close) in CONTAINERS {
            let html = format!(
                "<p>前</p>{open}<pre><code>{}</code></pre>{close}<p><a href=\"#x\">後</a></p>",
                CODE.replace('>', "&gt;")
            );
            let out = finish(&html, usize::MAX);
            assert_eq!(code_blocks(&out), [CODE], "{open}: {out:?}");
            assert!(out.ends_with("[後]"), "{open}: {out:?}");
        }
    }

    /// 上限に収まる表では、コードも 1 行に収める。目印は残さない。
    #[test]
    fn code_in_a_kept_table_is_one_line_without_marks() {
        let html = format!(
            "<table><tr><th>名</th></tr><tr><td><pre><code>{}</code></pre></td></tr></table>",
            CODE.replace('>', "&gt;")
        );
        let out = finish(&html, usize::MAX);
        assert_eq!(out, normalize(&convert(&html, usize::MAX)));
        assert!(
            !out.contains(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)),
            "{out:?}"
        );
    }

    const CONTAINERS: [(&str, &str); 7] = [
        ("", ""),
        ("<blockquote>", "</blockquote>"),
        ("<ul><li>", "</li></ul>"),
        ("<ol><li>文", "</li></ol>"),
        ("<ol><li>", "</li></ol>"),
        ("<ul><li><blockquote>", "</blockquote></li></ul>"),
        (
            "<blockquote><ol><li><ul><li>文",
            "</li></ul></li></ol></blockquote>",
        ),
    ];

    /// 連続する空行・空白だけの行・行末の空白・字下げ・記号に見える行を含むコード。
    const CODE: &str = "  s = '一\n\n\n二  \n   \n\n\t|  a   |\n> [x](#y)\n- 1. z \n'\n";

    /// Markdown のコードブロックの中身（CommonMark の解析器で読む）。
    fn code_blocks(markdown: &str) -> Vec<String> {
        use pulldown_cmark::{Event, Parser, Tag, TagEnd};
        let mut blocks: Vec<String> = Vec::new();
        let mut inside = false;
        for event in Parser::new(markdown) {
            match event {
                Event::Start(Tag::CodeBlock(_)) => {
                    inside = true;
                    blocks.push(String::new());
                }
                Event::End(TagEnd::CodeBlock) => inside = false,
                Event::Text(text) if inside => {
                    if let Some(block) = blocks.last_mut() {
                        block.push_str(&text);
                    }
                }
                _ => {}
            }
        }
        blocks
    }

    /// 題の中に表が重なっていても、並べるときにセルを変換し直さない。
    #[test]
    fn plain_text_converts_each_cell_once() {
        let nested = |n: usize| {
            format!(
                "{}中の題{}",
                "<table><caption>".repeat(n),
                "</caption><tr><th>名</th></tr></table>".repeat(n)
            )
        };
        let count = |n: usize| {
            let seen = std::sync::Arc::new(AtomicUsize::new(0));
            let counter = std::sync::Arc::clone(&seen);
            htmd::HtmlToMarkdown::builder()
                .add_handler(vec!["table"], TableHandler::new(0, CodeGuard::new()))
                .add_handler(vec!["th"], move |h: &dyn Handlers, e: Element<'_>| {
                    counter.fetch_add(1, Ordering::Relaxed);
                    h.fallback(e)
                })
                .build()
                .convert(&nested(n))
                .unwrap();
            seen.load(Ordering::Relaxed)
        };
        assert_eq!(count(1), 1);
        assert_eq!(count(12), 12);
    }

    /// 上限はページの表の合計に掛かる。
    #[test]
    fn the_limit_covers_the_whole_page() {
        let twice = convert(&TABLE.repeat(2), table_bytes() * 2 - 1);
        assert_eq!(twice.matches("| 名前").count(), 1, "{twice}");
        assert_eq!(twice.matches("項目").count(), 4, "{twice}");
    }
}
