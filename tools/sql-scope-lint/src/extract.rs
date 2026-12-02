//! Rust ソースから、sqlx に渡した SQL を取り出す。
//!
//! 対象は `sqlx::query` 系の関数（[`SINKS`]）の第 1 引数。`sqlx::` で修飾した呼び出しと、
//! `use sqlx::{query, ...}` で取り込んだ名前の呼び出しを見る。第 1 引数が次のどれかなら SQL を復元する:
//!
//! - 文字列リテラル（`"..."`・`r#"..."#`）
//! - `concat!` に文字列リテラルだけを並べたもの
//! - 同じファイルの `const X: &str = <上のどれか>` を指す名前
//!
//! それ以外（`&format!(...)`・変数・`QueryBuilder`）は**動的**として位置だけ返す（静的には検査できない）。
//! `#[cfg(test)]` の中と `#[test]` 関数は飛ばす。マクロ呼び出しの引数の中（`tokio::join!(...)` 等）は
//! syn が式として読めないため見えない。

use std::collections::{HashMap, HashSet};

use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::Visit;
use syn::{Attribute, Expr, Lit, Token};

/// SQL を受け取る sqlx の関数名。
pub const SINKS: &[&str] = &[
    "query",
    "query_as",
    "query_scalar",
    "query_with",
    "query_as_with",
    "query_scalar_with",
];

/// 取り出した SQL 1 本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlSite {
    /// 呼び出し（関数名）の行（1 始まり）。
    pub call_line: usize,
    /// SQL のリテラルが始まる行（1 始まり）。`const` を指すときは `const` の行。
    pub sql_line: usize,
    /// `const` を指しているか（`sql_line` は呼び出しから離れた定義の行）。
    pub via_const: bool,
    pub sql: String,
}

/// 1 ファイル分の結果。
#[derive(Debug, Default, Clone)]
pub struct Extracted {
    pub sites: Vec<SqlSite>,
    /// 動的に組み立てた SQL を渡している呼び出しの行。
    pub dynamic: Vec<usize>,
}

/// ソースから SQL を取り出す。
pub fn extract(src: &str) -> Result<Extracted, String> {
    let file = syn::parse_file(src).map_err(|e| format!("Rust ソースを読めない: {e}"))?;
    let mut pre = Prepass::default();
    pre.visit_file(&file);
    let mut v = Calls {
        scopes: Vec::new(),
        imported: pre.imported,
        out: Extracted::default(),
    };
    v.visit_file(&file);
    v.out.sites.sort_by_key(|s| s.call_line);
    v.out.dynamic.sort_unstable();
    Ok(v.out)
}

fn is_test_attr(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        if a.path().is_ident("test") {
            return true;
        }
        a.path().is_ident("cfg")
            && a.meta
                .require_list()
                .is_ok_and(|l| l.tokens.to_string().trim() == "test")
    })
}

/// 1 周目: `use sqlx::...` で取り込んだ名前を集める。
#[derive(Default)]
struct Prepass {
    imported: HashSet<String>,
}

/// 名前 → （SQL, 定義の行）。
type Consts = HashMap<String, (String, usize)>;

/// 並んだ項目（ファイル・モジュール・ブロック）の中の `const` の SQL。テスト用のものは含めない。
fn consts_of<'a>(items: impl Iterator<Item = &'a syn::Item>) -> Consts {
    items
        .filter_map(|it| match it {
            syn::Item::Const(c) if !is_test_attr(&c.attrs) => {
                literal_sql(&c.expr, &[]).map(|sql| (c.ident.to_string(), sql))
            }
            _ => None,
        })
        .collect()
}

impl<'ast> Visit<'ast> for Prepass {
    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        collect_use(&u.tree, false, &mut self.imported);
    }
}

fn collect_use(tree: &syn::UseTree, under_sqlx: bool, out: &mut HashSet<String>) {
    match tree {
        syn::UseTree::Path(p) => collect_use(&p.tree, under_sqlx || p.ident == "sqlx", out),
        syn::UseTree::Name(n) if under_sqlx && SINKS.contains(&n.ident.to_string().as_str()) => {
            out.insert(n.ident.to_string());
        }
        syn::UseTree::Rename(r) if under_sqlx && SINKS.contains(&r.ident.to_string().as_str()) => {
            out.insert(r.rename.to_string());
        }
        syn::UseTree::Group(g) => {
            for t in &g.items {
                collect_use(t, under_sqlx, out);
            }
        }
        _ => {}
    }
}

/// 式がリテラル（か、その `concat!`・見えている `const`）なら SQL と開始行。`scopes` は内側が後ろ。
fn literal_sql(e: &Expr, scopes: &[Consts]) -> Option<(String, usize)> {
    match e {
        Expr::Lit(l) => match &l.lit {
            Lit::Str(s) => Some((s.value(), s.span().start().line)),
            _ => None,
        },
        Expr::Reference(r) => literal_sql(&r.expr, scopes),
        Expr::Paren(p) => literal_sql(&p.expr, scopes),
        Expr::Group(g) => literal_sql(&g.expr, scopes),
        Expr::Macro(m) if m.mac.path.is_ident("concat") => {
            let parts = m
                .mac
                .parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
                .ok()?;
            let mut sql = String::new();
            for p in &parts {
                sql.push_str(&literal_sql(p, scopes)?.0);
            }
            Some((sql, m.span().start().line))
        }
        Expr::Path(p) => {
            // 同じ名前は内側の定義が優先（Rust の名前解決と同じ）。
            let id = p.path.get_ident()?.to_string();
            scopes.iter().rev().find_map(|c| c.get(&id)).cloned()
        }
        _ => None,
    }
}

/// 2 周目: sqlx の呼び出しを集める。
struct Calls {
    /// 見えている `const`（ファイル → モジュール → ブロックの順に積む）。
    scopes: Vec<Consts>,
    imported: HashSet<String>,
    out: Extracted,
}

impl Calls {
    fn is_sink(&self, path: &syn::Path) -> bool {
        let segs: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
        match segs.as_slice() {
            // `use sqlx::query as q` のような別名もここで拾う（imported は取り込んだ後の名前）。
            [only] => self.imported.contains(only),
            [.., last] => SINKS.contains(&last.as_str()) && segs.iter().any(|s| s == "sqlx"),
            [] => false,
        }
    }
}

impl<'ast> Visit<'ast> for Calls {
    fn visit_file(&mut self, f: &'ast syn::File) {
        self.scopes.push(consts_of(f.items.iter()));
        syn::visit::visit_file(self, f);
        self.scopes.pop();
    }

    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if is_test_attr(&m.attrs) {
            return;
        }
        let items = m.content.as_ref().map_or(&[][..], |(_, i)| i.as_slice());
        self.scopes.push(consts_of(items.iter()));
        syn::visit::visit_item_mod(self, m);
        self.scopes.pop();
    }

    fn visit_block(&mut self, b: &'ast syn::Block) {
        self.scopes
            .push(consts_of(b.stmts.iter().filter_map(|st| match st {
                syn::Stmt::Item(it) => Some(it),
                _ => None,
            })));
        syn::visit::visit_block(self, b);
        self.scopes.pop();
    }

    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        if !is_test_attr(&f.attrs) {
            syn::visit::visit_item_fn(self, f);
        }
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        if !is_test_attr(&f.attrs) {
            syn::visit::visit_impl_item_fn(self, f);
        }
    }

    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if let Expr::Path(p) = &*c.func {
            if self.is_sink(&p.path) {
                let call_line = p.span().start().line;
                let arg = c.args.first();
                let via_const = matches!(arg, Some(Expr::Path(_)));
                match arg.and_then(|a| literal_sql(a, &self.scopes)) {
                    Some((sql, sql_line)) => self.out.sites.push(SqlSite {
                        call_line,
                        sql_line,
                        via_const,
                        sql,
                    }),
                    None => self.out.dynamic.push(call_line),
                }
            }
        }
        syn::visit::visit_expr_call(self, c);
    }
}

/// 行に `// <marker>: allow(<理由>)` があれば理由（空でないもの）。
pub fn allow_reason<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    let comment = &line[line.find("//")?..];
    let rest = &comment[comment.find(marker)? + marker.len()..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix("allow(")?;
    let reason = rest[..rest.find(')')?].trim();
    (!reason.is_empty()).then_some(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_literals_consts_concat_and_dynamic() {
        let src = r##"
use sqlx::{query as q2, Row};
const SQL: &str = "SELECT 1 FROM c";
async fn f(pool: &sqlx::PgPool, t: &str) {
    sqlx::query("SELECT 1 FROM a").execute(pool).await;
    sqlx::query_as::<_, (i32,)>(r#"SELECT 1
        FROM b"#);
    sqlx::query(SQL);
    sqlx::query(concat!("SELECT 1 ", "FROM d"));
    sqlx::query(&format!("SELECT {t}"));
    q2("SELECT 1 FROM e");
    query("SELECT 1 FROM not_sqlx");
}
#[cfg(test)]
mod tests { fn g() { sqlx::query("SELECT 1 FROM test_only"); } }
#[test]
fn h() { sqlx::query("SELECT 1 FROM test_fn"); }
"##;
        let x = extract(src).unwrap();
        let sqls: Vec<&str> = x.sites.iter().map(|s| s.sql.as_str()).collect();
        assert_eq!(
            sqls,
            vec![
                "SELECT 1 FROM a",
                "SELECT 1\n        FROM b",
                "SELECT 1 FROM c",
                "SELECT 1 FROM d",
                "SELECT 1 FROM e",
            ]
        );
        assert_eq!(x.sites[0].call_line, 5);
        assert_eq!(x.sites[2].sql_line, 3);
        assert_eq!(x.dynamic, vec![10]);
    }

    #[test]
    fn consts_resolve_lexically_and_skip_tests() {
        let src = r#"
fn a() {
    const SQL: &str = "DELETE FROM a";
    sqlx::query(SQL);
}
fn b() {
    const SQL: &str = "DELETE FROM b";
    sqlx::query(SQL);
}
const TOP: &str = "DELETE FROM top";
fn c() { sqlx::query(TOP); }
#[cfg(test)]
mod tests { const TOP: &str = "DELETE FROM test"; }
"#;
        let x = extract(src).unwrap();
        let got: Vec<(&str, bool)> = x
            .sites
            .iter()
            .map(|s| (s.sql.as_str(), s.via_const))
            .collect();
        assert_eq!(
            got,
            vec![
                ("DELETE FROM a", true),
                ("DELETE FROM b", true),
                ("DELETE FROM top", true)
            ]
        );
    }

    #[test]
    fn rejects_unparsable_source() {
        assert!(extract("fn (").is_err());
    }

    #[test]
    fn allow_reason_requires_comment_and_reason() {
        let m = "tenant-sql";
        assert_eq!(
            allow_reason("  // tenant-sql: allow(横断 GC)", m),
            Some("横断 GC")
        );
        assert_eq!(allow_reason("x // tenant-sql:allow( r )", m), Some("r"));
        assert_eq!(allow_reason("// tenant-sql: allow()", m), None);
        assert_eq!(allow_reason("\"tenant-sql: allow(x)\"", m), None);
        assert_eq!(allow_reason("// org-sql: allow(x)", m), None);
        assert_eq!(allow_reason("// tenant-sql allow(x)", m), None);
    }
}
