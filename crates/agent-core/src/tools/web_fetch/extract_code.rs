//! コードブロックの中身を、Markdown に変えて整える間ずっと変えないための目印。
//!
//! 引用やリストの中では、行頭の記号を付けるときに行末の空白が削られ、空行も詰められる。
//! そこで、コードの各行の末尾に目印を付けてから変換し、整えた後に外す。

use htmd::element_handler::{HandlerResult, Handlers};
use htmd::Element;

use super::extract_markdown::{parent, tag};

/// コードの行の末尾に付ける目印。呼び出しごとの乱数の私用領域の文字で、ページの文字列からは偽造できない。
#[derive(Clone)]
pub(super) struct CodeGuard {
    /// 文字のある行（空白だけの行も含む）。
    line: String,
    /// 空の行。
    blank: String,
}

impl CodeGuard {
    pub(super) fn new() -> Self {
        /// 私用領域（U+E000〜U+F8FF）の文字の数。
        const PRIVATE_USE: u32 = 0x1900;
        let id = uuid::Uuid::new_v4();
        let common: String = id
            .as_bytes()
            .chunks_exact(2)
            .take(4)
            .map(|b| u32::from(u16::from_be_bytes([b[0], b[1]])) % PRIVATE_USE)
            .filter_map(|n| char::from_u32(0xE000 + n))
            .collect();
        Self {
            line: format!("{common}\u{E000}"),
            blank: format!("{common}\u{E001}"),
        }
    }

    /// `<pre>` の中の `<code>` を変換し、中身の行に目印を付ける。
    pub(super) fn convert(
        &self,
        handlers: &dyn Handlers,
        element: Element<'_>,
    ) -> Option<HandlerResult> {
        let in_pre = parent(element.node).is_some_and(|p| tag(&p) == Some("pre"));
        let result = handlers.fallback(element)?;
        if !in_pre {
            return Some(result);
        }
        // 最初の行は開始の、最後の行は終わりのフェンス。
        let (Some((open, rest)), Some((_, close))) = (
            result.content.split_once('\n'),
            result.content.rsplit_once('\n'),
        ) else {
            return Some(result);
        };
        let body = rest.strip_suffix(close).unwrap_or(rest);
        let mut out = String::with_capacity(result.content.len() + 64);
        out.push_str(open);
        out.push('\n');
        for line in body.split_terminator('\n') {
            out.push_str(line);
            out.push_str(if line.is_empty() {
                &self.blank
            } else {
                &self.line
            });
            out.push('\n');
        }
        out.push_str(close);
        Some(out.into())
    }

    /// 目印の付いた行なら、外した行（行頭の記号と字下げは残る）。
    pub(super) fn code_line<'a>(&self, line: &'a str) -> Option<&'a str> {
        // 空の行に付いた字下げは、コードの中身ではない。
        line.strip_suffix(&self.line)
            .or_else(|| line.strip_suffix(&self.blank).map(str::trim_end))
    }

    /// 残っている目印をすべて外す（コードを 1 行にまとめる表のセルなど）。
    pub(super) fn remove(&self, text: &str) -> String {
        text.replace(&self.line, "").replace(&self.blank, "")
    }
}
