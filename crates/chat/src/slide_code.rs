//! スライドのコードの書き方の検査。
//!
//! コードを段落（`p`）や箇条（`li`）に 1 行ずつ分けて書くと、本文の書体（等幅でない）で組まれ、行頭の字下げが
//! 消え、段落の間の空きで行が広がって下端からはみ出す（注記と重なる）。描画は `pre` を等幅・字下げどおりに組むので、
//! AI の出力を差し戻して `<pre><code>` に書き直させる。

use std::collections::HashMap;

use agent_core::ToolError;

use crate::slide_values::{close_of, text_of};

/// コードと見なす並びの行の数（空の行を除く）と、そのうちのコードらしい行の数。2 行までは式や設定値の例として
/// 段落に書いてもよい。
const MIN_LINES: usize = 3;
const MIN_CODE: usize = 2;

/// 行の頭に来ると、コードの行の候補にするキーワード。英文の箇条も小文字で始まることがあるので
/// （for new customers）、コードの印の無い行は、2 語まで（`import time`・`return res`）だけをコードと読み、
/// ほかは並びを始めも切りもしない行にする。
const KEYWORDS: &[&str] = &[
    "const ",
    "let ",
    "var ",
    "def ",
    "fn ",
    "func ",
    "function ",
    "return ",
    "return;",
    "if ",
    "for ",
    "while ",
    "import ",
    "export ",
    "await ",
    "async ",
    "try {",
    "catch ",
    "throw ",
    "elif ",
    "else:",
    "else ",
    "try:",
    "finally:",
    "except ",
    "with ",
    "class ",
    "print(",
    "console.",
];

/// 英文の箇条に多い（for SMB:・with partners）キーワード。2 語でも、行末の `:` だけでもコードと読まない。
const PROSE_KEYWORDS: &[&str] = &[
    "if ", "for ", "while ", "else ", "except ", "with ", "class ",
];

/// 行の頭に来ると、それだけで SQL の文の頭と見なすキーワード。
const SQL_HEADS: &[&str] = &["SELECT ", "INSERT INTO "];

/// SQL の文の続きの行の頭。英文の見出し（FROM siloed data TO …・FROM 4.2 days TO 1.5 days）にも使うので、
/// `=`・列の参照（`u.id`）・関数（`COUNT(*)`）があるか `;` で終わる行だけをコードと読み、ほかは並びを始めも
/// 切りもしない行にする。
const SQL_TAILS: &[&str] = &[
    "FROM ",
    "WHERE ",
    "JOIN ",
    "LEFT JOIN ",
    "GROUP BY ",
    "ORDER BY ",
    "UPDATE ",
    "SET ",
    "AND ",
    "LIMIT ",
];

/// `;` で終わる行で、コードと読む記号（`;` で終わる英文の箇条「Reduce time-to-value;」「latency (p95);」と、
/// `;` で終わるコードを分ける）。英文にも出る `-`・`/`・`'`・`.`・空白の後ろの括弧は含めない。
const SEMICOLON_MARKS: &[char] = &['=', '[', '{', '"', '`', '<', '>', '+', '*', '!'];

/// 行の種類。コードの並びは、空でない行が `MIN_LINES` 以上続き、うちコードの行が `MIN_CODE` 以上あるもの。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Line {
    /// コードの行。
    Code,
    /// コードかもしれない行（`import time`・`return res` のような、記号の無い 2 語までのキーワードの行）。英文の箇条
    /// （`import data`・`return results`）と見分けられないので、並びを始めて行の数には入れるが、コードの行には数えない。
    Weak,
    /// コードの中にも文の中にも現れる行（コメント・`,` で終わる行）。並びを始めないが、切りもしない。
    Neutral,
    /// 文の行。並びを切る。
    Prose,
}

/// 和文の字（かな・漢字・全角の記号）か。和文の文は句点で終わり、コードの記号で終わらない。
fn is_japanese(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}')
}

/// 名前の字（英数字と `_`・`$`・`.`）か。
fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.')
}

/// コードの名前らしいか（`retry`・`console.log`・`MAX_RETRIES`・`res.ok`）。小文字で始まるか、`_`・`.` を含む。
/// 大文字の略語や製品名（`AWS`・`ARPU`・`Margin`）は読まない。
fn code_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(is_name)
        && (name.starts_with(|c: char| c.is_ascii_lowercase()) || name.contains(['_', '.']))
}

/// 本文の文字参照のうち、コードの記号に使う字を戻す（`a &lt; b;` の行末の `;` を記号と読まない）。
fn decode(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// 行の後ろのコメント（`x = 1; // 秒`・`delay = 0.2  # 待機秒`・`a = 1 -- 有効`）を除く。空白の後ろの
/// `//`、空白に挟まれた `#`・`--` だけ（URL の `://`・`issue #12` はコメントにしない）。
fn strip_comment(t: &str) -> &str {
    ["//", "#", "--"]
        .into_iter()
        .filter_map(|mark| {
            t.match_indices(mark)
                .find(|&(at, _)| {
                    at > 0
                        && t[..at].ends_with(char::is_whitespace)
                        && (mark == "//" || t[at + mark.len()..].starts_with(' '))
                })
                .map(|(at, _)| at)
        })
        .min()
        .map_or(t, |at| t[..at].trim_end())
}

/// 段落 1 つ（`<br>` で分けた 1 行）の文字の種類。
fn classify(line: &str) -> Line {
    let t = line.trim();
    if t.starts_with("//") || t.starts_with("/*") || t.starts_with("# ") || t.starts_with("-- ") {
        return Line::Neutral;
    }
    let code = strip_comment(t);
    if code.ends_with(['。', '.']) {
        return Line::Prose;
    }
    // 和文の字は、文字列やコメントの中にだけ現れる（`throw new Error("上限")`・`x = 1; // 秒`）。
    if japanese_outside_quotes(code) {
        return Line::Prose;
    }
    // 行の頭が閉じ括弧（`}` `} else {` `]);`）か、続けて呼ぶメソッド（`.from("users")`）。
    if code.starts_with(['}', ']', ')'])
        || (code.starts_with('.')
            && code[1..].starts_with(|c: char| c.is_ascii_lowercase())
            && calls_name(code))
    {
        return Line::Code;
    }
    // SQL の文の頭。英文の手順（`SELECT your plan`）にも使うので、列の並び・`*`・列の参照・関数・`FROM`・`;` の
    // どれかがある行だけをコードと読む。印の無い 2 語まで（`SELECT id`）はコードかもしれない行、ほかは並びを
    // 始めも切りもしない行。
    if SQL_HEADS.iter().any(|k| code.starts_with(k)) {
        if code.contains([',', '*', '('])
            || has_member(code)
            || code.contains(" FROM ")
            || code.ends_with(';')
        {
            return Line::Code;
        }
        return if code.split_whitespace().count() <= 2 {
            Line::Weak
        } else {
            Line::Neutral
        };
    }
    if SQL_TAILS.iter().any(|k| code.starts_with(k)) {
        if code.contains('=') || has_member(code) || calls_name(code) || code.ends_with(';') {
            return Line::Code;
        }
        return Line::Neutral;
    }
    // シェルのプロンプト（`$ npm install`）。`$ 9` のような値段は読まない。
    if let Some(command) = code.strip_prefix("$ ") {
        return if command.starts_with(|c: char| c.is_ascii_lowercase()) {
            Line::Code
        } else {
            Line::Prose
        };
    }
    if let Some(keyword) = KEYWORDS.iter().find(|k| code.starts_with(*k)) {
        return keyword_line(code, keyword);
    }
    if code.ends_with(',') {
        return Line::Neutral;
    }
    // 行の終わりがコードの記号（文の終わりに来ない字）。
    if code.ends_with(['{', '[', '(']) || code.ends_with("=>") {
        return Line::Code;
    }
    if let Some(body) = code.strip_suffix(';') {
        if body.contains(SEMICOLON_MARKS) || calls_name(body) || type_field(body) {
            return Line::Code;
        }
    }
    // Python のブロックの頭（`def f(x):` は上のキーワード）。小文字の名前と括弧で終わる行だけ（`staging:` は読まない）。
    if code.ends_with("):") && code.starts_with(|c: char| c.is_ascii_lowercase()) {
        return Line::Code;
    }
    if code.ends_with(')') && is_call(code) {
        return Line::Code;
    }
    assignment(code).unwrap_or(Line::Prose)
}

/// キーワードで始まる行。コードの印があればコード、2 語まで（`import time`）ならコードかもしれない行。印の無い長い行
/// （`import customer data (CSV)`・`for SMB:`）は、並びを始めも切りもしない。
fn keyword_line(code: &str, keyword: &str) -> Line {
    let prose_keyword = PROSE_KEYWORDS.contains(&keyword);
    let words: Vec<&str> = code.split_whitespace().collect();
    let short = !prose_keyword
        && words.len() <= 2
        && words
            .get(1)
            .is_none_or(|w| !w.starts_with(|c: char| c.is_ascii_uppercase()));
    // 行末の `:` は、英文の箇条に多いキーワードでは条件の印（`in`・比較・`res.ok`・呼び出し）が要る。
    let colon = code.ends_with(':')
        && (!prose_keyword
            || code.contains(" in ")
            || code.contains(['<', '>', '=', '!'])
            || has_member(code)
            || calls_name(code));
    if keyword_signal(code) || colon {
        Line::Code
    } else if short {
        Line::Weak
    } else {
        Line::Neutral
    }
}

/// 引用符（`"` `'` `` ` ``）の外に和文の字があるか。
fn japanese_outside_quotes(code: &str) -> bool {
    let mut quote = None;
    for c in code.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            None if matches!(c, '"' | '\'' | '`') => quote = Some(c),
            None if is_japanese(c) => return true,
            Some(_) | None => {}
        }
    }
    false
}

/// 名前の直後に括弧がある（`send(`・`res.json(`・`COUNT(`）。空白の後ろの括弧（`data (CSV)`）は読まない。
fn calls_name(code: &str) -> bool {
    code.match_indices('(')
        .any(|(at, _)| code[..at].ends_with(is_name))
}

/// 列やプロパティの参照（`u.id`・`res.ok`）。小数（`4.2`）と版（`v1.0`）は読まない。
fn has_member(code: &str) -> bool {
    let b = code.as_bytes();
    (1..b.len().saturating_sub(1)).any(|i| {
        b[i] == b'.'
            && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')
            && (b[i + 1].is_ascii_alphabetic() || b[i + 1] == b'_')
            && code[..i]
                .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .next()
                .is_some_and(|name| name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'))
    })
}

/// 型の欄（`id: string`・`name?: string | null`・`items: Item[]`）。型は組み込みの型の名前か、`[]`・`<…>` の
/// 付いた名前だけ。単語の値（`status: active`・`owner: sales`）はラベルと値の箇条にも出るので読まない。
fn type_field(body: &str) -> bool {
    const TYPES: &[&str] = &[
        "string",
        "number",
        "boolean",
        "bigint",
        "any",
        "unknown",
        "void",
        "never",
        "null",
        "undefined",
        "object",
        "int",
        "float",
        "bool",
        "str",
        "i32",
        "i64",
        "u32",
        "u64",
        "f64",
        "usize",
        "String",
    ];
    body.split_once(": ").is_some_and(|(name, ty)| {
        let parts: Vec<&str> = ty.split(" | ").map(str::trim).collect();
        code_name(name.trim().trim_end_matches('?'))
            && !ty.trim().is_empty()
            && parts.iter().all(|part| !part.contains(char::is_whitespace))
            && parts.iter().any(|part| {
                TYPES.contains(part)
                    || ((part.ends_with("[]") || part.ends_with('>'))
                        && part.starts_with(|c: char| c.is_ascii_alphabetic()))
            })
    })
}

/// キーワードで始まる行の、コードの印（代入・添字・ブロック・呼び出し・演算・文字列・行末の `{`、名前の参照の
/// 後ろの行末の `;`）。英文の箇条にも出る `-`・`/`・`'`・`.`・`&`・`10+`、空白の後ろの括弧
/// （`import customer data (CSV)`）、行末の `;` だけ（`import customer data;`）は印にしない。
fn keyword_signal(code: &str) -> bool {
    code.contains(['=', '[', '{', '"', '`'])
        || [" + ", " * ", "++", "&&", "||"]
            .iter()
            .any(|op| code.contains(op))
        || code.ends_with('{')
        || (code.ends_with(';') && has_member(code))
        || calls_name(code)
}

/// コードの名前で、`.` で分けた各部が数字で始まらない（`v1.0`・`1.5x` を除く）。
fn code_path(name: &str) -> bool {
    code_name(name)
        && name
            .split('.')
            .all(|part| part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '$'))
}

/// 呼び出しの行か（`retry(send)`・`time.sleep(delay)`・`res = await fetch(url)`）。名前の直後の最初の括弧の前が、
/// 代入の左辺と `return`・`await` を除いて、コードの名前 1 つのときだけ。名前の各部が数字で始まる
/// （`v1.0(2023/04)`）か、括弧の中が記号の無い大文字で始まる語（`Next.js(React)`・`pilot(May 15)`）なら、
/// 呼び出しと読まない（`Customer data(CRM)`・`kickoff (Apr 1)`・`AWS(Amazon Web Services)` も読まない）。
fn is_call(code: &str) -> bool {
    let Some(open) = code.find('(') else {
        return false;
    };
    let mut callee = &code[..open];
    if let Some((lhs, rhs)) = callee.split_once(" = ") {
        if !code_path(lhs.trim()) {
            return false;
        }
        callee = rhs.trim_start();
    }
    for prefix in ["return ", "await "] {
        callee = callee.strip_prefix(prefix).unwrap_or(callee).trim_start();
    }
    if !code_path(callee) {
        return false;
    }
    let args = code[open + 1..code.len() - 1].trim();
    !args.starts_with(|c: char| c.is_ascii_uppercase())
        || args.contains(['.', '(', '"', '\'', '=', '_', ','])
}

/// 代入の行の種類（代入でなければ None）。左辺がコードの名前 1 つで（`ARPU = 売上 / 人数`・`v1.0 = MVP` は
/// 読まない）、右辺が数で始まるなら単位の付かない数（`p95 = 250ms` は読まない）。小文字の数式の箇条
/// （`revenue = price * quantity`・`delay = 0.2`）と見分けられないので、コードに固有の書き方（`res.ok = true`・
/// `cap = 30_000`・`total += int(row[1])`・`x = base * 2 ** n`）がある代入だけをコードの行にし、ほかはコードかも
/// しれない行にする。
fn assignment(code: &str) -> Option<Line> {
    if !is_assignment(code) {
        return None;
    }
    let (at, op) = [" = ", " += ", " -= ", " *= ", " /= "]
        .into_iter()
        .filter_map(|op| code.find(op).map(|at| (at, op)))
        .min()?;
    let lhs = code[..at].trim();
    let rhs = code[at + op.len()..].trim();
    let snake = |t: &str| {
        t.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|w| w.trim_matches('_').contains('_'))
    };
    let literal = matches!(
        rhs.trim_end_matches(';'),
        "true" | "false" | "null" | "None" | "True" | "False" | "undefined" | "nil"
    );
    let strong = op != " = "
        || lhs.contains('.')
        || snake(lhs)
        || snake(rhs)
        || literal
        || calls_name(rhs)
        || has_member(rhs)
        || rhs.contains(['[', '{', '"', '\'', '`'])
        || ["**", "==", "!=", "=>", "&&", "||", "await ", "new "]
            .iter()
            .any(|t| rhs.contains(t))
        || rhs.ends_with(';');
    Some(if strong { Line::Code } else { Line::Weak })
}

/// 代入の行か。左辺がコードの名前 1 つで、右辺が数で始まるなら単位の付かない数。
fn is_assignment(code: &str) -> bool {
    let Some((at, op)) = [" = ", " += ", " -= ", " *= ", " /= "]
        .into_iter()
        .filter_map(|op| code.find(op).map(|at| (at, op)))
        .min()
    else {
        return false;
    };
    let rhs = code[at + op.len()..].trim();
    code_path(code[..at].trim())
        && !rhs.is_empty()
        && (!rhs.starts_with(|c: char| c.is_ascii_digit())
            || rhs.split_whitespace().next().is_some_and(|n| {
                n.trim_end_matches(';')
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '_' || c == '.')
            }))
}

/// `html[at..]` が段落か箇条の開始タグなら、その名前を返す。
fn block_at(lower: &[u8], at: usize) -> Option<&'static str> {
    ["p", "li"].into_iter().find(|name| {
        let n = name.len();
        lower.get(at) == Some(&b'<')
            && lower.get(at + 1..at + 1 + n) == Some(name.as_bytes())
            && lower
                .get(at + 1 + n)
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
    })
}

/// 要素の中身から `<pre>…</pre>` を除く（箇条の中に正しく pre で書いたコードは数えない）。
/// 閉じの無い pre は終わりまで除く。`html` と `lower` は同じ長さの対（ASCII の小文字化）。
fn without_pre(html: &str, lower: &str) -> (String, String) {
    let (mut out, mut out_lower) = (String::new(), String::new());
    let mut from = 0;
    while let Some(i) = lower[from..].find("<pre") {
        let start = from + i;
        let tail = lower.as_bytes().get(start + 4);
        if !tail.is_some_and(|b| b.is_ascii_whitespace() || *b == b'>') {
            out.push_str(&html[from..start + 4]);
            out_lower.push_str(&lower[from..start + 4]);
            from = start + 4;
            continue;
        }
        out.push_str(&html[from..start]);
        out_lower.push_str(&lower[from..start]);
        from = lower[start..]
            .find("</pre>")
            .map_or(lower.len(), |j| start + j + "</pre>".len());
    }
    out.push_str(&html[from..]);
    out_lower.push_str(&lower[from..]);
    (out, out_lower)
}

/// 続けて並んだ要素の行の数え。
#[derive(Default)]
struct Run {
    lines: usize,
    code: usize,
    first: Option<String>,
    reported: bool,
}

/// サニタイズ済みの HTML から、コードを段落・箇条に 1 行ずつ分けて書いた並びの、最初のコードの行の文字を返す。
/// 並びは、空白だけを挟んで続く同じ名前の要素（`<p>…</p><p>…</p>`）と、要素の中を `<br>` で分けた行。
/// 入れ子の箇条は外の箇条と別の並びにする（外の箇条の文字は、入れ子のリストの前まで）。数えは続く要素へ
/// 引き継ぐ。閉じタグを探すのは要素ごとなので、手間は長さと箇条の入れ子の深さの積で終わる（サニタイズ済みの
/// スライド 1 枚は小さく、入れ子も浅い）。
pub fn code_line_problems(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut found = Vec::new();
    // 要素の閉じタグの後ろ（空白を飛ばした位置）→ その要素までの並びの数え。
    let mut open_runs: HashMap<(usize, &'static str), Run> = HashMap::new();
    for at in 0..bytes.len() {
        let Some(name) = block_at(bytes, at) else {
            continue;
        };
        let open_end = bytes[at..]
            .iter()
            .position(|&b| b == b'>')
            .map_or(bytes.len(), |gt| at + gt + 1);
        let (close, after) = close_of(bytes, name, open_end, bytes.len());
        let mut inner_end = close;
        if name == "li" {
            for list in ["<ul", "<ol"] {
                if let Some(i) = lower[open_end..close].find(list) {
                    inner_end = inner_end.min(open_end + i);
                }
            }
        }
        let mut run = open_runs.remove(&(at, name)).unwrap_or_default();
        let (inner, inner_lower) =
            without_pre(&html[open_end..inner_end], &lower[open_end..inner_end]);
        let (inner, inner_lower) = (inner.as_str(), inner_lower.as_str());
        let mut from = 0;
        let mut pieces = Vec::new();
        for (i, _) in inner_lower.match_indices("<br") {
            pieces.push(&inner[from..i]);
            from = i;
        }
        pieces.push(&inner[from..]);
        for piece in pieces {
            let text = decode(&text_of(piece));
            if text.is_empty() {
                continue;
            }
            match classify(&text) {
                Line::Prose => run = Run::default(),
                Line::Neutral if run.lines == 0 => {}
                Line::Neutral => run.lines += 1,
                Line::Weak => {
                    run.first.get_or_insert(text);
                    run.lines += 1;
                }
                Line::Code => {
                    run.first.get_or_insert(text);
                    run.lines += 1;
                    run.code += 1;
                }
            }
            if !run.reported && run.lines >= MIN_LINES && run.code >= MIN_CODE {
                run.reported = true;
                found.extend(run.first.clone());
            }
        }
        let mut next = after;
        while bytes.get(next).is_some_and(u8::is_ascii_whitespace) {
            next += 1;
        }
        open_runs.insert((next, name), run);
    }
    found
}

/// 段落・箇条に分けて書いたコード（どこの、最初の行）。
pub(crate) type CodeProblems = Vec<(String, String)>;

/// 書く HTML（場所の名前と本文）をサニタイズしてから検査する（保存されるのはサニタイズ後の HTML）。
pub(crate) fn code_problems<'a>(
    htmls: impl IntoIterator<Item = (String, &'a str)>,
) -> CodeProblems {
    htmls
        .into_iter()
        .flat_map(|(label, html)| {
            code_line_problems(&collab::slide::sanitize_html(html))
                .into_iter()
                .map(move |line| (label.clone(), line))
        })
        .collect()
}

/// 編集前のデッキに元からあった並びを除く（人が書いたスライドを直さない編集を差し戻さない）。
/// 同じ最初の行の並びは、デッキにあった数だけ除く。
pub(crate) fn new_code_problems(found: CodeProblems, deck_json: &str) -> CodeProblems {
    let deck: serde_json::Value = serde_json::from_str(deck_json).unwrap_or_default();
    let mut existing: HashMap<String, usize> = HashMap::new();
    for html in deck["slides"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|slide| slide["html"].as_str())
    {
        for line in code_line_problems(html) {
            *existing.entry(line).or_default() += 1;
        }
    }
    found
        .into_iter()
        .filter(|(_, line)| match existing.get_mut(line) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

/// 段落・箇条に分けて書いたコードがあれば差し戻す。
pub(crate) fn reject_code_lines(problems: &[(String, String)]) -> Result<(), ToolError> {
    const MAX_SHOWN: usize = 3;
    const MAX_CHARS: usize = 30;
    if problems.is_empty() {
        return Ok(());
    }
    let mut shown: Vec<String> = problems
        .iter()
        .take(MAX_SHOWN)
        .map(|(label, line)| match line.char_indices().nth(MAX_CHARS) {
            Some((at, _)) => format!("{label}の「{}…」", &line[..at]),
            None => format!("{label}の「{line}」"),
        })
        .collect();
    if problems.len() > MAX_SHOWN {
        shown.push(format!("ほか {} 個", problems.len() - MAX_SHOWN));
    }
    Err(ToolError::Invalid(format!(
        "コードを段落（p）や箇条（li）に 1 行ずつ分けて書いています: {}。コードは 1 つの <pre><code>…</code></pre> の中に、\
         改行と行頭の字下げをそのまま書いてください（段落に分けると等幅の書体にならず、字下げが消え、行の間が空いて\
         下端からはみ出す）。カード（card）で囲まず、言語名などの題は前の段落か h3 に書きます。\
         1 枚に収まるのは 12 行・1 行 70 字くらいまでで、長ければ要点の行だけにします。コードでなければ、文や表で書きます。",
        shown.join("、")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    const R591: &str = r#"<section class="layout-content"><h2>待機と上限をコードで固定する</h2><div class="card"><p><strong>TypeScript（擬似実装）</strong></p><p>const base = 200, cap = 30_000, max = 5;</p><p>for (let attempt = 0; attempt &lt; max; attempt++) {</p><p>  const res = await send();</p><p>  if (res.ok) return res;</p><p>}</p><p>throw new Error("retry limit exceeded");</p></div><p class="footnote">例は概念コード。</p></section>"#;

    fn flagged(html: &str) -> Vec<String> {
        code_line_problems(html)
    }

    #[test]
    fn rejects_code_written_as_paragraphs() {
        assert_eq!(
            flagged(R591),
            vec!["const base = 200, cap = 30_000, max = 5;".to_string()]
        );
        let Err(ToolError::Invalid(m)) =
            reject_code_lines(&code_problems([("slides の 6 枚目".to_string(), R591)]))
        else {
            panic!("段落のコードを差し戻す");
        };
        assert!(
            m.contains("slides の 6 枚目の「const base = 200, cap = 30_000…」"),
            "{m}"
        );
        assert!(m.contains("<pre><code>"), "{m}");
    }

    #[test]
    fn rejects_list_items_python_sql_shell_and_japanese_comments() {
        let li = "<ul><li>def retry(send):</li><li>    for i in range(5):</li><li>        res = send()</li><li>        if res.ok: return res</li></ul>";
        assert_eq!(flagged(li), vec!["def retry(send):".to_string()], "{li}");
        let py = "<p>import time</p><p>delay = base * 2 ** n</p><p>time.sleep(delay)</p>";
        assert_eq!(flagged(py), vec!["import time".to_string()]);
        let ja = r#"<p>const cap = 30_000; // 上限 30 秒</p><p>const base = 200; // 基準</p><p>throw new Error("再試行の上限");</p>"#;
        assert_eq!(flagged(ja).len(), 1, "{ja}");
        let items =
            "<ol><li>const a = 1;</li><li>const b = 2;</li><li>console.log(a + b);</li></ol>";
        assert_eq!(flagged(items).len(), 1, "{items}");
        // pre の外に書いた行は数える（`<prefix>` のような pre で始まる別のタグも除かない）。
        let around = "<ul><li><pre><code>x</code></pre>const a = 1;</li><li><prefix>const b = 2;</prefix></li><li>console.log(a + b);</li></ul>";
        assert_eq!(
            flagged(around),
            vec!["const a = 1;".to_string()],
            "{around}"
        );
        let star = "<p>SELECT *</p><p>FROM orders</p><p>WHERE total &gt; 100;</p>";
        assert_eq!(flagged(star), vec!["SELECT *".to_string()], "{star}");
        let sql = "<p>SELECT id, name</p><p>FROM users</p><p>WHERE active = true;</p>";
        assert_eq!(flagged(sql).len(), 1, "{sql}");
        let join = "<p>SELECT u.name</p><p>FROM users u</p><p>JOIN orders o ON o.user_id = u.id</p><p>ORDER BY o.created_at DESC;</p>";
        assert_eq!(flagged(join), vec!["SELECT u.name".to_string()], "{join}");
        let calls = "<p>res = await fetch(url)</p><p>data = res.json()</p><p>return data.items</p>";
        assert_eq!(flagged(calls).len(), 1, "{calls}");
        let hash = "<p>import time</p><p>delay = min(cap, base)  # 待機秒</p><p>time.sleep(delay)  # 待つ</p>";
        assert_eq!(flagged(hash), vec!["import time".to_string()], "{hash}");
        let chain = r#"<p>const { data } = await supabase</p><p>.from("users")</p><p>.select("*")</p><p>.eq("active", true);</p>"#;
        assert_eq!(flagged(chain).len(), 1, "{chain}");
        let try_py = "<p>try:</p><p>resp = requests.get(url, timeout=5)</p><p>except Timeout:</p><p>retry()</p>";
        assert_eq!(flagged(try_py), vec!["try:".to_string()], "{try_py}");
        let sum = "<p>total = 0</p><p>for row in rows:</p><p>total += int(row[1])</p>";
        assert_eq!(flagged(sum), vec!["total = 0".to_string()], "{sum}");
        let ts = "<p>interface User {</p><p>id: string;</p><p>name?: string | null;</p><p>}</p>";
        assert_eq!(flagged(ts), vec!["interface User {".to_string()], "{ts}");
        let java = "<p>import java.util.List;</p><p>import java.util.Map;</p><p>import java.time.Duration;</p>";
        assert_eq!(flagged(java).len(), 1, "{java}");
        let fields = "<ul><li>id: number;</li><li>tags: string[];</li><li>meta: Record&lt;string, string&gt;;</li></ul>";
        assert_eq!(flagged(fields).len(), 1, "{fields}");
        let shell = "<p>$ npm install</p><p>$ npm run build</p><p>$ docker compose up -d</p>";
        assert_eq!(flagged(shell).len(), 1, "{shell}");
    }

    #[test]
    fn comments_trailing_commas_br_and_nested_lists_keep_the_run() {
        let config = "<p>const config = {</p><p>  base: 200,</p><p>  cap: 30_000,</p><p>};</p>";
        assert_eq!(
            flagged(config),
            vec!["const config = {".to_string()],
            "{config}"
        );
        let comments = "<p>// 設定</p><p>const a = 1;</p><p>// 送信</p><p>await send();</p>";
        assert_eq!(
            flagged(comments),
            vec!["const a = 1;".to_string()],
            "{comments}"
        );
        let br = "<p>const a = 1;<br>const b = 2;<br>console.log(a + b);</p>";
        assert_eq!(flagged(br), vec!["const a = 1;".to_string()], "{br}");
        let nested = "<ul><li>例:<ul><li>const a = 1;</li><li>const b = 2;</li><li>console.log(a+b);</li></ul></li></ul>";
        assert_eq!(
            flagged(nested),
            vec!["const a = 1;".to_string()],
            "{nested}"
        );
        let in_li =
            "<ul><li><p>const a = 1;</p><p>const b = 2;</p><p>console.log(a+b);</p></li></ul>";
        assert_eq!(flagged(in_li).len(), 1, "{in_li}");
        // コメントと , で終わる行だけでは並びを始めない。
        let neutral = "<p>// 設定</p><p>base: 200,</p><p>cap: 30_000,</p><p>const a = 1;</p>";
        assert!(flagged(neutral).is_empty(), "{neutral}");
    }

    #[test]
    fn keeps_prose_lists_formulas_urls_and_pre() {
        for html in [
            "<p>429 は利用超過、503 は一時的な提供不能。</p><p>Retry-After を尊重する（秒数か日時）。</p><p>基準 200ms、上限 30 秒、最大 5 回。</p>",
            "<p>Revenue grew (Q3).</p><p>Costs fell (Q4)</p><p>Margin = revenue - cost</p><p>See the appendix (p. 4)</p>",
            "<ul><li>for new customers</li><li>for existing customers</li><li>for partners</li></ul>",
            "<ul><li>import customer data</li><li>export monthly report</li><li>return unused licenses</li></ul>",
            "<ol><li>for 文の基本</li><li>while 文の注意点</li><li>if 文のネスト</li></ol>",
            "<ul><li>Azure OpenAI(GPT-4o)</li><li>Amazon Bedrock(Claude)</li><li>Vertex AI(Gemini)</li></ul>",
            "<ul><li>AWS(Amazon Web Services)</li><li>GCP(Google Cloud)</li><li>Azure(Microsoft)</li></ul>",
            "<ul><li>Reduce latency;</li><li>Improve reliability;</li><li>Lower costs;</li></ul>",
            "<ul><li>ARPU = Revenue / Users</li><li>LTV = ARPU * Lifetime</li><li>Margin = Revenue - Cost</li></ul>",
            "<ul><li>staging: https://stg.example.com</li><li>prod: https://example.com</li><li>dev: https://dev.example.com</li></ul>",
            "<p>const base = 200;</p><p>const cap = 30_000;</p><p>上の 2 つを設定で変えられる。</p><p>max = 5</p>",
            "<pre><code>const a = 1;\nconst b = 2;\nconsole.log(a + b);</code></pre>",
            "<ul><li><pre><code>const a = 1;</code></pre></li><li><pre><code>const b = 2;</code></pre></li><li><pre><code>console.log(a + b);</code></pre></li></ul>",
            "<ul><li>手順 1<pre class=\"x\"><code>const a = 1;</code></pre></li><li>手順 2<pre><code>const b = 2;</code></pre></li><li>手順 3<pre><code>run(a, b);</code></pre></li></ul>",
            "<ul><li>Customer data(CRM)</li><li>Sales data(SFA)</li><li>Support logs(Zendesk)</li></ul>",
            "<ul><li>Frontend: Next.js(React)</li><li>Backend: Node.js(Express)</li><li>Infra: aws.amazon.com(Tokyo)</li></ul>",
            "<ul><li>Next.js(React)</li><li>node.js(Express)</li><li>vue.js(Nuxt)</li></ul>",
            "<ul><li>v1.0(2023/04)</li><li>v1.1(2023/10)</li><li>v2.0(2024/04)</li></ul>",
            "<ul><li>FROM siloed data TO shared insight</li><li>FROM manual work TO automation</li><li>FROM guesswork TO evidence</li></ul>",
            "<ul><li>UPDATE 1: pricing</li><li>UPDATE 2: onboarding</li><li>SELECT plan for SMB</li></ul>",
            "<ul><li>$ 9 per user</li><li>$ 19 per team</li><li>$ 49 per org</li></ul>",
            "<ul><li>for SMB</li><li>for enterprise</li><li>for partners</li></ul>",
            "<ul><li>for new customers (SMB)</li><li>for existing customers (ENT)</li><li>if needed (on request)</li></ul>",
            "<ul><li>import customer data (CSV)</li><li>export monthly report (PDF)</li><li>return unused licenses (Q4)</li></ul>",
            "<ul><li>\"Shiki\" v1.0(2025年4月)</li><li>\"Shiki\" v1.1(2025年10月)</li><li>\"Shiki\" v2.0(2026年4月)</li></ul>",
            "<ul><li>Reduce time-to-value;</li><li>Improve self-service;</li><li>Cut cost-to-serve;</li><li>Grow NRR.</li></ul>",
            "<ul><li>Cover APAC/EMEA;</li><li>Cut latency (p95);</li><li>Raise NPS;</li></ul>",
            "<ul><li>FROM 4.2 days TO 1.5 days</li><li>FROM 12% TO 3.5% churn</li><li>FROM 5 tools TO 1 platform</li></ul>",
            "<ul><li>for 10+ seats: 15% off</li><li>for 100+ seats: 25% off</li><li>for 1000+ seats: custom</li></ul>",
            "<ul><li>for SMB:<ul><li>Self-serve</li></ul></li><li>for Enterprise:<ul><li>Sales-led</li></ul></li><li>for Partners:<ul><li>Co-sell</li></ul></li></ul>",
            "<ul><li>kickoff (Apr 1)</li><li>pilot (May 15)</li><li>rollout (Jul 1)</li></ul>",
            "<ul><li>kickoff(Apr 1)</li><li>pilot(May 15)</li><li>rollout(Jul 1)</li></ul>",
            "<ul><li>p50 = 80ms</li><li>p95 = 250ms</li><li>p99 = 600ms</li></ul>",
            "<ul><li>v1.0 = MVP</li><li>v1.1 = SSO</li><li>v2.0 = API</li></ul>",
            "<ul><li>import CSV</li><li>export PDF</li><li>return policy</li></ul>",
            "<ul><li>import data</li><li>export reports</li><li>return results</li></ul>",
            "<ul><li>import customer data;</li><li>export monthly report;</li><li>return unused licenses;</li></ul>",
            "<ul><li>import data;</li><li>export reports;</li><li>return results;</li></ul>",
            "<ol><li>SELECT your plan</li><li>SELECT your region</li><li>SELECT your payment method</li></ol>",
            "<ol><li>SELECT plan</li><li>SELECT region</li><li>SELECT payment</li></ol>",
            "<ul><li>status: active;</li><li>owner: sales;</li><li>region: global;</li></ul>",
            "<ul><li>plan: Pro;</li><li>seats: 50;</li><li>term: annual;</li></ul>",
            "<ul><li>revenue = price * quantity</li><li>profit = revenue - cost</li><li>margin = profit / revenue</li></ul>",
            "<p>price = 1200</p><p>quantity = 30</p><p>revenue = price * quantity</p>",
            "<ol><li>import data</li><li>export reports</li><li>return results</li><li>delete drafts</li></ol>",
            "<ul><li>with partners in APAC</li><li>with resellers in EMEA</li><li>class A shares only</li></ul>",
            // 別の親の段落は続けて数えない（段組の各段の 1 行ずつ）。
            "<div><p>const a = 1;</p></div><div><p>const b = 2;</p></div><div><p>const c = 3;</p></div>",
        ] {
            assert!(flagged(html).is_empty(), "{html}");
        }
    }

    #[test]
    fn empty_paragraphs_do_not_break_the_run_and_prose_does() {
        let gap =
            "<p>const a = 1;</p><p></p><p>const b = 2;</p><p><br></p><p>console.log(a + b);</p>";
        assert_eq!(flagged(gap).len(), 1, "{gap}");
        let broken = "<p>const a = 1;</p><p>const b = 2;</p><p>ここで値を足す。</p><p>console.log(a + b);</p><p>const c = 3;</p>";
        assert!(flagged(broken).is_empty(), "{broken}");
        let after = "<p>例を示す。</p><p>const a = 1;</p><p>const b = 2;</p><p>}</p>";
        assert_eq!(flagged(after), vec!["const a = 1;".to_string()]);
        // 文で切れた後に、別の並びが続けば別に数える。
        let two = "<p>const a = 1;</p><p>const b = 2;</p><p>}</p><p>次に送る。</p><p>await send();</p><p>await log();</p><p>}</p>";
        assert_eq!(flagged(two).len(), 2, "{two}");
    }

    #[test]
    fn new_problems_skip_runs_already_in_the_deck() {
        let deck = serde_json::json!({ "slides": [{ "html": R591 }] }).to_string();
        let found = code_problems([("ops の 1 番目".to_string(), R591)]);
        assert!(new_code_problems(found.clone(), &deck).is_empty());
        let twice = code_problems([
            ("ops の 1 番目".to_string(), R591),
            ("ops の 2 番目".to_string(), R591),
        ]);
        assert_eq!(new_code_problems(twice, &deck).len(), 1);
        assert_eq!(new_code_problems(found, "not json").len(), 1);
        assert!(reject_code_lines(&[]).is_ok());
        let many: CodeProblems = (0..5)
            .map(|i| (format!("{i} 枚目"), "const a = 1;".to_string()))
            .collect();
        let Err(ToolError::Invalid(m)) = reject_code_lines(&many) else {
            panic!("差し戻す");
        };
        assert!(m.contains("ほか 2 個"), "{m}");
        assert!(m.contains("コードでなければ"), "{m}");
    }
}
