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

use sqlparser::ast::Query;
use sqlparser::dialect::GenericDialect;
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, TokenWithSpan, Tokenizer};

/// SQL の長さの上限（前後の空白を除いたバイト数）。
pub const MAX_SQL_BYTES: usize = 64 * 1024;
/// SQL の語数の上限（空白と注釈は数えない）。
pub const MAX_SQL_TOKENS: usize = 4_096;
/// SQL の入れ子の深さの上限（括弧と、`<` で書く型の入れ子）。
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

/// 上限を確かめてから、ちょうど 1 文の読み取り（`Query`）として構文解析する。
fn parse_select(sql: &str) -> Result<Box<Query>, SqlRejected> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err(SqlRejected("空の SQL です".into()));
    }
    if trimmed.len() > MAX_SQL_BYTES {
        return Err(SqlRejected(format!(
            "SQL が長すぎます（{}KB まで）。条件や列を減らすか、問い合わせを分けてください",
            MAX_SQL_BYTES / 1024
        )));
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
        return Err(SqlRejected("SELECT（読み取り）のみ実行できます".into()));
    }
    let query = parser.parse_query().map_err(unreadable)?;
    let mut ended = false;
    while parser.consume_token(&Token::SemiColon) {
        ended = true;
    }
    if parser.peek_token_ref().token == Token::EOF {
        return Ok(query);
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

/// `END` の直前の語が項（列・型・リテラル・閉じ括弧・`END`）の終わりか。`before` はその 1 つ前の語。
fn ends_operand(before: Option<&Token>, t: Option<&Token>) -> bool {
    match t {
        Some(Token::Word(w)) if w.quote_style.is_some() => true,
        Some(Token::Word(w)) => match w.keyword {
            Keyword::NoKeyword
            | Keyword::END
            | Keyword::NULL
            | Keyword::TRUE
            | Keyword::FALSE
            | Keyword::PRECISION => true,
            Keyword::NOT
            | Keyword::CASE
            | Keyword::INTERVAL
            | Keyword::PRIOR
            | Keyword::CONNECT_BY_ROOT
            | Keyword::BINARY => false,
            // 予約されていない語（`year`・`name`・`INTEGER` など）は、項が来る所にあれば列か型の名前。
            _ => match before {
                Some(Token::Word(b)) => matches!(
                    b.keyword,
                    Keyword::THEN
                        | Keyword::ELSE
                        | Keyword::AND
                        | Keyword::OR
                        | Keyword::NOT
                        | Keyword::LIKE
                        | Keyword::ILIKE
                ),
                // `INTERVAL '1' DAY` の単位。
                Some(Token::SingleQuotedString(_) | Token::Number(..)) => matches!(
                    w.keyword,
                    Keyword::YEAR
                        | Keyword::MONTH
                        | Keyword::WEEK
                        | Keyword::DAY
                        | Keyword::HOUR
                        | Keyword::MINUTE
                        | Keyword::SECOND
                ),
                Some(
                    Token::Period
                    | Token::DoubleColon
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
                _ => false,
            },
        },
        Some(
            Token::Number(..)
            | Token::SingleQuotedString(_)
            | Token::RParen
            | Token::RBracket
            | Token::RBrace,
        ) => true,
        _ => false,
    }
}

/// 語数と入れ子の深さを、構文解析の前に確かめる。
fn check_tokens(tokens: &[TokenWithSpan]) -> Result<(), SqlRejected> {
    let is_word = |t: Option<&Token>, words: &[&str]| matches!(t, Some(Token::Word(w)) if w.quote_style.is_none() && words.iter().any(|k| w.value.eq_ignore_ascii_case(k)));
    let mut count = 0usize;
    // 開いている括弧ごとの、括弧の外の `heavy`・`base`・`dots`。
    let mut open: Vec<(usize, usize, usize)> = Vec::new();
    // `HEAVY_WORDS` の直後の括弧と、閉じていない `CASE` の入れ子の深さ。
    let mut heavy = 0usize;
    // いちばん内側の括弧を開いたときの `heavy`。
    let mut base = 0usize;
    // `ARRAY<…>` / `STRUCT<…>` の開き。閉じは比較の `>` と区別できないので、戻さずに数える。
    let mut typed = 0usize;
    // `.` でつないだ名前の長さ。
    let mut dots = 0usize;
    let mut prev: Option<&Token> = None;
    let mut before: Option<&Token> = None;
    let mut after_dot = false;
    for t in tokens {
        if matches!(t.token, Token::Whitespace(_) | Token::EOF) {
            continue;
        }
        // `INTERVAL` の値が式のときと、`.` でつないだ名前も段に数える（`別名.interval` は列）。
        let value = matches!(
            t.token,
            Token::Number(..) | Token::SingleQuotedString(_) | Token::LParen
        );
        if is_word(prev, &["INTERVAL"]) && !after_dot && !value {
            heavy += 1;
        }
        dots = match (&t.token, prev) {
            (Token::Period, _) => dots + 1,
            // `a[1].b` のように、括弧の後にも名前が続く。
            (Token::LParen | Token::LBracket | Token::LBrace, _) | (_, Some(Token::Period)) => dots,
            _ => 0,
        };
        match &t.token {
            Token::LParen | Token::LBracket | Token::LBrace => {
                open.push((heavy, base, dots));
                heavy += usize::from(is_word(prev, HEAVY_WORDS));
                base = heavy;
                dots = 0;
            }
            Token::RParen | Token::RBracket | Token::RBrace => {
                (heavy, base, dots) = open.pop().unwrap_or_default();
            }
            word if is_word(Some(word), &["CASE"]) && prev != Some(&Token::Period) => heavy += 1,
            // 式はカンマをまたがない。
            Token::Comma => heavy = base,
            // 項の直後の END だけが CASE を閉じる（ほかの位置では列の名前になり得る）。
            word if is_word(Some(word), &["END"]) && ends_operand(before, prev) => {
                heavy = heavy.saturating_sub(1).max(base);
            }
            Token::Lt if is_word(prev, &["ARRAY", "STRUCT"]) => typed += 1,
            _ => {}
        }
        count += 1;
        if count > MAX_SQL_TOKENS {
            return Err(SqlRejected(format!(
                "SQL の語数が多すぎます（{MAX_SQL_TOKENS} 語まで）。条件や列を減らすか、問い合わせを分けてください"
            )));
        }
        if open.len() + typed > MAX_SQL_DEPTH || heavy.max(dots) > MAX_HEAVY_DEPTH {
            return Err(SqlRejected(format!(
                "SQL の入れ子が深すぎます（括弧は {MAX_SQL_DEPTH} 段、CASE や CAST などの入れ子は {MAX_HEAVY_DEPTH} 段まで）。括弧や副問い合わせの入れ子を減らしてください"
            )));
        }
        after_dot = prev == Some(&Token::Period);
        before = prev;
        prev = Some(&t.token);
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
        // 前後の空白は数えない。
        assert!(validate_read_only(&format!(" {}\n", fill(MAX_SQL_BYTES))).is_ok());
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
        let cases = |n: usize| {
            format!(
                "SELECT {}0{} FROM data",
                "CASE WHEN a = 1 THEN 'x' ELSE ".repeat(n),
                " END".repeat(n)
            )
        };
        assert!(validate_read_only(&cases(MAX_HEAVY_DEPTH)).is_ok());
        assert!(too_deep(&cases(MAX_HEAVY_DEPTH + 1)));
        // 並べるだけなら入れ子に数えない。
        let flat = vec!["CASE WHEN a = 1 THEN 1 ELSE 0 END"; 100].join(" + ");
        let r = validate_read_only(&format!("SELECT {flat}, SUM({flat}) FROM data"));
        assert!(r.is_ok(), "{r:?}");
        for last in [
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
                let sql = format!("SELECT {} FROM data d", vec![case.as_str(); 30].join(joint));
                let r = validate_read_only(&sql);
                assert!(r.is_ok(), "{last} {joint}: {r:?}");
            }
        }
        let columns = vec!["CAST(a AS int)"; 100].join(", ");
        assert!(validate_read_only(&format!("SELECT {columns} FROM data")).is_ok());
        let types = |n: usize| {
            format!(
                "SELECT CAST(a AS {}int{}) FROM data",
                "ARRAY<".repeat(n),
                ">".repeat(n)
            )
        };
        // CAST の括弧で 1 段使う。
        assert!(!too_deep(&types(MAX_SQL_DEPTH - 1)));
        assert!(too_deep(&types(MAX_SQL_DEPTH)));
    }

    #[test]
    fn intervals_and_dotted_names_are_accepted() {
        let days = vec!["a + INTERVAL '1' DAY"; 100].join(", ");
        for sql in [
            format!("SELECT {days} FROM data"),
            "SELECT INTERVAL (a) DAY, d.a, main.data.a FROM main.data d".into(),
        ] {
            let r = validate_read_only(&sql);
            assert!(r.is_ok(), "{r:?}");
        }
        let cols = vec!["d.interval, d.case, \"interval\", \"case\""; 20].join(", ");
        assert!(validate_read_only(&format!("SELECT {cols} FROM data d")).is_ok());
        for unit in ["INTERVAL ", "INTERVAL - ", "a.", "a[1]."] {
            let sql = format!("SELECT {}a FROM data", unit.repeat(MAX_HEAVY_DEPTH + 1));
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
