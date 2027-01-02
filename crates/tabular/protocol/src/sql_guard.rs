//! SQL の読み取り専用検証（Task 11P.7・PIT-39）。
//!
//! **多層防御**:
//! 1. sqlparser で構文解析し、**ちょうど 1 文かつ `Statement::Query`（SELECT/WITH/VALUES）**
//!    のみを許可する。DDL/DML・ATTACH・PRAGMA・COPY・INSTALL・LOAD・SET・CALL 等は
//!    それぞれ別の `Statement` 変種になるため、この 1 条件で全て弾ける（fail-closed）。
//! 2. 生 SQL に対し、ファイルシステム/ネットワークに到達し得る**関数呼び出しの denylist**
//!    （`read_csv(` 等）を拒否する。実行系の最終防壁はランナーの `enable_external_access=false`
//!    だが、そこへ届く前に拒否して多層化する。
//!
//! 構文解析の前に、SQL の長さ・語数・入れ子の深さが上限（[`MAX_SQL_BYTES`]・[`MAX_SQL_TOKENS`]・[`MAX_SQL_DEPTH`]）に
//! 収まるかを確かめる。値は構造化データの SQL の上限（`data` クレートの `query::limits`・data-platform §16.1.1）と同じ。
//!
//! ランナー側テーブル名は常に `data`。ユーザーは `SELECT ... FROM data ...` を書く。
//!
//! 検証は api の側（`tabular::sql_guard::validate_read_only` が [`SqlRejected`] を `TabularError::SqlRejected` に
//! 写す）で行い、ランナーは SQL が読む表の名前（[`table_names`]）だけを使う（GAP-95）。

use std::ops::ControlFlow;

use sqlparser::ast::{Query, Select, Statement, Visit, Visitor};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, TokenWithSpan, Tokenizer};

/// SQL の長さの上限（受け取った文字列のバイト数）。
pub const MAX_SQL_BYTES: usize = 64 * 1024;
/// SQL の語数の上限（空白と注釈は数えない）。
pub const MAX_SQL_TOKENS: usize = 4_096;
/// SQL の入れ子の深さの上限（括弧の入れ子と、`CASE` の入れ子のそれぞれ）。
pub const MAX_SQL_DEPTH: usize = 32;

/// SQL が読み取り専用の決まりに合わない理由（利用者向けの文言）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlRejected(pub String);

impl std::fmt::Display for SqlRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SqlRejected {}

/// 入れ子を少なめに抑える構文の深さの上限（[`HEAVY_WORDS`]）。
const MAX_HEAVY_DEPTH: usize = 10;

/// 直後の括弧の入れ子を [`MAX_HEAVY_DEPTH`] までにする語（型の構築・型変換など。普通の SQL では深くならない）。
const HEAVY_WORDS: &[&str] = &[
    "ARRAY",
    "CAST",
    "CEIL",
    "CONVERT",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "EXTRACT",
    "FLOOR",
    "INTERVAL",
    "LOCALTIME",
    "LOCALTIMESTAMP",
    "LOWCARDINALITY",
    "MAP",
    "NESTED",
    "NOT",
    "NULLABLE",
    "OVERLAY",
    "POSITION",
    "SAFE_CAST",
    "STRUCT",
    "SUBSTR",
    "SUBSTRING",
    "TRY_CAST",
    "TRY_CONVERT",
    "TUPLE",
];

/// FS/ネットワークに到達し得る DuckDB 関数など（小文字・`(` を付けて呼び出し形のみ照合）。
/// 列名 `load` 等の誤検知を避けるため、必ず開き括弧を伴う呼び出しパターンで判定する。
const DANGEROUS_FNS: &[&str] = &[
    "read_csv",
    "read_csv_auto",
    "read_parquet",
    "parquet_scan",
    "read_json",
    "read_json_auto",
    "read_ndjson",
    "read_ndjson_auto",
    "read_text",
    "read_blob",
    "sniff_csv",
    "glob",
    "csv_scan",
    "parquet_metadata",
    "parquet_schema",
    "httpfs",
    "read_parquet_mr",
];

/// 更新の文を断るときの文言。
const READ_ONLY: &str = "SELECT（読み取り）のみ実行できます";

/// 解析した問い合わせのどこにも、更新の文・書き込み先（`INTO`）・行のロック（`FOR UPDATE` など）が無いこと。
struct ReadOnly;

impl Visitor for ReadOnly {
    type Break = ();

    fn pre_visit_statement(&mut self, _: &Statement) -> ControlFlow<()> {
        ControlFlow::Break(())
    }

    fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
        if q.locks.is_empty() {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }

    fn pre_visit_select(&mut self, s: &Select) -> ControlFlow<()> {
        if s.into.is_none() {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }
}

/// 上限を確かめてから、ちょうど 1 文の読み取り（`Query`）として構文解析する。
fn parse_select(sql: &str) -> Result<Box<Query>, SqlRejected> {
    if sql.len() > MAX_SQL_BYTES {
        return Err(SqlRejected(format!(
            "SQL が長すぎます（{}KB まで）。条件や列を減らすか、問い合わせを分けてください",
            MAX_SQL_BYTES / 1024
        )));
    }
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err(SqlRejected("空の SQL です".into()));
    }
    let unreadable = |e: ParserError| SqlRejected(format!("解析に失敗: {e}"));
    let dialect = GenericDialect {};
    let tokens = Tokenizer::new(&dialect, trimmed)
        .tokenize_with_location()
        .map_err(|e| unreadable(e.into()))?;
    check_tokens(&tokens)?;

    // 読み取りの文だけを解析する（ほかの文は、始まりの語で断る）。
    let mut parser = Parser::new(&dialect).with_tokens_with_locations(tokens);
    while parser.consume_token(&Token::SemiColon) {}
    let reads = match &parser.peek_token_ref().token {
        Token::LParen => true,
        Token::Word(w) => ["SELECT", "WITH", "VALUES", "FROM"]
            .iter()
            .any(|k| w.quote_style.is_none() && w.value.eq_ignore_ascii_case(k)),
        _ => false,
    };
    if !reads {
        return Err(SqlRejected(READ_ONLY.into()));
    }
    let query = parser.parse_query().map_err(unreadable)?;
    let mut ended = false;
    while parser.consume_token(&Token::SemiColon) {
        ended = true;
    }
    if parser.peek_token_ref().token == Token::EOF {
        return match Visit::visit(&query, &mut ReadOnly) {
            ControlFlow::Break(()) => Err(SqlRejected(READ_ONLY.into())),
            ControlFlow::Continue(()) => Ok(query),
        };
    }
    if ended {
        return Err(SqlRejected(
            "複数文は実行できません（単一の SELECT のみ）".into(),
        ));
    }
    let rest = parser.peek_token();
    Err(parser
        .expected::<()>("end of statement", rest)
        .map_or_else(unreadable, |()| SqlRejected("解析に失敗".into())))
}

/// 引用符の無い語が `words` のどれかか（大文字小文字は区別しない）。
fn is_word(t: Option<&Token>, words: &[&str]) -> bool {
    matches!(t, Some(Token::Word(w)) if w.quote_style.is_none()
        && words.iter().any(|k| w.value.eq_ignore_ascii_case(k)))
}

/// `<` で書く型の入れ子の深さの上限。
const MAX_TYPE_DEPTH: usize = 16;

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

/// 2 つの項の間に書く語。列の名前にもなる。
const INFIX_WORDS: &[&str] = &[
    "XOR", "IN", "IS", "LIKE", "ILIKE", "RLIKE", "REGEXP", "SIMILAR", "BETWEEN", "OVERLAPS",
    "OPERATOR", "COLLATE", "DIV", "MATCH", "MEMBER", "ESCAPE",
];

/// `words[i]` で項（列・リテラルなど）が終わるか。`ended` と `prev_ended` は、1 つ前とその前の語で終わっていたか。
///
/// `END` が `CASE` を閉じるのは、項の後にあるときだけ（`= end` は列）。実行する DuckDB では `END`・`CASE`・`AND` などは
/// 予約語で、引用符の無い列の名前になるのは `別名.end` だけ（`AS end` は別名）。一方 `like`・`year` などは列の名前にも
/// なるので、項の後にある（`a LIKE end`）ときだけ演算子とみなす。
fn ends_term(words: &[&Token], i: usize, ended: bool, prev_ended: bool) -> bool {
    const RESERVED: &[&str] = &[
        "CASE", "WHEN", "THEN", "ELSE", "AND", "OR", "NOT", "AS", "FROM", "SELECT", "WHERE", "ON",
        "HAVING",
    ];
    let back = |n: usize| i.checked_sub(n).map(|j| words[j]);
    let t = Some(words[i]);
    match words[i] {
        Token::Word(w) if w.quote_style.is_some() || back(1) == Some(&Token::Period) => true,
        Token::Word(_) if is_word(t, RESERVED) => false,
        // `a NOT LIKE` の NOT は演算子の一部。
        Token::Word(_) if is_word(t, INFIX_WORDS) => {
            !(ended || prev_ended && is_word(back(1), &["NOT"]))
        }
        // `SIMILAR TO` と `AT TIME ZONE`。
        Token::Word(_) if is_word(t, &["TO"]) => !is_word(back(1), &["SIMILAR"]),
        Token::Word(_) if is_word(t, &["ZONE"]) => {
            !(is_word(back(1), &["TIME"]) && is_word(back(2), &["AT"]))
        }
        Token::Word(_) => true,
        _ => is_value(t),
    }
}

/// 語のほかに、項の終わりになる字句か。
fn is_value(t: Option<&Token>) -> bool {
    matches!(
        t,
        Some(
            Token::RParen
                | Token::RBracket
                | Token::RBrace
                | Token::ExclamationMark
                | Token::Number(..)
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
                | Token::DoubleQuotedByteStringLiteral(_)
                | Token::SingleQuotedRawStringLiteral(_)
                | Token::DoubleQuotedRawStringLiteral(_)
        )
    )
}

/// `next` の前の `CASE` を、パーサが 2 通りに読むか。
///
/// sqlparser は `CASE` を式の始まりとして読み、失敗すると列の名前として読み直す。`CASE + …`・`CASE (…`・
/// `CASE LIKE …` のように、名前として読んでも後ろへ続く形は、入れ子 1 段ごとに解析の時間が倍になる。
/// `CASE WHEN …`・`CASE 列 WHEN …` は、名前として読むとそこで止まるので倍にならない。
///
/// ただし、外の `CASE` の値の所（`CASE CASE WHEN …`）と `THEN` の後（`THEN CASE WHEN …`）では倍になる
/// （`before_when`）。名前として読んだ後の `WHEN` を、外の `CASE` のものとしても読めるため。
fn rereads_case(next: Option<&Token>, before_when: bool) -> bool {
    match next {
        _ if before_when => true,
        Some(Token::Word(_)) => {
            is_word(next, INFIX_WORDS)
                || is_word(
                    next,
                    &["AND", "OR", "NOT", "AT", "NOTNULL", "THEN", "ELSE", "END"],
                )
        }
        Some(Token::Number(..) | Token::SingleQuotedString(_)) => false,
        _ => true,
    }
}

/// 語数と入れ子の深さを、構文解析の前に確かめる。
fn check_tokens(tokens: &[TokenWithSpan]) -> Result<(), SqlRejected> {
    let words: Vec<&Token> = tokens
        .iter()
        .map(|t| &t.token)
        .filter(|t| !matches!(t, Token::Whitespace(_) | Token::EOF))
        .collect();
    if words.len() > MAX_SQL_TOKENS {
        return Err(SqlRejected(format!(
            "SQL の語数が多すぎます（{MAX_SQL_TOKENS} 語まで）。条件や列を減らすか、問い合わせを分けてください"
        )));
    }
    // 開いている括弧ごとの、括弧の外の `heavy`・`base`・`dots`・`case_base`。
    let mut open: Vec<(usize, usize, usize, usize)> = Vec::new();
    // 閉じていない `CASE` ごとに、パーサが 2 通りに読むかと、次に `WHEN` が来てもよい所（値か `THEN` の後）か。
    let mut cases: Vec<(bool, bool)> = Vec::new();
    // いちばん内側の括弧を開いたときの `cases` の長さ。
    let mut case_base = 0usize;
    // `HEAVY_WORDS` の直後の括弧、2 通りに読む `CASE`、`INTERVAL` の値の入れ子の深さ。
    let mut heavy = 0usize;
    // いちばん内側の括弧を開いたときの `heavy`。
    let mut base = 0usize;
    // `.` でつないだ名前の長さ。
    let mut dots = 0usize;
    // 1 つ前の語と、その前の語で、項が終わっているか。
    let (mut ended, mut prev_ended) = (false, false);
    let mut types = TypeDepth::default();
    for (i, &t) in words.iter().enumerate() {
        let back = |n: usize| i.checked_sub(n).map(|j| words[j]);
        let (prev, before) = (back(1), back(2));
        // `INTERVAL` の値がさらに式のときと、`.` でつないだ名前も段に数える（`別名.interval` は列）。
        let nests = matches!(t, Token::Plus | Token::Minus | Token::Tilde)
            || is_word(Some(t), &["INTERVAL"]);
        if nests && is_word(prev, &["INTERVAL"]) && before != Some(&Token::Period) {
            heavy += 1;
        }
        dots = match (t, prev) {
            (Token::Period, _) => dots + 1,
            // `a[1].b` のように、括弧の後にも名前が続く。
            (Token::LParen | Token::LBracket | Token::LBrace, _) | (_, Some(Token::Period)) => dots,
            _ => 0,
        };
        match t {
            Token::LParen | Token::LBracket | Token::LBrace => {
                open.push((heavy, base, dots, case_base));
                case_base = cases.len();
                heavy += usize::from(is_word(prev, HEAVY_WORDS));
                base = heavy;
                dots = 0;
            }
            Token::RParen | Token::RBracket | Token::RBrace => {
                cases.truncate(case_base);
                (heavy, base, dots, case_base) = open.pop().unwrap_or_default();
            }
            // 式はカンマをまたがない。
            Token::Comma => {
                heavy = base;
                cases.truncate(case_base);
            }
            // `別名.case` は列、`AS case` は別名（`別名.as case` は違う）。
            t if is_word(Some(t), &["CASE"])
                && prev != Some(&Token::Period)
                && (before == Some(&Token::Period) || !is_word(prev, &["AS"])) =>
            {
                let before_when =
                    cases.len() > case_base && cases.last().is_some_and(|&(_, when)| when);
                let rereads = rereads_case(words.get(i + 1).copied(), before_when);
                heavy += usize::from(rereads);
                cases.push((rereads, true));
            }
            t if is_word(Some(t), &["THEN"]) && prev != Some(&Token::Period) => {
                if let Some((_, when)) = cases.last_mut() {
                    *when = true;
                }
            }
            t if is_word(Some(t), &["WHEN", "ELSE"]) && (ended || is_word(prev, &["CASE"])) => {
                if let Some((_, when)) = cases.last_mut() {
                    *when = false;
                }
            }
            t if is_word(Some(t), &["END"]) && ended && cases.len() > case_base => {
                let rereads = cases.pop().is_some_and(|(rereads, _)| rereads);
                heavy = heavy.saturating_sub(usize::from(rereads)).max(base);
            }
            _ => {}
        }
        (prev_ended, ended) = (ended, ends_term(&words, i, ended, prev_ended));
        if cases.len() > MAX_SQL_DEPTH {
            return Err(SqlRejected(format!(
                "SQL の入れ子が深すぎます（CASE は {MAX_SQL_DEPTH} 段まで）。CASE は入れ子にせず、1 つの CASE に WHEN を並べてください"
            )));
        }
        if open.len() > MAX_SQL_DEPTH
            || types.step(&words, i) > MAX_TYPE_DEPTH
            || heavy.max(dots) > MAX_HEAVY_DEPTH
        {
            return Err(SqlRejected(format!(
                "SQL の入れ子が深すぎます（括弧は {MAX_SQL_DEPTH} 段、`<` で書く型は {MAX_TYPE_DEPTH} 段、CAST や `CASE (` などの入れ子は合わせて {MAX_HEAVY_DEPTH} 段まで）。括弧や副問い合わせの入れ子を減らし、CASE は入れ子にせず WHEN を並べてください"
            )));
        }
    }
    Ok(())
}

/// 検証済み読み取り専用 SQL であることを確認する（違反は [`SqlRejected`]）。
pub fn validate_read_only(sql: &str) -> Result<(), SqlRejected> {
    // 1) 上限と構文レベル: ちょうど 1 文の Query（SELECT/WITH/VALUES）のみ。
    parse_select(sql)?;
    // 2) 生 SQL レベル: 危険関数の呼び出しを拒否（外部アクセス・実行系の多層防御）。
    let lower = sql.to_lowercase();
    for func in DANGEROUS_FNS {
        if contains_call(&lower, func) {
            return Err(SqlRejected(format!(
                "関数 `{func}` は使用できません（外部アクセス禁止）"
            )));
        }
    }
    Ok(())
}

/// `func(`（間に空白可）の呼び出しパターンが含まれるか（識別子境界を考慮）。
fn contains_call(lower_sql: &str, func: &str) -> bool {
    let bytes = lower_sql.as_bytes();
    let mut from = 0;
    while let Some(pos) = lower_sql[from..].find(func) {
        let start = from + pos;
        let end = start + func.len();
        // 前が識別子文字なら別の語（例: my_read_csv）→ スキップ。
        let prev_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        // 後続（空白を飛ばして）が `(` なら関数呼び出し。
        let mut i = end;
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t' || bytes[i] == b'\n') {
            i += 1;
        }
        let next_is_paren = i < bytes.len() && bytes[i] == b'(';
        if prev_ok && next_is_paren {
            return true;
        }
        from = end;
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// SQL が表として読む名前（`FROM`・`JOIN` の位置の名前の最後の部分・小文字）。`main."集計"` は `集計`。
///
/// Excel のシートのうち、SQL が名前で指すものだけを表にするために使う（GAP-84）。`WITH` で付けた名前を指すところも
/// 入る（同じ名前のシートを多めに読むだけで、足りなくはならない）。読めない SQL と上限を超える SQL は `None`（呼ぶ側は
/// [`validate_read_only`] を通した SQL を渡す）。
#[must_use]
pub fn table_names(sql: &str) -> Option<std::collections::HashSet<String>> {
    use sqlparser::ast::{visit_relations, ObjectNamePart};
    let query = parse_select(sql).ok()?;
    let mut names = std::collections::HashSet::new();
    let _ = visit_relations(&query, |name| {
        if let Some(ident) = name.0.last().and_then(ObjectNamePart::as_ident) {
            names.insert(ident.value.to_lowercase());
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    Some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_plain_select() {
        assert!(validate_read_only("SELECT * FROM data").is_ok());
        assert!(validate_read_only("select a, count(*) from data group by a").is_ok());
        assert!(validate_read_only("WITH t AS (SELECT * FROM data) SELECT * FROM t").is_ok());
    }

    #[test]
    fn rejects_dml_ddl() {
        for sql in [
            "INSERT INTO data VALUES (1)",
            "UPDATE data SET a = 1",
            "DELETE FROM data",
            "DROP TABLE data",
            "CREATE TABLE x (a int)",
            "ALTER TABLE data ADD COLUMN b int",
        ] {
            assert!(validate_read_only(sql).is_err(), "should reject: {sql}");
        }
    }

    #[test]
    fn rejects_writes_inside_a_query() {
        for sql in [
            "WITH a AS (SELECT 1) INSERT INTO data SELECT * FROM a",
            "WITH a AS (SELECT 1) UPDATE data SET x = 1",
            "WITH a AS (SELECT 1) DELETE FROM data",
            "WITH a AS (DELETE FROM data) SELECT * FROM a",
            "WITH a AS (UPDATE data SET x = 1) SELECT * FROM a",
            "(INSERT INTO data VALUES (1))",
            "SELECT * FROM (UPDATE data SET x = 1) t",
            "SELECT * INTO x FROM data",
            "SELECT * FROM (SELECT * FROM data FOR UPDATE) t",
        ] {
            assert!(validate_read_only(sql).is_err(), "{sql}");
            assert!(table_names(sql).is_none(), "{sql}");
        }
        for sql in [
            "SELECT delete FROM data",
            "SELECT a, (update AT TIME ZONE set) FROM data",
            "SELECT sum(a) delete FROM data",
            "SELECT trim(delete FROM b), (update), (update AND a) FROM data",
            "WITH a AS (SELECT 1 AS x) SELECT sum(x) update, x set FROM a GROUP BY x",
        ] {
            let r = validate_read_only(sql);
            assert!(r.is_ok(), "{sql}: {r:?}");
        }
    }

    #[test]
    fn rejects_duckdb_control_statements() {
        for sql in [
            "ATTACH 'x.db'",
            "PRAGMA database_list",
            "INSTALL httpfs",
            "LOAD httpfs",
            "SET enable_external_access=true",
            "COPY data TO '/tmp/x.csv'",
            "CALL pragma_version()",
        ] {
            assert!(validate_read_only(sql).is_err(), "should reject: {sql}");
        }
    }

    #[test]
    fn rejects_multiple_statements() {
        assert!(validate_read_only("SELECT 1; SELECT 2").is_err());
        assert!(validate_read_only("SELECT * FROM data; DROP TABLE data").is_err());
    }

    #[test]
    fn rejects_external_access_functions() {
        for sql in [
            "SELECT * FROM read_csv('/etc/passwd')",
            "SELECT * FROM read_parquet('s3://x/y')",
            "SELECT read_text('/etc/hosts')",
            "SELECT * FROM glob('/*')",
            "SELECT * FROM read_json_auto('http://evil/x')",
        ] {
            assert!(validate_read_only(sql).is_err(), "should reject: {sql}");
        }
    }

    #[test]
    fn table_names_are_the_relations_the_sql_reads() {
        let names = table_names(
            r#"WITH t AS (SELECT * FROM "集計 2024") SELECT 品目, sum("金額") FROM t JOIN Data d ON d.x = 'マスタ'
               WHERE 1 IN (SELECT 1 FROM main."マスタ表") -- 注釈 FROM 注釈表"#,
        )
        .unwrap();
        let mut sorted: Vec<_> = names.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        assert_eq!(sorted, ["data", "t", "マスタ表", "集計 2024"]);
        // 列の名前・文字列の値・注釈は表の名前ではない。
        assert_eq!(
            table_names("SELECT 1").unwrap(),
            std::collections::HashSet::new()
        );
        // 読めない SQL は None。
        assert!(table_names("SELECT \"閉じない").is_none());
    }

    /// 語数が `total` 以下で最大になるまで、`head` の後に `unit` を並べる。
    fn chain(head: &str, unit: &str, total: usize) -> String {
        let words = |s: &str| {
            Tokenizer::new(&GenericDialect {}, s)
                .tokenize()
                .unwrap()
                .iter()
                .filter(|t| !matches!(t, Token::Whitespace(_)))
                .count()
        };
        let one = words(&format!("{head}{unit}")) - words(head);
        format!("{head}{}", unit.repeat((total - words(head)) / one))
    }

    #[test]
    fn length_limit_is_inclusive() {
        let fill = |n: usize| {
            let (head, tail) = ("SELECT '", "'");
            format!("{head}{}{tail}", "x".repeat(n - head.len() - tail.len()))
        };
        assert!(validate_read_only(&fill(MAX_SQL_BYTES)).is_ok());
        // 前後の空白も数える（受け取った文字列をそのままランナーに渡すため）。
        assert!(validate_read_only(&format!(" {}\n", fill(MAX_SQL_BYTES - 2))).is_ok());
        assert!(validate_read_only(&format!(" {}\n", fill(MAX_SQL_BYTES - 1))).is_err());
        let over = fill(MAX_SQL_BYTES + 1);
        let e = validate_read_only(&over).unwrap_err();
        assert!(e.0.starts_with("SQL が長すぎます（64KB まで）"), "{e}");
        assert!(table_names(&over).is_none());
    }

    #[test]
    fn word_limit_is_inclusive_and_precedes_parsing() {
        let columns = |n: usize| format!("SELECT a{}", ",a".repeat((n - 2) / 2));
        assert!(validate_read_only(&columns(MAX_SQL_TOKENS)).is_ok());
        let over = columns(MAX_SQL_TOKENS + 2);
        let e = validate_read_only(&over).unwrap_err();
        assert!(
            e.0.starts_with("SQL の語数が多すぎます（4096 語まで）"),
            "{e}"
        );
        assert!(table_names(&over).is_none());
        // SQL として読めない入力でも、構文の誤りより先に上限で断る。
        let e = validate_read_only(&", ".repeat(MAX_SQL_TOKENS + 1)).unwrap_err();
        assert!(e.0.starts_with("SQL の語数が多すぎます"), "{e}");
    }

    #[test]
    fn depth_limit_is_inclusive() {
        let too_deep = |sql: &str| {
            validate_read_only(sql).is_err_and(|e| e.0.starts_with("SQL の入れ子が深すぎます"))
        };
        for (open, close) in [("(", ")"), ("[", "]"), ("f(", ")")] {
            let nest = |n: usize| format!("SELECT {}1{}", open.repeat(n), close.repeat(n));
            let r = validate_read_only(&nest(MAX_SQL_DEPTH));
            assert!(r.is_ok(), "{open}: {r:?}");
            assert!(too_deep(&nest(MAX_SQL_DEPTH + 1)), "{open}");
        }
        for word in ["CAST", "try_cast", "Array", "NULLABLE", "NOT "] {
            let nest = |n: usize| {
                format!(
                    "SELECT {}1{}",
                    format!("{word}(").repeat(n),
                    " AS int)".repeat(n)
                )
            };
            assert!(!too_deep(&nest(MAX_HEAVY_DEPTH)), "{word}");
            assert!(too_deep(&nest(MAX_HEAVY_DEPTH + 1)), "{word}");
        }
        // `not` という列で終わる CASE も、並べただけなら通る。
        for joint in [", ", " || ", " OR "] {
            let sql = ["CASE WHEN a = 1 THEN 1 ELSE d.not END"; MAX_HEAVY_DEPTH + 1].join(joint);
            let sql = format!("SELECT {sql} FROM data d");
            assert!(validate_read_only(&sql).is_ok(), "{joint}");
            assert!(table_names(&sql).is_some(), "{joint}");
        }
        // 並べるだけなら入れ子に数えない。
        let flat = vec!["CASE WHEN a = 1 THEN 1 ELSE 0 END"; MAX_SQL_DEPTH * 2].join(" + ");
        let r = validate_read_only(&format!("SELECT {flat}, SUM({flat}) FROM data"));
        assert!(r.is_ok(), "{r:?}");
        for last in [
            "E'x'",
            "$$x$$",
            "status IS DISTINCT FROM name",
            "a IN (1)",
            "d.end",
            "a IS DISTINCT FROM between",
            "like",
            "b = xor",
            "ilike",
            "year",
            "b = year",
            "b >= name",
            "b AND NOT year",
            "d.name",
            "b::INTEGER",
            "\"x y\"",
            "INTERVAL '1' DAY",
        ] {
            let case = format!("CASE WHEN a = 1 THEN 1 ELSE {last} END");
            for joint in [", ", " || ", " OR "] {
                let sql = format!(
                    "SELECT {} FROM data d",
                    vec![case.as_str(); MAX_SQL_DEPTH * 2].join(joint)
                );
                let r = validate_read_only(&sql);
                assert!(r.is_ok(), "{last} {joint}: {r:?}");
            }
        }
        let columns = vec!["CAST(a AS int)"; MAX_SQL_DEPTH * 2].join(", ");
        assert!(validate_read_only(&format!("SELECT {columns} FROM data")).is_ok());
        let types = |n: usize| {
            format!(
                "SELECT CAST(a AS {}int{}) FROM data",
                "ARRAY<".repeat(n),
                ">".repeat(n)
            )
        };
        let compared =
            vec!["d.array < 10 OR array < 10 OR (array < b) OR array > 1"; MAX_SQL_DEPTH * 2]
                .join(" OR ");
        let r = validate_read_only(&format!("SELECT a FROM data d WHERE {compared}"));
        assert!(r.is_ok(), "{r:?}");
        let r = validate_read_only(&format!(
            "SELECT {} FROM data",
            vec!["CAST(a AS STRUCT<x INT, y ARRAY<INT>>)"; MAX_SQL_DEPTH * 2].join(", ")
        ));
        assert!(r.is_ok(), "{r:?}");
        assert!(!too_deep(&types(MAX_TYPE_DEPTH)));
        assert!(too_deep(&types(MAX_TYPE_DEPTH + 1)));
        // `array` という列の比較は、括弧の上限いっぱいでも、引数に並べても通る。
        for sql in [
            format!(
                "SELECT {}array < 1{} FROM data",
                "(".repeat(MAX_SQL_DEPTH),
                ")".repeat(MAX_SQL_DEPTH)
            ),
            format!(
                "SELECT list_value({}) FROM data",
                vec!["array < b"; MAX_SQL_DEPTH * 2].join(", ")
            ),
        ] {
            let r = validate_read_only(&sql);
            assert!(r.is_ok(), "{r:?}");
        }
    }

    #[test]
    fn case_depth_limit_is_inclusive_and_precedes_parsing() {
        let deep = "SQL の入れ子が深すぎます";
        // `MAX_HEAVY_DEPTH + 1` は、1 つ目の CASE だけが 2 通りに読まれない形。
        for (open, close, max) in [
            ("CASE WHEN a = 1 THEN 'x' ELSE ", " END", MAX_SQL_DEPTH),
            ("case when a = 1 then 1 else ", " end", MAX_SQL_DEPTH),
            ("CASE m WHEN 1 THEN 1 ELSE ", " END", MAX_SQL_DEPTH),
            ("CASE d.m WHEN 1 THEN 1 ELSE ", " END", MAX_SQL_DEPTH),
            ("CASE WHEN ", " THEN 1 END", MAX_SQL_DEPTH),
            ("CASE WHEN d.end = 1 THEN 1 ELSE ", " END", MAX_SQL_DEPTH),
            ("CASE WHEN a -> end THEN 1 ELSE ", " END", MAX_SQL_DEPTH),
            ("CASE WHEN a LIKE end THEN 1 ELSE ", " END", MAX_SQL_DEPTH),
            ("CASE WHEN a = 1 THEN ", " ELSE 0 END", MAX_HEAVY_DEPTH + 1),
            (
                "CASE WHEN a = 1 THEN d.end WHEN b THEN ",
                " END",
                MAX_HEAVY_DEPTH + 1,
            ),
            ("CASE ", " WHEN 1 THEN 1 END", MAX_HEAVY_DEPTH + 1),
            ("CASE + ", " WHEN 1 THEN 1 END", MAX_HEAVY_DEPTH),
        ] {
            let nest =
                |n: usize| format!("SELECT {}0{} FROM data d", open.repeat(n), close.repeat(n));
            let at = nest(max);
            let r = validate_read_only(&at);
            assert!(r.is_ok(), "{open}: {r:?}");
            assert!(table_names(&at).is_some(), "{open}");
            let over = nest(max + 1);
            let e = validate_read_only(&over).unwrap_err();
            assert!(e.0.starts_with(deep), "{open}: {e}");
            assert!(e.0.contains("WHEN を並べて"), "{open}: {e}");
            assert!(table_names(&over).is_none(), "{open}");
        }
        // 括弧をまたいでも続けて数え、SQL として読めない入力でも先に上限で断る。
        for sql in [
            format!(
                "SELECT {}0",
                "CASE WHEN a THEN (CASE WHEN a THEN 1 ELSE ".repeat(MAX_SQL_DEPTH / 2 + 1)
            ),
            format!("SELECT {}", "CASE ".repeat(MAX_SQL_DEPTH + 1)),
            // CAST などの入れ子と合わせて数える。
            format!("SELECT {}0", "CAST(CASE + ".repeat(MAX_HEAVY_DEPTH / 2 + 1)),
            format!(
                "SELECT {}0",
                "CASE WHEN b = end THEN 1 ELSE ".repeat(MAX_SQL_DEPTH + 1)
            ),
            format!(
                "SELECT {}0",
                "CASE WHEN end THEN 1 ELSE ".repeat(MAX_SQL_DEPTH + 1)
            ),
        ] {
            let e = validate_read_only(&sql).unwrap_err();
            assert!(e.0.starts_with(deep), "{sql}: {e}");
        }
    }

    #[test]
    fn case_in_a_row_is_not_nesting() {
        // 列や別名としての `case`・`end` は、CASE の始まりにも終わりにも数えない。
        for unit in [
            "CASE WHEN d.case = 1 THEN d.end ELSE d.else END",
            "CASE WHEN d.case = 1 THEN 1 ELSE d.and END",
            "CASE WHEN a = 1 THEN 1 ELSE b[1] END",
            "CASE WHEN a = 1 THEN 1 ELSE xor END",
            "CASE WHEN a = 1 THEN (CASE b WHEN 1 THEN 2 END) END",
            "CASE WHEN a = 1 THEN 1 ELSE \"end\" END",
            "CASE (a) WHEN 1 THEN 2 END",
            "CASE WHEN CAST(a AS int) = 1 THEN 1 END",
            "d.as",
        ] {
            for joint in [" + ", " || ", " = 1 OR "] {
                let sql = vec![unit; MAX_SQL_DEPTH * 2].join(joint);
                let sql = format!("SELECT {sql} AS case, 1 AS end FROM data d");
                let r = validate_read_only(&sql);
                assert!(r.is_ok(), "{unit}{joint}: {r:?}");
                assert!(table_names(&sql).is_some(), "{unit}{joint}");
            }
        }
    }

    #[test]
    fn intervals_and_dotted_names_are_accepted() {
        let days = vec!["a + INTERVAL '1' DAY"; MAX_SQL_DEPTH * 2].join(", ");
        for sql in [
            format!("SELECT {days} FROM data"),
            "SELECT INTERVAL (a) DAY, d.a, main.data.a FROM main.data d".into(),
        ] {
            let r = validate_read_only(&sql);
            assert!(r.is_ok(), "{r:?}");
        }
        let cols = vec!["d.interval, d.case, \"interval\", \"case\""; MAX_SQL_DEPTH * 2].join(", ");
        assert!(validate_read_only(&format!("SELECT {cols} FROM data d")).is_ok());
        for unit in ["INTERVAL ", "INTERVAL - ", "a.", "a[1]."] {
            let sql = format!("SELECT {}a FROM data", unit.repeat(MAX_HEAVY_DEPTH + 2));
            let e = validate_read_only(&sql).unwrap_err();
            assert!(e.0.starts_with("SQL の入れ子が深すぎます"), "{unit}: {e}");
        }
    }

    #[test]
    fn expressions_at_the_word_limit_are_accepted() {
        for unit in [
            "+1",
            "||a",
            "::int",
            " AND a",
            " OR a",
            " AND NOT a",
            " IS NULL",
            " IS NOT NULL",
            " IS TRUE",
            " IN (1)",
            " BETWEEN 1 AND 2",
            " LIKE 'x'",
        ] {
            let sql = chain("SELECT 1 FROM data WHERE a", unit, MAX_SQL_TOKENS);
            let r = validate_read_only(&sql);
            assert!(r.is_ok(), "{unit}: {r:?}");
            assert!(table_names(&sql).unwrap().contains("data"), "{unit}");
        }
    }

    #[test]
    fn does_not_falsely_reject_similar_identifiers() {
        // 列/別名に紛らわしい名前があっても、呼び出し形でなければ通す。
        assert!(validate_read_only("SELECT glob_count FROM data").is_ok());
        assert!(validate_read_only("SELECT my_read_csv FROM data").is_ok());
    }
}
