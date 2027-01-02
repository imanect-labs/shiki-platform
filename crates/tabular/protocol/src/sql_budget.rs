//! SQL の解析の手数と深さの上限。
//!
//! 表ファイルの SQL（[`crate::sql_guard`]）と構造化データの SQL（`data` クレートの `sql::parse`）が同じものを使う。
//! [`parse_within`] は元の方言のまま解析の手数と深さを数え、上限を超えたところで解析を打ち切る。

use std::any::TypeId;
use std::cell::Cell;
use std::iter::Peekable;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::str::Chars;
use std::time::{Duration, Instant};

use sqlparser::ast::{ColumnOption, Expr, GranteesType, Ident, ObjectNamePart, Statement};
use sqlparser::dialect::{Dialect, Precedence};
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, TokenWithSpan, Whitespace};

/// SQL の解析の手数の上限（解析が方言に問い合わせるごとに 1 手。普通の SQL では 1 語につき数手）。
pub const MAX_PARSE_STEPS: usize = 200_000;

/// SQL の解析の深さの上限（式の要素の中で、さらに式の要素を読む段数）。
pub const MAX_PARSE_DEPTH: usize = 64;

/// SQL の解析の時間の上限。
///
/// 手数の数え漏れに備えた外側の安全網で、普通の SQL では届かない（構造化データのコンパイルの `MAX_COMPILE_MS` と同じ値）。
pub const MAX_PARSE_TIME: Duration = Duration::from_millis(500);

/// 経過時間を確かめる間隔（手数）。
const TIME_CHECK_STEPS: usize = 16;

/// 解析が超えた上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exceeded {
    /// 手数。
    Steps,
    /// 深さ。
    Depth,
    /// 時間。
    Time,
}

/// 解析の上限。
#[derive(Debug, Clone, Copy)]
pub struct ParseLimits {
    /// 手数。
    pub steps: usize,
    /// 深さ。
    pub depth: usize,
    /// 時間。
    pub time: Duration,
}

impl Default for ParseLimits {
    fn default() -> Self {
        ParseLimits {
            steps: MAX_PARSE_STEPS,
            depth: MAX_PARSE_DEPTH,
            time: MAX_PARSE_TIME,
        }
    }
}

/// `inner` の方言で `tokens` を、`limits` まで解析する。
///
/// 上限を超えたら、解析の誤りとは区別して [`Exceeded`] を返す（巻き戻しで抜ける）。`tokens` は元の方言で
/// 字句化したもの。
pub fn parse_within<D: Dialect, T>(
    inner: D,
    limits: ParseLimits,
    mut tokens: Vec<TokenWithSpan>,
    read: impl FnOnce(Parser<'_>) -> T,
) -> Result<T, Exceeded> {
    squeeze_whitespace(&mut tokens);
    let dialect = Budgeted::new(inner, limits);
    // 途中の状態（方言・語・構文木）はすべてこの中で作って捨てるので、抜けた後に残らない。
    catch_unwind(AssertUnwindSafe(|| {
        read(Parser::new(&dialect).with_tokens_with_locations(tokens))
    }))
    .map_err(|cause| match cause.downcast::<Exceeded>() {
        Ok(over) => *over,
        Err(other) => resume_unwind(other),
    })
}

/// 続いた空白と注釈を 1 語にまとめる（語の位置は残る）。
///
/// パーサは空白の有無と `/*+ … */` の形の注釈を見る所があるので、空白は 1 つ残し、その形の注釈があればそれを残す。
fn squeeze_whitespace(tokens: &mut Vec<TokenWithSpan>) {
    tokens.dedup_by(|next, kept| {
        let (Token::Whitespace(n), Token::Whitespace(k)) = (&next.token, &kept.token) else {
            return false;
        };
        if is_hint(n) && !is_hint(k) {
            std::mem::swap(next, kept);
        }
        true
    });
}

/// `/*+ … */`・`--+ …` の形の注釈（`+` の前に英数字があってもよい）か。
fn is_hint(w: &Whitespace) -> bool {
    match w {
        Whitespace::SingleLineComment { comment, .. } | Whitespace::MultiLineComment(comment) => {
            comment
                .split_once('+')
                .is_some_and(|(head, _)| head.chars().all(|c| c.is_ascii_alphanumeric()))
        }
        Whitespace::Space | Whitespace::Newline | Whitespace::Tab => false,
    }
}

/// 解析の手数と深さを数える方言（ほかは `inner` と同じ）。
#[derive(Debug)]
struct Budgeted<D> {
    inner: D,
    limits: ParseLimits,
    start: Instant,
    used: Cell<usize>,
    depth: Cell<usize>,
    /// 深さを数え終えた `parse_prefix` の中からの呼び直しか。
    counted: Cell<bool>,
}

impl<D> Budgeted<D> {
    fn new(inner: D, limits: ParseLimits) -> Self {
        Budgeted {
            inner,
            limits,
            start: Instant::now(),
            used: Cell::new(0),
            depth: Cell::new(0),
            counted: Cell::new(false),
        }
    }

    /// 1 手進める。上限を超えたら、解析を抜ける。
    fn step(&self) {
        let used = self.used.get() + 1;
        self.used.set(used);
        if used > self.limits.steps {
            resume_unwind(Box::new(Exceeded::Steps));
        }
        if used.is_multiple_of(TIME_CHECK_STEPS) && self.start.elapsed() > self.limits.time {
            resume_unwind(Box::new(Exceeded::Time));
        }
    }
}

/// 引数の無い設定のメソッドを、元の方言へ渡す。
macro_rules! forward_flags {
    ($($name:ident),+ $(,)?) => { $(fn $name(&self) -> bool { self.step(); self.inner.$name() })+ };
}

// 渡し忘れると元の方言と読み方が変わる。sqlparser を上げてメソッドが増えたときも、ここで気づく。
#[deny(clippy::missing_trait_methods)]
impl<D: Dialect> Dialect for Budgeted<D> {
    fn dialect(&self) -> TypeId {
        self.inner.dialect()
    }

    fn parse_prefix(&self, parser: &mut Parser<'_>) -> Option<Result<Expr, ParserError>> {
        if self.counted.replace(false) {
            return self.inner.parse_prefix(parser);
        }
        self.step();
        let depth = self.depth.get() + 1;
        if depth > self.limits.depth {
            resume_unwind(Box::new(Exceeded::Depth));
        }
        // 読み始めと読み終わりの両方を見るため、ここから呼び直す。
        self.depth.set(depth);
        self.counted.set(true);
        let read = parser.parse_prefix();
        self.depth.set(depth - 1);
        Some(read)
    }

    fn is_delimited_identifier_start(&self, ch: char) -> bool {
        self.inner.is_delimited_identifier_start(ch)
    }
    fn is_nested_delimited_identifier_start(&self, ch: char) -> bool {
        self.inner.is_nested_delimited_identifier_start(ch)
    }
    fn peek_nested_delimited_identifier_quotes(
        &self,
        chars: Peekable<Chars<'_>>,
    ) -> Option<(char, Option<char>)> {
        self.inner.peek_nested_delimited_identifier_quotes(chars)
    }
    fn identifier_quote_style(&self, identifier: &str) -> Option<char> {
        self.inner.identifier_quote_style(identifier)
    }
    fn is_identifier_start(&self, ch: char) -> bool {
        self.inner.is_identifier_start(ch)
    }
    fn is_identifier_part(&self, ch: char) -> bool {
        self.inner.is_identifier_part(ch)
    }
    fn is_custom_operator_part(&self, ch: char) -> bool {
        self.inner.is_custom_operator_part(ch)
    }
    fn parse_infix(
        &self,
        parser: &mut Parser<'_>,
        expr: &Expr,
        precedence: u8,
    ) -> Option<Result<Expr, ParserError>> {
        self.inner.parse_infix(parser, expr, precedence)
    }
    fn get_next_precedence(&self, parser: &Parser<'_>) -> Option<Result<u8, ParserError>> {
        self.step();
        self.inner.get_next_precedence(parser)
    }
    fn get_next_precedence_default(&self, parser: &Parser<'_>) -> Result<u8, ParserError> {
        self.inner.get_next_precedence_default(parser)
    }
    fn parse_statement(&self, parser: &mut Parser<'_>) -> Option<Result<Statement, ParserError>> {
        self.inner.parse_statement(parser)
    }
    fn parse_column_option(
        &self,
        parser: &mut Parser<'_>,
    ) -> Result<Option<Result<Option<ColumnOption>, ParserError>>, ParserError> {
        self.inner.parse_column_option(parser)
    }
    fn prec_value(&self, prec: Precedence) -> u8 {
        self.inner.prec_value(prec)
    }
    fn prec_unknown(&self) -> u8 {
        self.inner.prec_unknown()
    }
    fn is_reserved_for_identifier(&self, kw: Keyword) -> bool {
        self.step();
        self.inner.is_reserved_for_identifier(kw)
    }
    fn get_reserved_keywords_for_select_item_operator(&self) -> &[Keyword] {
        self.inner.get_reserved_keywords_for_select_item_operator()
    }
    fn get_reserved_grantees_types(&self) -> &[GranteesType] {
        self.inner.get_reserved_grantees_types()
    }
    fn is_column_alias(&self, kw: &Keyword, parser: &mut Parser<'_>) -> bool {
        self.step();
        self.inner.is_column_alias(kw, parser)
    }
    fn is_select_item_alias(&self, explicit: bool, kw: &Keyword, parser: &mut Parser<'_>) -> bool {
        self.step();
        self.inner.is_select_item_alias(explicit, kw, parser)
    }
    fn is_table_factor(&self, kw: &Keyword, parser: &mut Parser<'_>) -> bool {
        self.step();
        self.inner.is_table_factor(kw, parser)
    }
    fn is_table_alias(&self, kw: &Keyword, parser: &mut Parser<'_>) -> bool {
        self.step();
        self.inner.is_table_alias(kw, parser)
    }
    fn is_table_factor_alias(&self, explicit: bool, kw: &Keyword, parser: &mut Parser<'_>) -> bool {
        self.step();
        self.inner.is_table_factor_alias(explicit, kw, parser)
    }
    fn is_identifier_generating_function_name(
        &self,
        ident: &Ident,
        name_parts: &[ObjectNamePart],
    ) -> bool {
        self.inner
            .is_identifier_generating_function_name(ident, name_parts)
    }

    forward_flags! {
            supports_string_literal_backslash_escape,
            ignores_wildcard_escapes,
            supports_unicode_string_literal,
            supports_filter_during_aggregation,
            supports_window_clause_named_window_reference,
            supports_within_after_array_aggregation,
            supports_partition_by_after_order_by,
            supports_array_join_syntax,
            supports_group_by_expr,
            supports_group_by_with_modifier,
            supports_left_associative_joins_without_parens,
            supports_outer_join_operator,
            supports_cross_join_constraint,
            supports_connect_by,
            supports_execute_immediate,
            supports_match_recognize,
            supports_in_empty_list,
            supports_start_transaction_modifier,
            supports_end_transaction_modifier,
            supports_named_fn_args_with_eq_operator,
            supports_named_fn_args_with_colon_operator,
            supports_named_fn_args_with_assignment_operator,
            supports_named_fn_args_with_rarrow_operator,
            supports_named_fn_args_with_expr_name,
            supports_numeric_prefix,
            supports_numeric_literal_underscores,
            supports_window_function_null_treatment_arg,
            supports_dictionary_syntax,
            support_map_literal_syntax,
            supports_lambda_functions,
            supports_parenthesized_set_variables,
            supports_comma_separated_set_assignments,
            supports_update_order_by,
            supports_select_wildcard_except,
            convert_type_before_value,
            supports_triple_quoted_string,
            supports_trailing_commas,
            supports_limit_comma,
            supports_string_literal_concatenation,
            supports_string_literal_concatenation_with_newline,
            supports_projection_trailing_commas,
            supports_from_trailing_commas,
            supports_column_definition_trailing_commas,
            supports_object_name_double_dot_notation,
            supports_struct_literal,
            supports_empty_projections,
            supports_select_expr_star,
            supports_from_first_select,
            supports_from_first_insert,
            supports_pipe_operator,
            supports_user_host_grantee,
            supports_match_against,
            supports_select_wildcard_exclude,
            supports_select_exclude,
            supports_create_table_multi_schema_info_sources,
            supports_select_modifiers,
            describe_requires_table_keyword,
            allow_extract_custom,
            allow_extract_single_quotes,
            supports_extract_comma_syntax,
            supports_subquery_as_function_arg,
            supports_create_view_comment_syntax,
            supports_array_typedef_without_element_type,
            supports_parens_around_table_factor,
            supports_values_as_table_factor,
            supports_dollar_placeholder,
            supports_dollar_as_money_prefix,
            supports_create_index_with_clause,
            require_interval_qualifier,
            supports_explain_with_utility_options,
            supports_asc_desc_in_column_definition,
            supports_factorial_operator,
            supports_bitwise_shift_operators,
            supports_nested_comments,
            supports_multiline_comment_hints,
            supports_eq_alias_assignment,
            supports_try_convert,
            supports_bang_not_operator,
            supports_listen_notify,
            supports_load_data,
            supports_load_extension,
            supports_top_before_distinct,
            supports_boolean_literals,
            supports_show_like_before_in,
            supports_comment_on,
            supports_create_table_select,
            supports_partiql,
            supports_constraint_keyword_without_name,
            supports_key_column_option,
            supports_table_sample_before_alias,
            supports_insert_set,
            supports_insert_table_function,
            supports_insert_table_query,
            supports_insert_format,
            supports_insert_table_alias,
            supports_set_stmt_without_operator,
            supports_table_versioning,
            supports_string_escape_constant,
            supports_table_hints,
            requires_single_line_comment_whitespace,
            supports_array_typedef_with_brackets,
            supports_geometric_types,
            supports_order_by_all,
            supports_set_names,
            supports_space_separated_column_options,
            supports_alter_column_type_using,
            supports_comma_separated_drop_column_list,
            supports_notnull_operator,
            supports_data_type_signed_suffix,
            supports_interval_options,
            supports_create_table_like_parenthesized,
            supports_semantic_view_table_factor,
            supports_quote_delimited_string,
            supports_comment_optimizer_hint,
            supports_double_ampersand_operator,
            supports_binary_kw_as_cast,
            supports_select_wildcard_replace,
            supports_select_wildcard_ilike,
            supports_select_wildcard_rename,
            supports_select_wildcard_with_alias,
            supports_optimize_table,
            supports_install,
            supports_detach,
            supports_prewhere,
            supports_with_fill,
            supports_limit_by,
            supports_interpolate,
            supports_settings,
            supports_select_format,
            supports_comma_separated_trim,
            supports_cte_without_as,
            supports_select_item_multi_column_alias,
            supports_xml_expressions,
            supports_create_table_using,
            supports_long_type_as_bigint,
            supports_map_literal_with_angle_brackets,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::dialect::{GenericDialect, PostgreSqlDialect};
    use sqlparser::tokenizer::Tokenizer;

    const SQLS: &[&str] = &[
        "SELECT a, \"b c\", count(*) AS n FROM data d WHERE d.a >= 1 AND b LIKE 'x%' GROUP BY 1, 2 ORDER BY n DESC LIMIT 5",
        "WITH t AS (SELECT * FROM data) SELECT CAST(a AS INT), b::text -- 注釈\n  FROM t /* 注釈 */ JOIN u ON t.id = u.id",
        "SELECT CASE WHEN a BETWEEN 1 AND 2 THEN DATE '2026-01-01' ELSE NULL END, sum(a) OVER (PARTITION BY b) FROM data",
        "SELECT a[1], a -> 'k', INTERVAL '1' DAY, EXTRACT(YEAR FROM d), x IS NOT NULL FROM data WHERE a IN (1, 2)",
        // 空白の有無と注釈の形で読み方が変わるもの。
        "SELECT  /*+ x */  a FROM data",
        "SELECT /* y */ --+ x\n a FROM data",
        "SELECT :  a FROM data",
        "SELECT @  a FROM data",
        "SELECT :a, @a FROM data",
        "SELECT FROM WHERE",
    ];

    fn words<D: Dialect>(d: &D, sql: &str) -> Vec<TokenWithSpan> {
        Tokenizer::new(d, sql).tokenize_with_location().unwrap()
    }

    /// 上限付きの解析の結果。
    fn within<D: Dialect>(d: D, limits: ParseLimits, sql: &str) -> Result<String, Exceeded> {
        let tokens = words(&d, sql);
        parse_within(d, limits, tokens, |mut p| format!("{:?}", p.parse_query()))
    }

    /// 元の方言のままの解析の結果。
    fn plain<D: Dialect>(d: &D, sql: &str) -> String {
        let tokens = words(d, sql);
        let mut p = Parser::new(d).with_tokens_with_locations(tokens);
        format!("{:?}", p.parse_query())
    }

    fn steps(steps: usize) -> ParseLimits {
        ParseLimits {
            steps,
            ..ParseLimits::default()
        }
    }

    #[test]
    fn reads_the_same_as_the_inner_dialect() {
        for sql in SQLS {
            let generic = within(GenericDialect {}, ParseLimits::default(), sql);
            assert_eq!(generic, Ok(plain(&GenericDialect {}, sql)), "{sql}");
            let postgres = within(PostgreSqlDialect {}, ParseLimits::default(), sql);
            assert_eq!(postgres, Ok(plain(&PostgreSqlDialect {}, sql)), "{sql}");
        }
    }

    #[test]
    fn the_limit_is_inclusive_and_stops_at_once() {
        let max = 20;
        let dialect = Budgeted::new(GenericDialect {}, steps(max));
        for _ in 0..max {
            assert!(dialect.supports_limit_by());
        }
        let over = catch_unwind(AssertUnwindSafe(|| dialect.supports_limit_by())).unwrap_err();
        assert_eq!(over.downcast_ref(), Some(&Exceeded::Steps));
        assert_eq!(dialect.used.get(), max + 1);

        // 式の所でも表の所でも、上限を超えると結果を返さない。
        for sql in [
            format!("SELECT {} FROM data", vec!["a"; max].join(", ")),
            format!("SELECT 1 FROM {}", vec!["a"; max].join(", ")),
        ] {
            assert_eq!(
                within(GenericDialect {}, steps(max), &sql),
                Err(Exceeded::Steps)
            );
            assert!(within(GenericDialect {}, ParseLimits::default(), &sql).is_ok());
        }
    }

    #[test]
    fn the_depth_limit_is_inclusive_and_counts_nesting_only() {
        let depth = |depth: usize| ParseLimits {
            depth,
            ..ParseLimits::default()
        };
        // 括弧 `n` 段と、その中の列で `n + 1` 段。
        let nest = |n: usize| format!("SELECT {}a{} FROM data", "(".repeat(n), ")".repeat(n));
        let max = 20;
        for dialect_is_generic in [true, false] {
            let read = |limits, sql: &str| {
                if dialect_is_generic {
                    within(GenericDialect {}, limits, sql)
                } else {
                    within(PostgreSqlDialect {}, limits, sql)
                }
            };
            assert!(read(depth(max), &nest(max - 1)).is_ok_and(|r| r.starts_with("Ok(")));
            assert_eq!(read(depth(max), &nest(max)), Err(Exceeded::Depth));
            // 並べるだけなら深くならない。
            let flat = format!("SELECT {} FROM data", vec!["(a + 1)"; max * 2].join(", "));
            assert!(read(depth(2), &flat).is_ok_and(|r| r.starts_with("Ok(")));
        }
    }

    #[test]
    fn the_time_limit_also_stops() {
        let sql = format!(
            "SELECT {} FROM data",
            vec!["a"; TIME_CHECK_STEPS].join(", ")
        );
        let tokens = words(&GenericDialect {}, &sql);
        let read = |mut p: Parser<'_>| p.parse_query().is_ok();
        let limits = ParseLimits {
            time: Duration::ZERO,
            ..ParseLimits::default()
        };
        let over = parse_within(GenericDialect {}, limits, tokens, read);
        assert_eq!(over, Err(Exceeded::Time));
    }

    #[test]
    fn other_panics_pass_through() {
        let caught = catch_unwind(|| {
            parse_within(GenericDialect {}, steps(1), Vec::new(), |_| -> () {
                resume_unwind(Box::new("別の理由"))
            })
        });
        assert!(caught.unwrap_err().is::<&str>());
    }
}
