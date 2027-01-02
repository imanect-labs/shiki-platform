#![allow(clippy::unwrap_used, clippy::panic)]

use super::super::lex::{MAX_RESERVED_DEPTH, MAX_TYPE_DEPTH};
use super::*;
use crate::query::reject::RejectCode;

fn ok(sql: &str) -> Select {
    parse(sql, &QueryLimits::default()).unwrap_or_else(|e| panic!("{sql}: {e:?}"))
}

fn code(sql: &str) -> RejectCode {
    parse(sql, &QueryLimits::default())
        .map(|_| panic!("受け付けてはいけない: {sql}"))
        .unwrap_err()
        .code
}

/// 構文解析の前の入れ子の検査だけを通す。
fn nesting(sql: &str, l: &QueryLimits) -> R<()> {
    let tokens = Tokenizer::new(&PostgreSqlDialect {}, sql)
        .tokenize_with_location()
        .unwrap();
    super::super::lex::nesting(&tokens, l)
}

fn limit(sql: &str, l: &QueryLimits) -> String {
    let e = parse(sql, l).unwrap_err();
    assert_eq!(e.code, RejectCode::LimitExceeded, "{sql}: {e:?}");
    e.limit.unwrap().name
}

#[test]
fn accepts_the_closed_subset() {
    let s = ok("SELECT o.title, c.name AS customer FROM orders o \
                JOIN customers c ON o.customer = c._id \
                WHERE o.amount >= 100 AND c.city IN ('Tokyo', 'Osaka') AND o.title LIKE 'A%' \
                ORDER BY o.amount DESC LIMIT 20");
    assert_eq!(s.joins.len(), 1);
    assert_eq!(s.limit, Some(20));
    let s = ok("SELECT status, COUNT(*), SUM(amount) AS total FROM orders \
                GROUP BY status HAVING SUM(amount) > 1000 ORDER BY total DESC LIMIT 5");
    assert_eq!(s.group_by.len(), 1);
    assert!(s.having.is_some());
    ok("SELECT title FROM orders WHERE NOT (amount < 5) AND (title = 'x') IS NULL");
    ok("SELECT title FROM orders WHERE due BETWEEN DATE '2026-01-01' AND '2026-03-31'");
    ok("SELECT 経費.title FROM 経費 WHERE 1 = 1");
}

#[test]
fn rejects_outside_the_subset_with_structured_reasons() {
    for sql in [
        // DML / DDL
        "DELETE FROM orders",
        "UPDATE orders SET title = 'x'",
        "INSERT INTO orders (title) VALUES ('x')",
        "DROP TABLE orders",
        "CREATE TABLE x (a int)",
        // CTE
        "WITH a AS (SELECT title FROM orders) SELECT title FROM a",
        // UNION
        "SELECT title FROM orders UNION SELECT name FROM customers",
        // ウィンドウ関数
        "SELECT title, row_number() OVER (ORDER BY amount) FROM orders",
        "SELECT title, SUM(amount) OVER () FROM orders",
        // 相関副問い合わせ・副問い合わせ
        "SELECT title FROM orders o WHERE EXISTS (SELECT 1 FROM customers c WHERE c._id = o.customer)",
        "SELECT title FROM orders WHERE customer IN (SELECT _id FROM customers)",
        "SELECT title FROM (SELECT title FROM orders) t",
        // 未 allowlist の関数
        "SELECT lower(title) FROM orders",
        "SELECT title FROM orders WHERE length(title) > 3",
        "SELECT COUNT(DISTINCT title) FROM orders",
        // pg_*
        "SELECT relname FROM pg_class",
        "SELECT title FROM orders WHERE pg_sleep(1) IS NULL",
        "SELECT pg_read_file('/etc/passwd') FROM orders",
        "SELECT title FROM information_schema.tables",
        // 型キャスト
        "SELECT title FROM orders WHERE amount::text = '1'",
        "SELECT title FROM orders WHERE CAST(amount AS text) = '1'",
        // SELECT * / OFFSET / DISTINCT
        "SELECT * FROM orders",
        "SELECT o.* FROM orders o",
        "SELECT title FROM orders LIMIT 10 OFFSET 10",
        "SELECT DISTINCT title FROM orders",
        // 外部結合・カンマ結合・USING
        "SELECT o.title FROM orders o LEFT JOIN customers c ON o.customer = c._id",
        "SELECT o.title FROM orders o, customers c",
        "SELECT o.title FROM orders o JOIN customers c USING (customer)",
        // 算術・連結・ILIKE・NULLS FIRST
        "SELECT title FROM orders WHERE amount + 1 > 3",
        "SELECT title FROM orders WHERE title || 'x' = 'ax'",
        "SELECT title FROM orders WHERE title ILIKE 'a%'",
        "SELECT title FROM orders ORDER BY amount NULLS FIRST",
        // 複数文
        "SELECT title FROM orders; SELECT title FROM orders",
    ] {
        let e = parse(sql, &QueryLimits::default()).unwrap_err();
        assert!(
            matches!(e.code, RejectCode::Unsupported | RejectCode::InvalidJoin),
            "{sql}: {e:?}"
        );
        assert!(!e.message.is_empty());
    }
    assert_eq!(code("SELEC title FROM orders"), RejectCode::SyntaxError);
    assert_eq!(
        code(
            "SELECT o.title FROM orders o JOIN customers c ON o.customer = c._id AND c.city = 'x'"
        ),
        RejectCode::InvalidJoin
    );
    assert_eq!(
        code("SELECT o.title FROM orders o JOIN customers c ON lower(o.customer) = c._id"),
        RejectCode::InvalidJoin
    );
    assert_eq!(
        code("SELECT o.title FROM orders o JOIN customers c ON o.customer = c._id OR TRUE"),
        RejectCode::InvalidJoin
    );
}

#[test]
fn syntax_errors_carry_a_location() {
    let e = parse(
        "SELECT title\nFROM orders WHERE amount > > 3",
        &QueryLimits::default(),
    )
    .unwrap_err();
    assert_eq!(e.code, RejectCode::SyntaxError);
    assert_eq!(e.location.map(|l| l.line), Some(2));
}

#[test]
fn each_resource_limit_rejects_with_its_name() {
    let l = QueryLimits::default();
    // MAX_SQL_BYTES
    let big = format!(
        "SELECT title FROM orders WHERE title = '{}'",
        "x".repeat(70_000)
    );
    assert_eq!(limit(&big, &l), "max_sql_bytes");
    // MAX_AST_DEPTH（括弧の入れ子と NOT の入れ子）
    let deep = format!(
        "SELECT title FROM orders WHERE {}amount = 1{}",
        "(".repeat(60),
        ")".repeat(60)
    );
    assert_eq!(limit(&deep, &l), "max_ast_depth");
    let nots = format!(
        "SELECT title FROM orders WHERE {}amount = 1{}",
        "NOT (".repeat(40),
        ")".repeat(40)
    );
    assert_eq!(limit(&nots, &l), "max_ast_depth");
    // MAX_AST_NODES（リテラルを使わない横に広い式）
    let wide = format!(
        "SELECT title FROM orders WHERE {}",
        vec!["title IS NULL"; 1_500].join(" OR ")
    );
    assert_eq!(limit(&wide, &l), "max_ast_nodes");
    // MAX_LITERALS（IN の要素）
    let many: Vec<String> = (0..1_100).map(|i| i.to_string()).collect();
    let lits = format!(
        "SELECT title FROM orders WHERE amount IN ({})",
        many.join(", ")
    );
    assert_eq!(limit(&lits, &l), "max_literals");
    // MAX_COMPILE_WORK（予算 1 単位ではどの文も超える・決定的）
    let no_work = QueryLimits {
        max_compile_work: 1,
        ..QueryLimits::default()
    };
    let mut b = CompileBudget::new(&no_work);
    let e = b
        .stage(&no_work, || parse("SELECT title FROM orders", &no_work))
        .unwrap_err();
    assert_eq!(e.limit.unwrap().name, "max_compile_work");
    // MAX_COMPILE_MS（外側の安全網。予算 0 では必ず超える）
    let tight = QueryLimits {
        max_compile: std::time::Duration::ZERO,
        ..QueryLimits::default()
    };
    let mut b = CompileBudget::new(&tight);
    let e = b
        .stage(&tight, || parse("SELECT title FROM orders", &tight))
        .unwrap_err();
    assert_eq!(e.limit.unwrap().name, "max_compile_ms");
}

use crate::query::limits::CompileBudget;

#[test]
fn nesting_that_makes_the_parser_super_linear_is_rejected_before_parsing() {
    // 指数時間に戻れば秒単位になる。壁時計の閾値は負荷で止められたスレッドを誤検知しない幅にする。
    use std::time::Instant;
    let l = QueryLimits::default();
    // 関数の入れ子は部分集合の外（パーサの投機的解析が指数時間になる形でもある）。
    for d in [2usize, 16, 30] {
        let sql = format!(
            "SELECT title FROM orders WHERE {}amount{} = 1",
            "lower(".repeat(d),
            ")".repeat(d)
        );
        let t = Instant::now();
        let e = parse(&sql, &l).unwrap_err();
        assert_eq!(e.code, RejectCode::Unsupported, "{d}");
        assert!(t.elapsed().as_millis() < 500, "{d}: {:?}", t.elapsed());
    }
    // 予約語の直後の括弧も、入れ子が浅いうちに拒否する。
    for word in ["VALUES", "ANY", "IN", "NOT", "EXISTS", ", (SELECT 1 FROM"] {
        let sql = format!(
            "SELECT title FROM orders WHERE {}amount{} = 1",
            format!("{word} (").repeat(l.max_ast_depth),
            ")".repeat(l.max_ast_depth)
        );
        let t = Instant::now();
        assert_eq!(limit(&sql, &l), "max_ast_depth", "{word}");
        assert!(t.elapsed().as_millis() < 500, "{word}: {:?}", t.elapsed());
    }
    // 上限付近の入れ子（NOT ( の連鎖）も線形時間で受理・拒否する。
    for d in [20usize, 30, 31, 40, 200] {
        let sql = format!(
            "SELECT title FROM orders WHERE {}amount = 1{}",
            "NOT (".repeat(d),
            ")".repeat(d)
        );
        let t = Instant::now();
        let r = parse(&sql, &l);
        assert!(t.elapsed().as_millis() < 500, "{d}: {:?}", t.elapsed());
        if d > 32 {
            assert_eq!(r.unwrap_err().limit.unwrap().name, "max_ast_depth");
        }
    }
}

#[test]
fn and_or_read_as_function_names_are_limited_before_parsing() {
    let l = QueryLimits::default();
    // AND / OR も、項が来る所では関数の名前なので、関数の入れ子として拒否する。
    for head in [
        "",
        "NOT ",
        "- ",
        "1 = ",
        "title LIKE ",
        "title = 'x' AND ",
        "title IS NOT NULL OR ",
        "1 = and AND ",
        "o.or OR ",
        "title BETWEEN 1 AND ",
        "1 * ",
        "1 AT TIME ZONE ",
        "title LIKE ANY ",
        "title NOT ILIKE ANY ",
        "1 OPERATOR(pg_catalog.+) ",
        "1 IS DISTINCT FROM ",
        "1 IS NOT DISTINCT FROM ",
        "title SIMILAR TO ",
        "title NOT SIMILAR TO ",
        "title NOT LIKE ",
        "title NOT BETWEEN 1 AND ",
        "1 ! LIKE ",
        "'a' COLLATE \"C\" || ",
    ] {
        for op in ["AND", "OR", "and"] {
            for (inner, close) in [("amount", ")"), ("amount amount", ")"), ("amount", "")] {
                let sql = format!(
                    "SELECT title FROM orders o WHERE {}{inner}{}",
                    format!("{head}{op} (").repeat(l.max_ast_depth),
                    close.repeat(l.max_ast_depth)
                );
                let e = nesting(&sql, &l).unwrap_err();
                assert_eq!(e.code, RejectCode::Unsupported, "{head}{op}: {e:?}");
                assert!(e.message.contains("関数の入れ子"), "{head}{op}: {e:?}");
            }
        }
    }
    for clause in [
        "SELECT AND (OR (1)) FROM orders",
        "SELECT DISTINCT AND (OR (1)) FROM orders",
        "SELECT COUNT(DISTINCT AND (1)) FROM orders",
        "SELECT title FROM orders UNION ALL SELECT AND (OR (1)) FROM orders",
        "SELECT title, AND (OR (1)) FROM orders",
        "SELECT title FROM orders GROUP BY AND (OR (1))",
        "SELECT title FROM orders GROUP BY title HAVING AND (OR (1))",
        "SELECT title FROM orders ORDER BY AND (OR (1))",
        "SELECT title FROM orders o JOIN customers c ON AND (OR (1))",
    ] {
        let e = nesting(clause, &l).unwrap_err();
        assert!(e.message.contains("関数の入れ子"), "{clause}: {e:?}");
    }
}

#[test]
fn and_or_operators_nest_up_to_the_depth_limit() {
    let l = QueryLimits::default();
    // 演算子の右の括弧は、深さの上限まで入れ子にできる。
    for op in ["AND", "OR"] {
        let nest = |n: usize| {
            format!(
                "SELECT title FROM orders WHERE {}amount = 1{}",
                format!("title = 'x' {op} (").repeat(n),
                ")".repeat(n)
            )
        };
        let r = parse(&nest(l.max_ast_depth), &l);
        assert!(r.is_ok(), "{op}: {:?}", r.err());
        assert_eq!(
            limit(&nest(l.max_ast_depth + 1), &l),
            "max_ast_depth",
            "{op}"
        );
    }
    for left in [
        "title = 'x'",
        "title IS NULL",
        "title IS NOT NULL",
        "title IN ('x')",
        "title NOT IN ('x')",
        "title LIKE 'x'",
        "amount BETWEEN 1 AND 2",
        "amount = -1",
        "due = DATE '2026-01-01'",
        // 複数の語で書く型のリテラル。
        "due = TIMESTAMP WITH TIME ZONE '2026-01-01 09:00:00+00'",
        "due = TIMESTAMP(3) WITHOUT TIME ZONE '2026-01-01 09:00:00'",
        "due <> TIME WITH TIME ZONE '09:00:00+00'",
        "DOUBLE PRECISION '1' = amount",
        "title = CHARACTER VARYING 'x'",
        "title = CHARACTER VARYING(10) 'x'",
        "title = CHARACTER LARGE OBJECT 'x'",
        "amount = INT UNSIGNED '1'",
        "amount = UNSIGNED INTEGER '1'",
        "title = TEXT[] 'x'",
        "title = TEXT[3] 'x'",
        "(title = 'x')",
        "(title = 'x') IS TRUE",
        "amount = and",
        "amount = o.or",
        // 予約語などと同じ名前の、引用符の無い列。
        "1 = distinct",
        "distinct = 1",
        "(distinct = 1)",
        "1 = zone",
        "1 = o.zone",
        "1 = operator",
        "1 = time",
        "1 = similar",
        "1 = not AND div IS NULL",
        "1 = not AND in NOT IN (-1, 2)",
        "NOT and IS NULL",
        "NOT like = 1",
        "title NOT LIKE 'x'",
        "NOT like IS NOT NULL",
        "NOT like IN ('x')",
        "NOT like NOT IN ('x')",
        "NOT like LIKE 'x'",
        "NOT like BETWEEN 'a' AND 'z'",
        "NOT like IS NULL AND amount = 1",
        "NOT like IN ('x') AND amount = 1",
        "NOT like BETWEEN 'a' AND 'z' AND amount = 1",
        "NOT like BETWEEN 'a' AND 'z' AND amount BETWEEN 1 AND 2",
        "\"and\" = 1",
    ] {
        for op in ["AND", "OR"] {
            let sql = format!(
                "SELECT title FROM orders o WHERE {}amount = 1{}",
                format!("{left} {op} (").repeat(l.max_ast_depth - 1),
                ")".repeat(l.max_ast_depth - 1)
            );
            let r = parse(&sql, &l);
            assert!(r.is_ok(), "{left} {op}: {:?}", r.err());
        }
    }
    // 知らない構文の後と、`NOT AND(…)` とも読める列の後は、少なめの段数で拒否する。
    for (left, max) in [
        ("amount ! = 1", MAX_RESERVED_DEPTH),
        ("title COLLATE \"C\" = 'x'", MAX_RESERVED_DEPTH),
        ("title RLIKE NULL", MAX_RESERVED_DEPTH),
        ("o.case NOT IN (1)", MAX_RESERVED_DEPTH),
        ("o.case IN (1) AND o.interval = 1", MAX_RESERVED_DEPTH),
        ("NOT like BETWEEN amount AND 2", MAX_RESERVED_DEPTH),
        ("NOT like IN = 1", MAX_RESERVED_DEPTH),
        ("interval = 1", MAX_RESERVED_DEPTH),
        (
            "amount = 1 AND title RLIKE NULL BETWEEN 1 AND 2",
            MAX_RESERVED_DEPTH,
        ),
        ("1 = o.not", MAX_RESERVED_DEPTH / 2),
        ("1 = o.case", MAX_RESERVED_DEPTH / 2),
        ("1 = o.interval", MAX_RESERVED_DEPTH / 2),
    ] {
        let nest = |n: usize| {
            format!(
                "SELECT title FROM orders o WHERE {}amount = 1{}",
                format!("{left} AND (").repeat(n),
                ")".repeat(n)
            )
        };
        let r = nesting(&nest(max), &l);
        assert!(r.is_ok(), "{left}: {r:?}");
        let e = nesting(&nest(max + 1), &l).unwrap_err().limit.unwrap();
        assert_eq!(e.name, "max_ast_depth", "{left}");
        assert_eq!(e.max, MAX_RESERVED_DEPTH as u64, "{left}");
    }
}

#[test]
fn negated_columns_named_like_operators_nest_up_to_the_depth_limit() {
    let l = QueryLimits::default();
    // `NOT` の後の、演算子と同じ名前の列。リテラルは、部分集合が受け付けるどの書き方でもよい。
    for name in [
        "like", "ilike", "rlike", "regexp", "in", "between", "similar", "is", "notnull", "isnull",
        "and", "or", "xor", "collate", "div", "overlaps",
    ] {
        for tail in [
            "BETWEEN -1 AND 2",
            "NOT BETWEEN (-1) AND -(2)",
            "BETWEEN DATE '2026-01-01' AND TIMESTAMP(3) WITH TIME ZONE '2026-12-31'",
            "BETWEEN ('a') AND (TEXT[3] 'z')",
            "LIKE ('x%')",
            "NOT LIKE CHARACTER VARYING(10) 'x%'",
            "IN (-1, NULL)",
            "IS NOT NULL",
            "<> -1",
        ] {
            for op in ["AND", "OR"] {
                let sql = format!(
                    "SELECT title FROM orders WHERE {}amount = 1{}",
                    format!("NOT {name} {tail} {op} (").repeat(l.max_ast_depth - 1),
                    ")".repeat(l.max_ast_depth - 1)
                );
                let r = nesting(&sql, &l);
                assert!(r.is_ok(), "{name} {tail} {op}: {r:?}");
            }
        }
    }
}

#[test]
fn condition_depth_limit_is_inclusive_for_every_operator() {
    let l = QueryLimits::default();
    // 最も内側の条件で 1 段使う。
    for (before, after) in [
        ("NOT ", ""),
        ("", " IS NULL"),
        ("", " IS NOT NULL"),
        ("", " IS TRUE"),
        ("", " IS NOT TRUE"),
        ("", " IS FALSE"),
        ("", " IS NOT FALSE"),
    ] {
        let sql = |depth: usize, clause: &str, leaf: &str| {
            let n = depth - 1;
            // `IS TRUE` などは条件式の直後にだけ続けられるので、最も内側は括弧で囲む。
            format!(
                "SELECT title FROM orders {clause} {}({leaf}){}",
                before.repeat(n),
                after.repeat(n)
            )
        };
        for (clause, leaf) in [
            ("WHERE", "amount = 1"),
            ("GROUP BY title HAVING", "SUM(amount) = 1"),
        ] {
            let r = parse(&sql(l.max_ast_depth, clause, leaf), &l);
            assert!(r.is_ok(), "{before}{after} {clause}: {:?}", r.err());
            assert_eq!(
                limit(&sql(l.max_ast_depth + 1, clause, leaf), &l),
                "max_ast_depth",
                "{before}{after} {clause}"
            );
        }
    }
}

#[test]
fn expressions_at_the_node_limit_get_a_defined_result() {
    let l = QueryLimits::default();
    let filled = |unit: &str, words: usize| unit.repeat((l.max_ast_nodes - 16) / words);
    // 同じ演算子の連鎖は 1 段（リテラル数の上限いっぱいまで通る）。
    for op in ["AND", "OR"] {
        let terms = vec!["amount = 1"; l.max_literals];
        let sql = format!(
            "SELECT title FROM orders WHERE {}",
            terms[..l.max_ast_nodes / 4 - 2].join(&format!(" {op} "))
        );
        assert!(parse(&sql, &l).is_ok(), "{op}");
    }
    // 部分集合の外の式は、長さに依らず同じ理由で断る。
    for (unit, words) in [
        ("+title", 2),
        ("||title", 2),
        ("::int", 2),
        (" AND title", 2),
        (" OR title", 2),
    ] {
        let chain = filled(unit, words);
        for sql in [
            format!("SELECT title FROM orders WHERE title{chain}"),
            format!("SELECT title{chain} FROM orders"),
            format!("SELECT DISTINCT title FROM orders WHERE title{chain}"),
            format!("SELECT title FROM orders GROUP BY title{chain}"),
            format!("SELECT title FROM orders ORDER BY title{chain}"),
            format!("SELECT title FROM (SELECT title{chain}) t"),
        ] {
            let e = parse(&sql, &l).unwrap_err();
            assert_eq!(e.code, RejectCode::Unsupported, "{unit}: {e:?}");
            assert!(e.location.is_some(), "{unit}: {e:?}");
        }
    }
    // 条件の段数を使う式は、深さの上限で断る。
    for (unit, words) in [(" IS NULL", 2), (" IS NOT NULL", 3), (" IS TRUE", 2)] {
        let sql = format!(
            "SELECT title FROM orders WHERE title{}",
            filled(unit, words)
        );
        assert_eq!(limit(&sql, &l), "max_ast_depth", "{unit}");
    }
    let nots = format!(
        "SELECT title FROM orders WHERE {}title = 'x'",
        filled("NOT ", 1)
    );
    assert!(parse(&nots, &l).is_err());
}

#[test]
fn type_and_name_nesting_is_limited_before_parsing() {
    let l = QueryLimits::default();
    let types = |n: usize| {
        format!(
            "SELECT title FROM orders WHERE title = CAST(1 AS {}int{})",
            "ARRAY<".repeat(n),
            "> ".repeat(n)
        )
    };
    assert_eq!(code(&types(1)), RejectCode::Unsupported);
    assert_eq!(code(&types(MAX_TYPE_DEPTH)), RejectCode::Unsupported);
    assert_eq!(limit(&types(MAX_TYPE_DEPTH + 1), &l), "max_ast_depth");
    for unit in ["INTERVAL ", "INTERVAL - ", "a.", "a[1]."] {
        let sql = format!(
            "SELECT title FROM orders WHERE title = {}a",
            unit.repeat(l.max_ast_depth)
        );
        assert_eq!(limit(&sql, &l), "max_ast_depth", "{unit}");
    }
    // `array` という名前の列の比較と、予約語と同じ名前の列に続く括弧は、入れ子に数えない。
    let compared = vec!["o.array < 10 OR array < 10"; l.max_ast_depth * 2].join(" OR ");
    let r = parse(&format!("SELECT title FROM orders o WHERE {compared}"), &l);
    assert!(r.is_ok(), "{:?}", r.err());
    let nested = format!(
        "SELECT title FROM orders WHERE {}array < 10{}",
        "(".repeat(l.max_ast_depth),
        ")".repeat(l.max_ast_depth)
    );
    assert!(parse(&nested, &l).is_ok());
    for name in [
        "title", "o.rows", "o.end", "o.values", "o.on", "o.by", "o.where", "o.having", "o.select",
        "o.and", "o.or", "on", "by", "where", "having", "select", "and", "or",
    ] {
        let sql = format!(
            "SELECT title FROM orders o WHERE {}amount = 1{}",
            format!("1 == {name} AND (").repeat(MAX_RESERVED_DEPTH * 2),
            ")".repeat(MAX_RESERVED_DEPTH * 2)
        );
        let r = parse(&sql, &l);
        assert!(r.is_ok(), "{name}: {:?}", r.err());
    }
    // 予約語の後の括弧は、固定の上限ちょうどまで通る。
    let nots = format!(
        "SELECT title FROM orders WHERE {}amount = 1{}",
        "NOT (".repeat(MAX_RESERVED_DEPTH),
        ")".repeat(MAX_RESERVED_DEPTH)
    );
    assert!(parse(&nots, &l).is_ok());
    // 固定の上限で断ったときは、その値を返す。
    let e = parse(
        &format!(
            "SELECT title FROM orders WHERE {}amount = 1{}",
            "NOT (".repeat(MAX_RESERVED_DEPTH + 1),
            ")".repeat(MAX_RESERVED_DEPTH + 1)
        ),
        &l,
    )
    .unwrap_err();
    assert_eq!(e.limit.unwrap().max, MAX_RESERVED_DEPTH as u64);
    assert!(
        e.message.contains(&format!("（{MAX_RESERVED_DEPTH}）")),
        "{}",
        e.message
    );
    // 列の名前としての `interval` と `case` は使える。
    let cols = vec!["o.interval = 1 AND \"interval\" = 2 AND o.case = 3"; MAX_RESERVED_DEPTH * 2]
        .join(" OR ");
    let r = parse(&format!("SELECT o.interval FROM orders o WHERE {cols}"), &l);
    assert!(r.is_ok(), "{:?}", r.err());
}

#[test]
fn only_one_select_statement_is_read() {
    for ok_sql in [
        "SELECT title FROM orders;",
        "; SELECT title FROM orders ;;",
        "-- 注釈\n SELECT title FROM orders",
        "(SELECT title FROM orders",
    ] {
        let r = parse(ok_sql, &QueryLimits::default());
        assert_eq!(r.is_ok(), !ok_sql.starts_with('('), "{ok_sql}: {r:?}");
    }
    for (sql, want) in [
        ("", RejectCode::Unsupported),
        (
            "SELECT title FROM orders; DROP TABLE orders",
            RejectCode::Unsupported,
        ),
        ("EXPLAIN SELECT title FROM orders", RejectCode::Unsupported),
        (
            "SELECT title FROM orders WHERE CASE WHEN CASE",
            RejectCode::Unsupported,
        ),
        (
            "SELECT title FROM orders WHERE amount = 1 2",
            RejectCode::SyntaxError,
        ),
        (
            "WITH a AS (SELECT 1) DELETE FROM orders )",
            RejectCode::Unsupported,
        ),
        ("(DELETE FROM orders)", RejectCode::Unsupported),
        (
            "SELECT title FROM orders WHERE EXISTS (UPDATE orders SET a = 1)",
            RejectCode::Unsupported,
        ),
        (
            "SELECT title FROM (UPDATE orders SET a = 1)",
            RejectCode::Unsupported,
        ),
        ("VALUES (1", RejectCode::Unsupported),
        ("SELEC title FROM orders", RejectCode::SyntaxError),
        ("FROM orders SELECT title", RejectCode::SyntaxError),
        ("\"SELECT\" title", RejectCode::SyntaxError),
    ] {
        assert_eq!(code(sql), want, "{sql}");
    }
    // ほかの文を断るときは、文の始まりの位置を返す。
    let e = parse("DELETE FROM orders", &QueryLimits::default()).unwrap_err();
    assert_eq!(e.location.unwrap().column, 1);
}
