//! 字句の段階の検査（パーサへ渡す前・data-platform §16.1.1）。

use sqlparser::tokenizer::{Token, TokenWithSpan};

use super::parse::{loc, read_only, unsupported};
use crate::query::limits::QueryLimits;
use crate::query::reject::QueryRejection;

type R<T> = Result<T, QueryRejection>;

/// 括弧の直前にあっても、関数の呼び出しとはみなさない語。
const STRUCTURAL: &[&str] = &[
    "AND",
    "OR",
    "NOT",
    "IN",
    "EXISTS",
    "ON",
    "WHERE",
    "HAVING",
    "BY",
    "SELECT",
    "FROM",
    "JOIN",
    "AS",
    "BETWEEN",
    "IS",
    "LIKE",
    "ILIKE",
    "WHEN",
    "THEN",
    "ELSE",
    "CASE",
    "VALUES",
    "ALL",
    "ANY",
    "SOME",
    "USING",
    "LIMIT",
    "OFFSET",
    "OVER",
    "FILTER",
    "WITHIN",
    "ROW",
    "ROWS",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "DISTINCT",
    "END",
    "ASC",
    "DESC",
    "LATERAL",
    "TABLE",
    "INTO",
    "SET",
    "RETURNING",
    "WITH",
    "AND",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "CROSS",
    "OUTER",
    "NATURAL",
];

/// 括弧の種類。
#[derive(PartialEq)]
enum Open {
    /// 式の括弧（演算子・カンマ・括弧の後）。
    Plain,
    Function,
    /// 予約語（`NOT (`・`IN (` など）の後と、副問い合わせ。
    Reserved,
}

/// `Reserved` の入れ子の上限。
pub(crate) const MAX_RESERVED_DEPTH: usize = 10;

/// 引用符の無い語が `words` のどれかか（大文字小文字は区別しない）。
fn is_word(t: Option<&Token>, words: &[&str]) -> bool {
    matches!(t, Some(Token::Word(w)) if w.quote_style.is_none()
        && words.iter().any(|k| w.value.eq_ignore_ascii_case(k)))
}

/// この語の次に項（列・リテラルなど）が来るか。
fn expects_operand(t: Option<&Token>) -> bool {
    match t {
        None
        | Some(
            Token::LParen
            | Token::LBracket
            | Token::LBrace
            | Token::Comma
            | Token::Colon
            | Token::DoubleColon
            | Token::Period
            | Token::Plus
            | Token::Minus
            | Token::Mul
            | Token::Div
            | Token::Mod
            | Token::StringConcat
            | Token::Eq
            | Token::DoubleEq
            | Token::Neq
            | Token::Lt
            | Token::LtEq
            | Token::Gt
            | Token::GtEq,
        ) => true,
        t => is_word(
            t,
            &["SELECT", "WHERE", "HAVING", "ON", "BY", "AND", "OR", "NOT"],
        ),
    }
}

/// `<` で書く型の入れ子の深さの上限。
pub(crate) const MAX_TYPE_DEPTH: usize = 16;

/// 型の入れ子（`ARRAY<…>` / `STRUCT<…>`）。`<` は比較にも使うので、型の続きになり得る所だけを数える。
#[derive(Default)]
struct TypeDepth {
    /// 開いている `<` ごとに、項目を並べられる型（`STRUCT`）か。
    open: Vec<bool>,
    /// いちばん内側の括弧を開いたときの `open` の長さ。
    base: usize,
    /// 開いている括弧ごとの、括弧の外の `base`。
    outer: Vec<usize>,
}

impl TypeDepth {
    /// `i` 番目の語まで読んだときの深さ。
    fn step(&mut self, words: &[&Token], i: usize) -> usize {
        let back = |n: usize| i.checked_sub(n).map(|j| words[j]);
        let opens = |t: Option<&Token>| matches!(t, Some(Token::Lt | Token::LParen | Token::Comma));
        match words[i] {
            Token::LParen | Token::LBracket | Token::LBrace => {
                self.outer.push(self.base);
                self.base = self.open.len();
            }
            Token::RParen | Token::RBracket | Token::RBrace => {
                self.open.truncate(self.base);
                self.base = self.outer.pop().unwrap_or_default();
            }
            // `別名.array < 値` は列の比較。
            Token::Lt
                if is_word(back(1), &["ARRAY", "STRUCT"]) && back(2) != Some(&Token::Period) =>
            {
                // 直前が型の中（`<`・`(`・`,` か、その後の項目の名前）でなければ、新しい型の始まり。
                let nested = opens(back(2))
                    || back(2) == Some(&Token::Colon)
                    || (matches!(back(2), Some(Token::Word(_))) && opens(back(3)));
                if !nested {
                    self.open.truncate(self.base);
                }
                self.open.push(is_word(back(1), &["STRUCT"]));
            }
            // 型を並べられるのは `STRUCT` の中だけ（`array < a, array < b` は比較の並び）。
            Token::Comma => {
                while self.open.len() > self.base && self.open.last() == Some(&false) {
                    self.open.pop();
                }
            }
            Token::Gt => self.close(1),
            Token::ShiftRight => self.close(2),
            // 値や演算子は型の中に来ない。
            Token::Number(..)
            | Token::SingleQuotedString(_)
            | Token::Eq
            | Token::Neq
            | Token::Plus
            | Token::Minus
            | Token::Mul
            | Token::Div => self.open.truncate(self.base),
            _ => {}
        }
        self.open.len()
    }

    fn close(&mut self, n: usize) {
        let len = self.open.len().saturating_sub(n).max(self.base);
        self.open.truncate(len);
    }
}

/// 問い合わせの始まりの位置を括弧ごとに追い、更新の文（`INSERT`・`UPDATE`・`DELETE`・`MERGE`）を見つける。
struct Writes {
    /// 括弧ごとの、文が始まる位置と、`WITH` の後の本体を待っているか。問い合わせの括弧でなければ `None`。
    levels: Vec<Option<(usize, bool)>>,
}

impl Writes {
    fn new() -> Self {
        Writes {
            levels: vec![Some((0, false))],
        }
    }

    /// `i` 番目の語で更新の文だと分かったら、その文の始まりの位置。
    fn step(&mut self, words: &[&Token], i: usize) -> Option<usize> {
        let back = |n: usize| i.checked_sub(n).map(|j| words[j]);
        let t = Some(words[i]);
        match words[i] {
            Token::LParen => {
                // `TRIM(delete FROM …)` のような関数の引数は問い合わせではない。
                let query = !matches!(back(1), Some(Token::Word(_)))
                    || is_word(
                        back(1),
                        &["AS", "MATERIALIZED", "EXISTS", "IN", "ANY", "ALL", "SOME"],
                    );
                self.levels.push(query.then_some((i + 1, false)));
                return None;
            }
            Token::RParen => {
                if self.levels.len() > 1 {
                    self.levels.pop();
                }
                return None;
            }
            _ => {}
        }
        let Some(Some((start, in_with))) = self.levels.last_mut() else {
            return None;
        };
        if *start == i && is_word(t, &["WITH"]) {
            *in_with = true;
        } else if *in_with && back(1) == Some(&Token::RParen) {
            // CTE の並びが終わった所が本体の始まり。
            if is_word(t, &["INSERT", "UPDATE", "DELETE", "MERGE"]) {
                (*start, *in_with) = (i, false);
            } else if is_word(t, &["SELECT", "VALUES", "FROM"]) {
                *in_with = false;
            }
        }
        let head = words.get(*start).copied();
        let start = *start;
        let write = match i.checked_sub(start) {
            Some(1) => {
                (is_word(head, &["INSERT", "MERGE"]) && is_word(t, &["INTO"]))
                    || (is_word(head, &["DELETE"]) && is_word(t, &["FROM"]))
            }
            // `UPDATE 表 [別名] SET`（`update AND …` のような式は除く）。
            Some(n) if n >= 2 => {
                is_word(head, &["UPDATE"])
                    && is_word(t, &["SET"])
                    && matches!(words[start + 1], Token::Word(_))
                    && !is_word(
                        Some(words[start + 1]),
                        &["AND", "OR", "IS", "IN", "NOT", "LIKE", "ILIKE", "BETWEEN"],
                    )
            }
            _ => false,
        };
        write.then_some(start)
    }
}

/// 括弧の入れ子と関数呼び出しの入れ子を字句の段階で数える（パーサへ渡す前・§16.1.1）。
///
/// sqlparser は関数呼び出しの入れ子や再帰上限付近の入れ子で投機的解析の後戻りが指数的に増える
/// （`lower(lower(…))` の 16 段で数百 ms）。部分集合では関数（集計）は入れ子にならないので、関数の
/// 入れ子は字句の段階で拒否し、予約語の後の括弧の入れ子は少なめに、括弧の入れ子は `max_ast_depth` で切る。
pub(crate) fn nesting(tokens: &[TokenWithSpan], l: &QueryLimits) -> R<()> {
    let too_nested = || {
        QueryRejection::limit("max_ast_depth", MAX_RESERVED_DEPTH as u64).hint(
            "NOT・IN などの後の括弧、副問い合わせ、`.` でつないだ名前の入れ子を減らしてください",
        )
    };
    // 開いている括弧の種類と、括弧の外の `dots`。
    let mut stack: Vec<(Open, usize)> = Vec::new();
    let mut reserved = 0usize;
    let mut cases = 0usize;
    let mut intervals = 0usize;
    let mut dots = 0usize;
    let mut fn_depth = 0usize;
    let mut types = TypeDepth::default();
    let mut writes = Writes::new();
    let word = is_word;
    let tokens: Vec<&TokenWithSpan> = tokens
        .iter()
        .filter(|t| !matches!(t.token, Token::Whitespace(_) | Token::EOF))
        .collect();
    let words: Vec<&Token> = tokens.iter().map(|t| &t.token).collect();
    for (i, t) in tokens.iter().enumerate() {
        let back = |n: usize| i.checked_sub(n).map(|j| words[j]);
        let (prev, before) = (back(1), back(2));
        // `INTERVAL` の値がさらに式のときと、`.` でつないだ名前も段に数える（`別名.interval` は列）。
        let nests = matches!(t.token, Token::Plus | Token::Minus | Token::Tilde)
            || word(Some(&t.token), &["INTERVAL"]);
        if nests && word(prev, &["INTERVAL"]) && before != Some(&Token::Period) {
            intervals += 1;
        }
        dots = match (&t.token, prev) {
            (Token::Period, _) => dots + 1,
            // `a[1].b` のように、括弧の後にも名前が続く。
            (Token::LParen | Token::LBracket | Token::LBrace, _) | (_, Some(Token::Period)) => dots,
            _ => 0,
        };
        if intervals.max(dots) > MAX_RESERVED_DEPTH {
            return Err(too_nested());
        }
        let opening = matches!(t.token, Token::LParen | Token::LBracket | Token::LBrace);
        if stack.len() + usize::from(opening) > l.max_ast_depth {
            return Err(l.depth());
        }
        if types.step(&words, i) > MAX_TYPE_DEPTH {
            return Err(
                QueryRejection::limit("max_ast_depth", MAX_TYPE_DEPTH as u64)
                    .hint("`<` で書く型の入れ子を減らしてください"),
            );
        }
        if let Some(start) = writes.step(&words, i) {
            return Err(read_only(loc(tokens[start].span.start)));
        }
        match &t.token {
            Token::LParen | Token::LBracket | Token::LBrace => {
                let kind = match prev {
                    Some(Token::Word(_)) if !word(prev, STRUCTURAL) => Open::Function,
                    // 左の項に続く AND / OR は演算子にしかならない。
                    Some(Token::Word(_))
                        if !expects_operand(before) && word(prev, &["AND", "OR"]) =>
                    {
                        Open::Plain
                    }
                    Some(Token::Word(_)) => Open::Reserved,
                    _ => Open::Plain,
                };
                let is_fn = kind == Open::Function;
                reserved += usize::from(kind == Open::Reserved);
                stack.push((kind, dots));
                dots = 0;
                if reserved > MAX_RESERVED_DEPTH {
                    return Err(too_nested());
                }
                if is_fn {
                    fn_depth += 1;
                    if fn_depth > 1 {
                        return Err(unsupported(
                            "関数の入れ子（関数の引数の中の関数）は使えません",
                            loc(t.span.start),
                        ));
                    }
                }
            }
            w if word(Some(w), &["SELECT"]) && prev == Some(&Token::LParen) => {
                if let Some((o @ Open::Plain, _)) = stack.last_mut() {
                    *o = Open::Reserved;
                    reserved += 1;
                }
                if reserved > MAX_RESERVED_DEPTH {
                    return Err(too_nested());
                }
            }
            // `別名.case` は列。
            w if word(Some(w), &["CASE"]) && prev != Some(&Token::Period) => {
                cases += 1;
                if cases > 1 {
                    return Err(unsupported("CASE は使えません", loc(t.span.start)));
                }
            }
            Token::RParen | Token::RBracket | Token::RBrace => {
                if let Some((kind, outer)) = stack.pop() {
                    dots = outer;
                    match kind {
                        Open::Function => fn_depth -= 1,
                        Open::Reserved => reserved -= 1,
                        Open::Plain => {}
                    }
                }
            }
            // 式はカンマをまたがない。
            Token::Comma => intervals = 0,
            _ => {}
        }
    }
    Ok(())
}
