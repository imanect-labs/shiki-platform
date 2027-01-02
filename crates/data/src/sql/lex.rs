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

/// 項の後にあるとき、次に項が来る語（演算子と、句の始まり）。
const OPERAND_FOLLOWS: &[&str] = &[
    "AND", "OR", "XOR", "NOT", "IN", "IS", "LIKE", "ILIKE", "RLIKE", "REGEXP", "TO", "ESCAPE",
    "BETWEEN", "OVERLAPS", "DIV", "COLLATE", "CASE", "WHEN", "THEN", "ELSE", "SELECT", "FROM",
    "JOIN", "ON", "USING", "WHERE", "BY", "HAVING", "QUALIFY", "LIMIT", "OFFSET", "VALUES", "AS",
];

/// 括弧の種類。
#[derive(PartialEq)]
enum Open {
    /// 式の括弧（演算子・カンマ・括弧の後）。
    Plain,
    Function,
    /// 演算子を書く `OPERATOR(…)`。
    Operator,
    /// 予約語（`NOT (`・`IN (` など）の後と、副問い合わせ。
    Reserved,
    /// `別名.not AND (` など。パーサは `NOT AND(…)` とも読むので、予約語の 2 段分に数える。
    Reread,
}

impl Open {
    /// 予約語の後の括弧として数える段数。
    fn reserved(&self) -> usize {
        match self {
            Open::Reserved => 1,
            Open::Reread => 2,
            Open::Plain | Open::Function | Open::Operator => 0,
        }
    }
}

/// `Reserved` の入れ子の上限。
pub(crate) const MAX_RESERVED_DEPTH: usize = 10;

/// 引用符の無い語が `words` のどれかか（大文字小文字は区別しない）。
fn is_word(t: Option<&Token>, words: &[&str]) -> bool {
    matches!(t, Some(Token::Word(w)) if w.quote_style.is_none()
        && words.iter().any(|k| w.value.eq_ignore_ascii_case(k)))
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

/// 比較の記号か。
fn is_comparison(t: Option<&Token>) -> bool {
    matches!(
        t,
        Some(
            Token::Eq
                | Token::DoubleEq
                | Token::Neq
                | Token::Lt
                | Token::LtEq
                | Token::Gt
                | Token::GtEq
        )
    )
}

/// `words[i]` の次に項（列・リテラルなど）が来るか。`want` と `prev_wanted` は、`words[i]` とその 1 つ前の語が項の
/// 来る所にあるか、`in_open` はいちばん内側の括弧の種類。
///
/// sqlparser は `AND`・`OR` も、項が来る所にあれば列や関数の名前として読む。演算子かどうかは、先頭から順に読んだ
/// ときの位置で決まる（`1 = and AND (` の 1 つ目の `and` は列、2 つ目は演算子）。
fn operand_follows(
    want: bool,
    prev_wanted: bool,
    words: &[&Token],
    i: usize,
    in_open: Option<&Open>,
) -> bool {
    let back = |n: usize| i.checked_sub(n).map(|j| words[j]);
    let (t, prev) = (words[i], back(1));
    let is = |names: &[&str]| is_word(Some(t), names);
    match t {
        Token::Word(w) if w.quote_style.is_some() || prev == Some(&Token::Period) => false,
        // 項の前に付く語と、問い合わせの始まり。ほかは、予約語と同じ名前でも列。
        Token::Word(_) if want => {
            // `1 = not AND amount = 1` の not は列（`not AND (` は、パーサが関数 AND の否定と読む）。
            let named_not = is(&["NOT"])
                && is_comparison(prev)
                && is_word(words.get(i + 1).copied(), &["AND", "OR"])
                && words.get(i + 2) != Some(&&Token::LParen);
            (is(&["NOT", "CASE", "INTERVAL"]) && !named_not)
                // 修飾語なのは `SELECT DISTINCT` と `COUNT(DISTINCT …)` の所だけ（`1 = distinct` は列）。
                || (is(&["DISTINCT", "ALL"])
                    && (is_word(prev, &["SELECT"])
                        || (prev == Some(&Token::LParen) && in_open == Some(&Open::Function))))
                // `a NOT LIKE` の NOT は演算子の一部（`NOT like = 1` の like は列）。
                || (!prev_wanted
                    && is_word(prev, &["NOT"])
                    && is(&["LIKE", "ILIKE", "RLIKE", "REGEXP", "IN", "BETWEEN"]))
                || (is(&["ANY"]) && is_word(prev, &["LIKE", "ILIKE"]))
                || (is(&["SELECT"])
                    && matches!(prev, None | Some(Token::LParen | Token::SemiColon)))
        }
        // `AT TIME ZONE` は 3 語で 1 つの演算子。
        Token::Word(_) => {
            is(OPERAND_FOLLOWS)
                || (is(&["ZONE"]) && is_word(prev, &["TIME"]) && is_word(back(2), &["AT"]))
        }
        // `*`（全部の列）か、掛け算。
        Token::Mul => !want,
        // 項の後の `!` は階乗で、その後は演算子。
        Token::ExclamationMark => want,
        Token::RParen
        | Token::RBracket
        | Token::RBrace
        | Token::Number(..)
        | Token::Char(_)
        | Token::Placeholder(_)
        | Token::SingleQuotedString(_)
        | Token::DoubleQuotedString(_)
        | Token::TripleSingleQuotedString(_)
        | Token::TripleDoubleQuotedString(_)
        | Token::DollarQuotedString(_)
        | Token::NationalStringLiteral(_)
        | Token::EscapedStringLiteral(_)
        | Token::UnicodeStringLiteral(_)
        | Token::HexStringLiteral(_)
        | Token::SingleQuotedByteStringLiteral(_)
        | Token::DoubleQuotedByteStringLiteral(_) => false,
        _ => true,
    }
}

/// 型の名前の 2 語目以降に来る語（`TIMESTAMP WITH TIME ZONE '…'`・`CHARACTER VARYING 'x'` など）。
const TYPE_WORDS: &[&str] = &[
    "WITH",
    "WITHOUT",
    "TIME",
    "ZONE",
    "PRECISION",
    "VARYING",
    "LARGE",
    "OBJECT",
    "SIGNED",
    "UNSIGNED",
    "INTEGER",
];

/// 演算子と同じ名前の列のうち、`NOT` の後ではパーサが `名前 NOT LIKE …` とも読むもの。
const NEGATED_WORDS: &[&str] = &[
    "LIKE", "ILIKE", "RLIKE", "REGEXP", "IN", "BETWEEN", "SIMILAR",
];

/// `tail` の `n` 番目から始まるリテラル（`parse.rs` の `lit` が受け付ける形）の、次の位置。
fn after_literal(tail: &[&Token], mut n: usize) -> Option<usize> {
    let word = |n: usize, names: &[&str]| is_word(tail.get(n).copied(), names);
    let mut open = 0usize;
    while let Some(Token::LParen | Token::Minus) = tail.get(n) {
        open += usize::from(tail[n] == &Token::LParen);
        n += 1;
    }
    // 型の名前（`TIMESTAMP(3) WITH TIME ZONE '…'` など）。
    if matches!(tail.get(n), Some(Token::Word(_)))
        && !word(n, &["TRUE", "FALSE", "NULL"])
        && !word(n, NEGATED_WORDS)
    {
        n += 1;
        while word(n, TYPE_WORDS)
            || matches!(
                tail.get(n),
                Some(
                    Token::LParen
                        | Token::RParen
                        | Token::LBracket
                        | Token::RBracket
                        | Token::Comma
                        | Token::Number(..)
                )
            )
        {
            n += 1;
        }
        if !matches!(tail.get(n), Some(Token::SingleQuotedString(_))) {
            return None;
        }
    } else if !(word(n, &["TRUE", "FALSE", "NULL"])
        || matches!(
            tail.get(n),
            Some(Token::Number(..) | Token::SingleQuotedString(_))
        ))
    {
        return None;
    }
    let end = n + 1 + open;
    let closed = tail.get(n + 1..end)?.iter().all(|t| **t == Token::RParen);
    closed.then_some(end)
}

/// `列` の後に続く `tail` が、比較・`IS NULL`・`IN (…)`・`LIKE`・`BETWEEN` の条件の形か。
fn is_condition_tail(tail: &[&Token]) -> bool {
    let word = |n: usize, names: &[&str]| is_word(tail.get(n).copied(), names);
    if is_comparison(tail.first().copied()) {
        return true;
    }
    if word(0, &["IS"]) {
        return word(
            1 + usize::from(word(1, &["NOT"])),
            &["NULL", "TRUE", "FALSE"],
        );
    }
    let n = usize::from(word(0, &["NOT"]));
    if word(n, &["BETWEEN"]) {
        return after_literal(tail, n + 1)
            .is_some_and(|m| word(m, &["AND"]) && after_literal(tail, m + 1).is_some());
    }
    (word(n, &["IN"]) && tail.get(n + 1) == Some(&&Token::LParen))
        || (word(n, &["LIKE", "ILIKE"]) && after_literal(tail, n + 1).is_some())
}

/// 構造化データの SQL で使う形だけで式を読めているか。読めない構文（`COLLATE`・`OPERATOR(…)`・階乗など）が混じると、
/// 次に項が来るかを読み違えることがあるので、続く `AND (`・`OR (` の入れ子を予約語と同じ段数までにする。
fn is_plain_expr(want: bool, prev_wanted: bool, words: &[&Token], i: usize) -> bool {
    let back = |n: usize| i.checked_sub(n).map(|j| words[j]);
    let (t, prev) = (words[i], back(1));
    match t {
        Token::Word(w) if w.quote_style.is_some() => true,
        // `別名.case NOT IN (…)` は、パーサが CASE の続きとしても読む。
        Token::Word(_) if prev == Some(&Token::Period) => {
            !(is_word(Some(t), &["CASE"]) && is_word(words.get(i + 1).copied(), &["NOT", "IN"]))
        }
        Token::Word(_) if want => {
            let next = words.get(i + 1).copied();
            // `NOT like …` は、パーサが `名前 NOT LIKE …` とも読む。後ろが条件の形なら、そこで読み終わる。
            let negated = prev_wanted
                && !is_condition_tail(&words[i + 1..])
                && is_word(prev, &["NOT"])
                && is_word(Some(t), NEGATED_WORDS);
            !(negated
                // INTERVAL の値は、パーサの再帰がスタックを守らずに深くなる。
                || is_word(Some(t), &["CASE", "INTERVAL"])
                || is_word(Some(t), &["OPERATOR"]) && next == Some(&Token::LParen))
        }
        Token::Word(_) => {
            is_word(
                Some(t),
                &["AND", "OR", "NOT", "IS", "IN", "LIKE", "ILIKE", "BETWEEN"],
            ) || is_word(Some(t), TYPE_WORDS)
        }
        // `INT[] '{1}'`・`INT[3] '{1,2,3}'` の括弧。
        Token::RBracket => {
            prev == Some(&Token::LBracket)
                || matches!(prev, Some(Token::Number(..))) && back(2) == Some(&Token::LBracket)
        }
        Token::Number(..)
        | Token::SingleQuotedString(_)
        | Token::LParen
        | Token::RParen
        | Token::Comma
        | Token::Period
        | Token::Plus
        | Token::Minus
        | Token::Eq
        | Token::DoubleEq
        | Token::Neq
        | Token::Lt
        | Token::LtEq
        | Token::Gt
        | Token::GtEq => true,
        // `COUNT(*)` と、項の間の掛け算・割り算。
        Token::Mul => !want || prev == Some(&Token::LParen),
        Token::Div | Token::Mod => !want,
        _ => false,
    }
}

/// `words[i]` の括弧の種類。`prev_wanted` は 1 つ前の語が項の来る所にあるか、`plain` はここまでの式を読めたか
/// （[`is_plain_expr`]）。
fn open_kind(words: &[&Token], i: usize, prev_wanted: bool, plain: bool) -> Open {
    let back = |n: usize| i.checked_sub(n).map(|j| words[j]);
    let prev = back(1);
    if !matches!(prev, Some(Token::Word(_))) {
        return Open::Plain;
    }
    if !is_word(prev, STRUCTURAL) {
        return if !prev_wanted && is_word(prev, &["OPERATOR"]) {
            Open::Operator
        } else {
            Open::Function
        };
    }
    if !is_word(prev, &["AND", "OR"]) {
        return Open::Reserved;
    }
    // 演算子の AND / OR の後は式の括弧。項が来る所の AND / OR は、関数の名前。
    if prev_wanted {
        Open::Function
    } else if is_word(back(2), &["CASE", "NOT", "INTERVAL"]) && back(3) == Some(&Token::Period) {
        Open::Reread
    } else if plain {
        Open::Plain
    } else {
        Open::Reserved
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
    // 開いている括弧の種類と、括弧の外の `dots`・`plain`。
    let mut stack: Vec<(Open, usize, bool)> = Vec::new();
    let mut reserved = 0usize;
    let mut cases = 0usize;
    let mut intervals = 0usize;
    let mut dots = 0usize;
    let mut fn_depth = 0usize;
    // いまの式（句・括弧の区切りごと）を、知っている形だけで読めているか。
    let mut plain = true;
    // この語が、項の来る所にあるか。
    let mut want = true;
    // 1 つ前の語が、項の来る所にあったか。
    let mut prev_wanted = true;
    let mut types = TypeDepth::default();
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
        let mut closed_operator = false;
        match &t.token {
            Token::LParen | Token::LBracket | Token::LBrace => {
                let kind = open_kind(&words, i, prev_wanted, plain);
                let is_fn = kind == Open::Function;
                reserved += kind.reserved();
                stack.push((kind, dots, plain));
                dots = 0;
                plain = true;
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
                if let Some((o @ Open::Plain, ..)) = stack.last_mut() {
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
                if let Some((kind, outer, outer_plain)) = stack.pop() {
                    dots = outer;
                    plain = outer_plain;
                    reserved -= kind.reserved();
                    fn_depth -= usize::from(kind == Open::Function);
                    closed_operator = kind == Open::Operator;
                }
            }
            // 式はカンマをまたがない。
            Token::Comma => intervals = 0,
            _ => {}
        }
        if !want && stack.is_empty() && word(Some(&t.token), &["WHERE", "HAVING", "ON"]) {
            plain = true;
        } else {
            plain = plain && is_plain_expr(want, prev_wanted, &words, i);
        }
        let before_wanted = std::mem::replace(&mut prev_wanted, want);
        // `OPERATOR(…)` は閉じた後に項が来る。
        want = closed_operator
            || operand_follows(
                want,
                before_wanted,
                &words,
                i,
                stack.last().map(|(kind, ..)| kind),
            );
    }
    Ok(())
}
