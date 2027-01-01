//! サニタイズ済みのスライド HTML を読む小さな木（配置の見積もり用）。
//!
//! 入力は ammonia が書き出した HTML なので、属性は必ず引用符で囲まれ、要素は閉じている。それでも前提が
//! 崩れた入力で落ちないよう、閉じ忘れ・余分な閉じタグは読み飛ばし、量と深さに上限を置く。

/// 1 枚で調べる要素・文字・入れ子の上限。超えたスライドは「調べられなかった」とする。
const MAX_NODES: usize = 4_000;
const MAX_TEXT_CHARS: usize = 40_000;
const MAX_DEPTH: usize = 40;

const VOID: &[&str] = &["br", "hr", "img", "col"];

#[derive(Debug, Default)]
pub(super) struct Node {
    pub(super) tag: String,
    pub(super) class: String,
    pub(super) style: String,
    /// `width`・`height`・`colspan` の属性（無い・数でないものは None）。
    pub(super) width: Option<f64>,
    pub(super) height: Option<f64>,
    pub(super) colspan: usize,
    pub(super) rowspan: usize,
    pub(super) children: Vec<Child>,
}

#[derive(Debug)]
pub(super) enum Child {
    Text(String),
    Node(usize),
}

/// 木。0 番が根（スライドのキャンバスに当たる、名前の無い要素）。
#[derive(Debug)]
pub(super) struct Dom {
    pub(super) nodes: Vec<Node>,
}

impl Dom {
    /// 子孫に（空白でない）文字があるか。
    pub(super) fn has_text(&self, id: usize) -> bool {
        self.nodes[id].children.iter().any(|c| match c {
            Child::Text(t) => !t.trim().is_empty(),
            Child::Node(n) => self.has_text(*n),
        })
    }

    /// 子孫の文字をつないだもの。
    pub(super) fn text(&self, id: usize) -> String {
        let mut out = String::new();
        self.push_text(id, &mut out);
        out
    }

    fn push_text(&self, id: usize, out: &mut String) {
        for c in &self.nodes[id].children {
            match c {
                Child::Text(t) => out.push_str(t),
                Child::Node(n) => self.push_text(*n, out),
            }
        }
    }
}

/// 読む。量か深さが上限を超えたら None。
pub(super) fn parse(html: &str) -> Option<Dom> {
    let mut nodes = vec![Node::default()];
    let mut stack = vec![0usize];
    let mut chars = 0usize;
    let mut rest = html;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            push_text(&mut nodes, &stack, rest, &mut chars);
            break;
        };
        push_text(&mut nodes, &stack, &rest[..lt], &mut chars);
        rest = &rest[lt..];
        if let Some(close) = rest.strip_prefix("</") {
            let end = close.find('>').unwrap_or(close.len());
            let name = close[..end].trim().to_ascii_lowercase();
            if let Some(at) = stack.iter().rposition(|&n| nodes[n].tag == name) {
                if at > 0 {
                    stack.truncate(at);
                }
            }
            rest = close.get(end + 1..).unwrap_or("");
            continue;
        }
        if !rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            push_text(&mut nodes, &stack, "<", &mut chars);
            rest = &rest[1..];
            continue;
        }
        let (node, self_closed, after) = open_tag(rest);
        rest = after;
        let leaf = self_closed || VOID.contains(&node.tag.as_str());
        let id = nodes.len();
        nodes.push(node);
        let parent = stack.last().copied().unwrap_or(0);
        nodes[parent].children.push(Child::Node(id));
        if !leaf {
            stack.push(id);
        }
        if nodes.len() > MAX_NODES || stack.len() > MAX_DEPTH {
            return None;
        }
    }
    (chars <= MAX_TEXT_CHARS).then_some(Dom { nodes })
}

fn push_text(nodes: &mut [Node], stack: &[usize], raw: &str, chars: &mut usize) {
    if raw.is_empty() {
        return;
    }
    *chars += raw.chars().count();
    let parent = stack.last().copied().unwrap_or(0);
    nodes[parent].children.push(Child::Text(decode(raw)));
}

/// 開始タグを読み、要素・自己終了か・残りを返す。`s` は `<` で始まり、次が英字。
fn open_tag(s: &str) -> (Node, bool, &str) {
    let bytes = s.as_bytes();
    let mut i = 1;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'>' | b'/') {
        i += 1;
    }
    let mut node = Node {
        tag: s[1..i].to_ascii_lowercase(),
        colspan: 1,
        rowspan: 1,
        ..Node::default()
    };
    let mut slash = false;
    while i < bytes.len() && bytes[i] != b'>' {
        if bytes[i].is_ascii_whitespace() || bytes[i] == b'/' {
            slash = bytes[i] == b'/';
            i += 1;
            continue;
        }
        slash = false;
        let start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        let name = s[start..i].to_ascii_lowercase();
        if bytes.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        let value = if let Some(&q @ (b'"' | b'\'')) = bytes.get(i) {
            let from = i + 1;
            let to = s[from..].find(q as char).map_or(s.len(), |e| from + e);
            i = (to + 1).min(s.len());
            &s[from..to]
        } else {
            let from = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            &s[from..i]
        };
        let span = || value.trim().parse::<usize>().unwrap_or(1).clamp(1, 50);
        let px = || value.trim().trim_end_matches("px").parse::<f64>().ok();
        match name.as_str() {
            "class" => node.class = decode(value),
            "style" => node.style = decode(value),
            "width" => node.width = px().filter(|v| v.is_finite()),
            "height" => node.height = px().filter(|v| v.is_finite()),
            "colspan" => node.colspan = span(),
            "rowspan" => node.rowspan = span(),
            _ => {}
        }
    }
    (node, slash, s.get(i + 1..).unwrap_or(""))
}

/// ammonia が書き出す文字参照を字に戻す。
fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&nbsp;", "\u{a0}")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}
