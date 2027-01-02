//! SQL 前段面の名前・式の小さな部品（列の参照・テーブル名・`ON` 式・`pg_*` の拒否）。

use sqlparser::ast::{
    BinaryOperator, Expr, Ident, ObjectName, ObjectNamePart, Query, SetExpr, TableFactor,
    UnaryOperator,
};

use super::ast::{Col, Loc};
use super::parse::{loc, unsupported};
use crate::query::reject::{QueryRejection, RejectCode};

type R<T> = Result<T, QueryRejection>;

/// 括弧を外す。
pub(crate) fn strip(e: &Expr) -> &Expr {
    let mut e = e;
    while let Expr::Nested(x) = e {
        e = x;
    }
    e
}

/// 式の位置（左端の項の位置。左の項を順にたどるだけで、式の全体は見ない）。
pub(crate) fn at(e: &Expr) -> Loc {
    let mut e = e;
    loop {
        e = match e {
            Expr::Nested(x)
            | Expr::IsNull(x)
            | Expr::IsNotNull(x)
            | Expr::IsTrue(x)
            | Expr::IsNotTrue(x)
            | Expr::IsFalse(x)
            | Expr::IsNotFalse(x)
            | Expr::IsUnknown(x)
            | Expr::IsNotUnknown(x)
            | Expr::IsDistinctFrom(x, _)
            | Expr::IsNotDistinctFrom(x, _)
            | Expr::BinaryOp { left: x, .. }
            | Expr::AnyOp { left: x, .. }
            | Expr::AllOp { left: x, .. }
            | Expr::UnaryOp { expr: x, .. }
            | Expr::Cast { expr: x, .. }
            | Expr::Collate { expr: x, .. }
            | Expr::AtTimeZone { timestamp: x, .. }
            | Expr::InList { expr: x, .. }
            | Expr::InSubquery { expr: x, .. }
            | Expr::InUnnest { expr: x, .. }
            | Expr::Between { expr: x, .. }
            | Expr::Like { expr: x, .. }
            | Expr::ILike { expr: x, .. }
            | Expr::SimilarTo { expr: x, .. }
            | Expr::Extract { expr: x, .. }
            | Expr::Substring { expr: x, .. }
            | Expr::Trim { expr: x, .. }
            | Expr::Position { expr: x, .. }
            | Expr::Ceil { expr: x, .. }
            | Expr::Floor { expr: x, .. }
            | Expr::Convert { expr: x, .. }
            | Expr::Overlay { expr: x, .. }
            | Expr::IsNormalized { expr: x, .. }
            | Expr::JsonAccess { value: x, .. }
            | Expr::CompoundFieldAccess { root: x, .. } => x,
            Expr::Interval(i) => &i.value,
            Expr::Identifier(i) => return loc(i.span.start),
            Expr::CompoundIdentifier(v) => return v.first().and_then(|i| loc(i.span.start)),
            Expr::Value(v) => return loc(v.span.start),
            Expr::TypedString(t) => return loc(t.value.span.start),
            Expr::Function(f) => return at_name(&f.name),
            Expr::Case { case_token, .. } => return loc(case_token.0.span.start),
            Expr::Exists { subquery, .. } => return at_query(subquery),
            Expr::Subquery(q) => return at_query(q),
            Expr::Tuple(v) => v.first()?,
            Expr::Array(a) => a.elem.first()?,
            _ => return None,
        };
    }
}

/// 名前の位置。
pub(crate) fn at_name(n: &ObjectName) -> Loc {
    match n.0.first()? {
        ObjectNamePart::Identifier(i) => loc(i.span.start),
        ObjectNamePart::Function(f) => loc(f.name.span.start),
    }
}

/// 問い合わせの位置（始まりの語）。
pub(crate) fn at_query(q: &Query) -> Loc {
    let mut q = q;
    loop {
        if let Some(w) = &q.with {
            return loc(w.with_token.0.span.start);
        }
        let mut body = q.body.as_ref();
        while let SetExpr::SetOperation { left, .. } = body {
            body = left;
        }
        match body {
            SetExpr::Select(s) => return loc(s.select_token.0.span.start),
            SetExpr::Query(x) => q = x,
            _ => return None,
        }
    }
}

/// `FROM` / `JOIN` の項の位置。
pub(crate) fn at_table(t: &TableFactor) -> Loc {
    match t {
        TableFactor::Table { name, .. } | TableFactor::Function { name, .. } => at_name(name),
        TableFactor::Derived { subquery, .. } => at_query(subquery),
        TableFactor::TableFunction { expr, .. } => at(expr),
        _ => None,
    }
}

/// 条件式（真偽を返す式）か。
pub(crate) fn is_predicate(e: &Expr) -> bool {
    matches!(
        strip(e),
        Expr::BinaryOp { .. }
            | Expr::UnaryOp {
                op: UnaryOperator::Not,
                ..
            }
            | Expr::InList { .. }
            | Expr::Between { .. }
            | Expr::Like { .. }
            | Expr::IsNull(_)
            | Expr::IsNotNull(_)
    )
}

pub(crate) fn snippet(e: &Expr) -> String {
    let s = e.to_string();
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(60).collect::<String>())
    } else {
        s
    }
}

pub(crate) fn ident_text(i: &Ident) -> String {
    i.value.clone()
}

/// `pg_*`（システムカタログ）の名前（存在に依らず同じ拒否）。
fn system_name(s: &str) -> bool {
    s.to_ascii_lowercase().starts_with("pg_") || s.eq_ignore_ascii_case("information_schema")
}

fn pg_reject(l: Loc) -> QueryRejection {
    unsupported(
        "システムカタログ（pg_* / information_schema）は参照できません",
        l,
    )
}

/// 1 要素の名前（`schema.table` は受け付けない）。
pub(crate) fn object_name(n: &ObjectName) -> R<(String, bool)> {
    let parts: Vec<&Ident> = n.0.iter().filter_map(|p| p.as_ident()).collect();
    if parts.len() != n.0.len() || parts.is_empty() {
        return Err(unsupported("この名前の書き方は使えません", at_name(n)));
    }
    if parts.iter().any(|p| system_name(&p.value)) {
        return Err(pg_reject(at_name(n)));
    }
    let [one] = parts.as_slice() else {
        return Err(unsupported(
            "スキーマ修飾（schema.table）は使えません",
            at_name(n),
        ));
    };
    Ok((one.value.clone(), one.quote_style.is_some()))
}

/// 列の参照（`列` / `別名.列`）。
pub(crate) fn col_of(e: &Expr, what: &str) -> R<Col> {
    let col = match strip(e) {
        Expr::Identifier(i) => Col {
            qual: None,
            name: i.value.clone(),
            quoted: i.quote_style.is_some(),
            loc: at(e),
        },
        Expr::CompoundIdentifier(v) => match v.as_slice() {
            [q, n] => Col {
                qual: Some(q.value.clone()),
                name: n.value.clone(),
                quoted: n.quote_style.is_some(),
                loc: at(e),
            },
            _ => {
                return Err(unsupported(
                    "列は `列` か `別名.列` で書いてください",
                    at(e),
                ))
            }
        },
        Expr::Cast { .. } => return Err(unsupported("型キャスト（CAST / ::）は使えません", at(e))),
        Expr::Function(f) => {
            let (name, _) = object_name(&f.name)?;
            return Err(unsupported(
                format!("関数 '{name}' はここでは使えません（{what}）"),
                at(e),
            ));
        }
        Expr::Subquery(_) | Expr::Exists { .. } => {
            return Err(unsupported("副問い合わせは使えません", at(e)))
        }
        _ => return Err(unsupported(what.to_string(), at(e))),
    };
    if system_name(&col.name) || col.qual.as_deref().is_some_and(system_name) {
        return Err(pg_reject(col.loc));
    }
    Ok(col)
}

/// `ON 左 = 右`（等値 1 個・両辺とも `別名.列`）。
pub(crate) fn join_on(e: &Expr) -> R<(Col, Col)> {
    let bad = || {
        QueryRejection::new(
            RejectCode::InvalidJoin,
            "ON に書けるのは宣言済みリンク列の等値 1 個だけです（追加の条件は WHERE に書いてください）",
        )
        .at(at(e))
        .hint("例: JOIN customers c ON o.customer = c._id（リンク列 = 参照先の _id）")
    };
    let Expr::BinaryOp {
        left,
        op: BinaryOperator::Eq,
        right,
    } = strip(e)
    else {
        return Err(bad());
    };
    let side = |x: &Expr| -> R<Col> {
        match strip(x) {
            Expr::CompoundIdentifier(v) if v.len() == 2 => col_of(x, ""),
            _ => Err(bad()),
        }
    };
    Ok((side(left)?, side(right)?))
}
