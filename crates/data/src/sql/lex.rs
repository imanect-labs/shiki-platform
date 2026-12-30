//! 字句の段階の検査（パーサへ渡す前・data-platform §16.1.1）。

use sqlparser::tokenizer::{Token, TokenWithSpan};

use super::parse::{loc, unsupported};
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
const MAX_RESERVED_DEPTH: usize = 10;

/// 括弧の入れ子と関数呼び出しの入れ子を字句の段階で数える（パーサへ渡す前・§16.1.1）。
///
/// sqlparser は関数呼び出しの入れ子や再帰上限付近の入れ子で投機的解析の後戻りが指数的に増える
/// （`lower(lower(…))` の 16 段で数百 ms）。部分集合では関数（集計）は入れ子にならないので、関数の
/// 入れ子は字句の段階で拒否し、予約語の後の括弧の入れ子は少なめに、括弧と `<` で書く型の入れ子は `max_ast_depth` で切る。
pub(crate) fn nesting(tokens: &[TokenWithSpan], l: &QueryLimits) -> R<()> {
    let too_nested = || {
        l.depth().hint(format!(
            "NOT・IN などの後の括弧、副問い合わせ、`.` でつないだ名前の入れ子は {MAX_RESERVED_DEPTH} 段までです。入れ子を減らしてください"
        ))
    };
    // 開いている括弧の種類と、括弧の外の `dots`。
    let mut stack: Vec<(Open, usize)> = Vec::new();
    let mut reserved = 0usize;
    let mut cases = 0usize;
    let mut intervals = 0usize;
    let mut dots = 0usize;
    let mut fn_depth = 0usize;
    // `ARRAY<…>` / `STRUCT<…>` の開き。閉じは比較の `>` と区別できないので、戻さずに数える。
    let mut typed = 0usize;
    let word = |t: Option<&Token>, words: &[&str]| matches!(t, Some(Token::Word(w)) if w.quote_style.is_none() && words.iter().any(|k| w.value.eq_ignore_ascii_case(k)));
    let mut prev: Option<&Token> = None;
    let mut after_operand = false;
    let mut after_dot = false;
    for t in tokens {
        if matches!(t.token, Token::Whitespace(_) | Token::EOF) {
            continue;
        }
        // `INTERVAL` の値が式のときと、`.` でつないだ名前も段に数える（`別名.interval` は列）。
        let value = matches!(t.token, Token::Number(..) | Token::SingleQuotedString(_));
        if word(prev, &["INTERVAL"]) && !after_dot && !value {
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
        match &t.token {
            Token::LParen | Token::LBracket | Token::LBrace => {
                let kind = match prev {
                    Some(Token::Word(_)) if !word(prev, STRUCTURAL) => Open::Function,
                    // 左の項に続く AND / OR は演算子にしかならない。
                    Some(Token::Word(_)) if after_operand && word(prev, &["AND", "OR"]) => {
                        Open::Plain
                    }
                    Some(Token::Word(_)) => Open::Reserved,
                    _ => Open::Plain,
                };
                let is_fn = kind == Open::Function;
                reserved += usize::from(kind == Open::Reserved);
                stack.push((kind, dots));
                dots = 0;
                if stack.len() + typed > l.max_ast_depth {
                    return Err(l.depth());
                }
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
            Token::Lt if word(prev, &["ARRAY", "STRUCT"]) => {
                typed += 1;
                if stack.len() + typed > l.max_ast_depth {
                    return Err(l.depth());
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
        // この語の左が項の終わり（列・リテラル・閉じ括弧）か。
        after_operand = match prev {
            Some(Token::Word(_)) => !word(prev, STRUCTURAL),
            Some(
                Token::Number(..)
                | Token::SingleQuotedString(_)
                | Token::RParen
                | Token::RBracket
                | Token::RBrace,
            ) => true,
            _ => false,
        };
        after_dot = prev == Some(&Token::Period);
        prev = Some(&t.token);
    }
    Ok(())
}
