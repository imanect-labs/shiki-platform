//! 計画の形の回帰（EXPLAIN・PIT-69・query-optimizer.md §9.1）。
//!
//! 代表パターン（選択的フィルタ×非選択的ソート／その逆／多条件 AND／OR 木／keyset 継続／任意列ソート
//! （区間 2）／第 1 キーが偏った複数ソート／認可駆動）について、オプティマイザが選んだ戦略と、実行した文を
//! 同じバインドで `EXPLAIN ANALYZE` し直した計画の形をアサートする:
//! - 駆動索引（どの索引表の値索引／主キーから入るか）と実測行数（予算・候補数で頭打ち）
//! - 検査が行ごとの **SubPlan**（点検索）であること、ハッシュ結合・ハッシュ化 SubPlan が無いこと
//! - 個別プラン（`force_custom_plan`）で**計画時に 1 パーティションへ枝刈り**されていること
//! - 汎用プランの形: `EXPLAIN (GENERIC_PLAN)` と `force_generic_plan` 下の `EXPLAIN ANALYZE EXECUTE`
//!   （実行時の枝刈り `Subplans Removed`）
//!
//! Postgres の版を上げるときはこのテストで `OFFSET 0` の振る舞い（半結合化の抑止）を確かめ直す。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::too_many_lines,
    clippy::many_single_char_names
)]

mod common;

use std::collections::BTreeSet;

use common::bulk::{seed, DONE, PENDING, TODO};
use common::{
    count_nodes, ctx, explain, explain_bitmap, relations_in_plan, setup, store_with, unique_tenant,
    BITMAP_ONLY,
};
use data::{
    CondOp, Condition, DataQuery, DebugParam, DebugStatement, ForcedStrategy, QueryTuning, SortKey,
};
use serde_json::{json, Value};
use sqlx::PgPool;

const N: i64 = 20_000;

fn main_stmt<'a>(stmts: &'a [DebugStatement], label: &str) -> &'a DebugStatement {
    stmts
        .iter()
        .rev()
        .find(|s| s.label == label)
        .unwrap_or_else(|| {
            panic!(
                "{label} の文が無い: {:?}",
                stmts.iter().map(|s| s.label).collect::<Vec<_>>()
            )
        })
}

/// 計画時に 1 パーティションへ枝刈りされている（索引表ごとに 1 つのパーティションだけが現れる）。
fn assert_single_partition(plan: &Value) {
    for fam in [
        "data_index_text",
        "data_index_num",
        "data_index_search",
        "data_index_composite",
        "data_record",
    ] {
        let rels: BTreeSet<String> = relations_in_plan(plan, fam)
            .into_iter()
            .filter(|r| r.starts_with(&format!("{fam}_p")))
            .collect();
        assert!(rels.len() <= 1, "{fam} が複数パーティション: {rels:?}");
    }
    assert_eq!(
        runtime_pruned(plan),
        0,
        "個別プランは計画時に枝刈りされる（実行時の枝刈りではない）"
    );
}

/// 実行時に枝刈りしたパーティション数の合計（`Subplans Removed`）。
fn runtime_pruned(plan: &Value) -> i64 {
    match plan {
        Value::Object(m) => {
            m.get("Subplans Removed")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                + m.values().map(runtime_pruned).sum::<i64>()
        }
        Value::Array(a) => a.iter().map(runtime_pruned).sum(),
        _ => 0,
    }
}

/// 検査が行ごとの点検索（SubPlan）で、ハッシュ結合・ハッシュ化 SubPlan が無い。
fn assert_point_probes(plan: &Value, min_subplans: usize) {
    let text = plan.to_string();
    let subplans = text.matches("\"Parent Relationship\":\"SubPlan\"").count();
    assert!(subplans >= min_subplans, "SubPlan が {subplans} 個: {plan}");
    assert_eq!(
        count_nodes(plan, "Hash Join"),
        0,
        "ハッシュ結合がある: {plan}"
    );
    assert!(
        !text.contains("hashed SubPlan"),
        "ハッシュ化 SubPlan がある: {plan}"
    );
}

/// 計画中の索引走査（種別, 索引名, 実測行数）。対象表が `rel_prefix` で始まるもの。
///
/// Bitmap Index Scan は `Relation Name` を持たないので、親の Bitmap Heap Scan の表名を引き継いで数える。
/// 落とすと、統計しだいで同じ値索引を Bitmap で読んだ計画が「索引を読んでいない」に見える（#2149）。
fn index_scans(plan: &Value, rel_prefix: &str) -> Vec<(String, String, i64)> {
    let mut out = Vec::new();
    fn walk(v: &Value, heap: &str, p: &str, out: &mut Vec<(String, String, i64)>) {
        match v {
            Value::Object(m) => {
                let nt = m.get("Node Type").and_then(Value::as_str).unwrap_or("");
                let rel = m
                    .get("Relation Name")
                    .and_then(Value::as_str)
                    .unwrap_or(heap);
                if nt.contains("Index") && rel.starts_with(p) {
                    out.push((
                        nt.to_string(),
                        m.get("Index Name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        m.get("Actual Rows").and_then(Value::as_i64).unwrap_or(-1),
                    ));
                }
                m.values().for_each(|x| walk(x, rel, p, out));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, heap, p, out)),
            _ => {}
        }
    }
    walk(plan, "", rel_prefix, &mut out);
    out
}

/// 索引の順に行を返す走査だけ（`index_scans` から Bitmap を除いたもの）。
///
/// Bitmap は索引の順を保たず、読んだ後に並べ替える。索引順に歩いて早く止まることを確かめるアサートは、こちらで見る。
fn ordered_index_scans(plan: &Value, rel_prefix: &str) -> Vec<(String, String, i64)> {
    let mut scans = index_scans(plan, rel_prefix);
    scans.retain(|(nt, _, _)| nt != "Bitmap Index Scan");
    scans
}

/// SQL リテラル（PREPARE/EXECUTE 用・テスト専用）。
fn literal(p: &DebugParam) -> String {
    let q = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let arr = |v: Vec<String>, ty: &str| format!("ARRAY[{}]::{ty}[]", v.join(","));
    match p {
        DebugParam::Text(s) => format!("{}::text", q(s)),
        DebugParam::TextArray(v) => {
            if v.is_empty() {
                "'{}'::text[]".into()
            } else {
                arr(v.iter().map(|s| q(s)).collect(), "text")
            }
        }
        DebugParam::F64(f) => format!("{f}::float8"),
        DebugParam::UuidArray(v) => {
            format!(
                "'{{{}}}'::uuid[]",
                v.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        DebugParam::I16(n) => format!("{n}::int2"),
        DebugParam::I32(n) => format!("{n}::int4"),
        DebugParam::I64(n) => format!("{n}::int8"),
        DebugParam::I64Array(v) => format!(
            "'{{{}}}'::int8[]",
            v.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ),
        DebugParam::Numeric(s) => format!("{}::numeric", q(s)),
        DebugParam::NumericArray(v) => arr(v.iter().map(|s| q(s)).collect(), "numeric"),
        DebugParam::Bytes(b) => {
            let hex = b.iter().fold(String::new(), |mut acc, x| {
                use std::fmt::Write as _;
                let _ = write!(acc, "{x:02x}");
                acc
            });
            format!("'\\x{hex}'::bytea")
        }
        DebugParam::Bool(b) => format!("{b}::bool"),
        DebugParam::OptText(v) => v
            .as_deref()
            .map_or("NULL::text".into(), |s| format!("{}::text", q(s))),
        DebugParam::OptNumeric(v) => v
            .as_deref()
            .map_or("NULL::numeric".into(), |s| format!("{}::numeric", q(s))),
    }
}

/// 汎用プランの形: `EXPLAIN (GENERIC_PLAN)` と、`force_generic_plan` 下の `EXPLAIN ANALYZE EXECUTE`
/// （実行時に 1 パーティションへ枝刈りされること）。
async fn assert_generic_plan(pool: &PgPool, st: &DebugStatement, min_subplans: usize) {
    let mut conn = pool.acquire().await.unwrap();
    // パラメータを束縛しない計画は単純問い合わせプロトコルで投げる（拡張プロトコルは $n に値を要求する）。
    let sql = format!("EXPLAIN (GENERIC_PLAN, FORMAT JSON) {}", st.sql);
    let row = sqlx::raw_sql(&sql).fetch_one(&mut *conn).await.unwrap();
    let plan: Value = sqlx::Row::try_get(&row, 0).unwrap();
    assert_point_probes(&plan, min_subplans);
    sqlx::query("SET plan_cache_mode = force_generic_plan")
        .execute(&mut *conn)
        .await
        .unwrap();
    let name = format!("p{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(&format!("PREPARE {name} AS {}", st.sql))
        .execute(&mut *conn)
        .await
        .unwrap();
    let args: Vec<String> = st.params.iter().map(literal).collect();
    let sql = format!(
        "EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) EXECUTE {name}({})",
        args.join(", ")
    );
    let row = sqlx::raw_sql(&sql).fetch_one(&mut *conn).await.unwrap();
    let plan: Value = sqlx::Row::try_get(&row, 0).unwrap();
    assert!(
        runtime_pruned(&plan) > 0,
        "汎用プランでも実行時に枝刈りされる: {plan}"
    );
    assert_point_probes(&plan, min_subplans);
    sqlx::query(&format!("DEALLOCATE {name}"))
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("RESET plan_cache_mode")
        .execute(&mut *conn)
        .await
        .unwrap();
}

fn sort_key(f: &str, desc: bool) -> SortKey {
    SortKey {
        field: f.into(),
        descending: desc,
    }
}

fn eq(f: &str, v: Value) -> Condition {
    Condition::cmp(f.to_string(), CondOp::Eq, Some(v))
}

#[tokio::test]
async fn plan_shapes_are_fixed_per_strategy() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let c = ctx(&tenant, "alice");
    // プール統計を汚す雑音（別テナントに承認待ちを大量に）。
    let noise = ctx(&unique_tenant(), "alice");
    seed(&pool, &store, &noise, "noise", 30_000, false, true).await;
    let table = seed(&pool, &store, &c, "plan", N, false, false).await;
    let auto = QueryTuning::default();
    let run = |q: DataQuery, t: QueryTuning| {
        let store = store.clone();
        let c = c.clone();
        async move { store.run_query_debug(&c, table.id, &q, &t).await.unwrap() }
    };

    // ① 選択的フィルタ（承認待ち ≈ 0.03%）× 非選択的ソート（金額）→ フィルタ駆動。
    let q1 = DataQuery {
        filter: Some(eq("status", json!(PENDING))),
        sort: vec![sort_key("amount", true)],
        limit: Some(20),
        ..Default::default()
    };
    let (r, d) = run(q1.clone(), auto.clone()).await;
    assert_eq!(d.stats.strategy, "filter", "{:?}", d.stats);
    let n_pending = r.items.unwrap().len();
    assert!(n_pending > 0);
    let st = main_stmt(&d.statements, "candidates");
    let plan = explain(&pool, st, true).await;
    let scans = index_scans(&plan, "data_index_text_p");
    assert!(
        scans
            .iter()
            .any(|(_, idx, rows)| idx.contains("val") && *rows >= 1),
        "候補は status の値索引から入る: {scans:?}"
    );
    assert!(plan.to_string().contains("\"CTE Name\":\"cand\""));
    assert_point_probes(&plan, 1);
    assert_single_partition(&plan);
    assert!(d.stats.scanned < 100, "候補件数だけを読む: {:?}", d.stats);
    assert_generic_plan(&pool, st, 1).await;
    // 本体の取得は `(tenant_int, table_int, record_int)` の一意索引の点検索（seq scan にしない）。
    let fetch = explain(&pool, main_stmt(&d.statements, "fetch"), true).await;
    let scans = index_scans(&fetch, "data_record_p");
    assert!(
        scans.iter().any(|(_, idx, rows)| idx.contains("record_int")
            && usize::try_from(*rows).ok() == Some(n_pending)),
        "本体は一意索引で引く: {fetch}"
    );
    assert_eq!(count_nodes(&fetch, "Seq Scan"), 0);
    assert_single_partition(&fetch);

    // ② 非選択的フィルタ（完了 ≈ 90%）× ソート → ソート駆動（予算付き・早期終了）。
    let q2 = DataQuery {
        filter: Some(eq("status", json!(DONE))),
        sort: vec![sort_key("amount", true)],
        limit: Some(20),
        ..Default::default()
    };
    let (r2, d) = run(q2.clone(), auto.clone()).await;
    assert_eq!(d.stats.strategy, "sort", "{:?}", d.stats);
    let st = main_stmt(&d.statements, "sort_drive");
    let plan = explain(&pool, st, true).await;
    let scans = ordered_index_scans(&plan, "data_index_num_p");
    let drive = scans
        .iter()
        .find(|(_, idx, _)| idx.contains("val"))
        .unwrap_or_else(|| panic!("金額の値索引から入る: {scans:?}"));
    assert!(drive.2 <= 60, "早期終了（読んだ行数）: {drive:?}");
    assert_point_probes(&plan, 1);
    assert_single_partition(&plan);
    assert_generic_plan(&pool, st, 1).await;

    // ⑤ keyset 継続（深いページでも同じ形・同じ件数）。
    let mut q5 = q2.clone();
    q5.cursor = r2.next_cursor.clone();
    for _ in 0..30 {
        let (r, _) = run(q5.clone(), auto.clone()).await;
        q5.cursor = r.next_cursor;
    }
    let (_, d) = run(q5.clone(), auto.clone()).await;
    let st = main_stmt(&d.statements, "sort_drive");
    assert!(st.sql.contains("(i.val, i.record_int) <"), "{}", st.sql);
    let plan = explain(&pool, st, true).await;
    let scans = ordered_index_scans(&plan, "data_index_num_p");
    let drive = scans
        .iter()
        .find(|(_, idx, _)| idx.contains("val"))
        .unwrap();
    assert!(drive.2 <= 60, "深いページでも走査は一定: {drive:?}");
    assert_single_partition(&plan);

    // ③ 多条件 AND（3 項）→ 検査が 2 個以上の SubPlan。
    let q3 = DataQuery {
        filter: Some(Condition::All(vec![
            eq("status", json!(DONE)),
            Condition::cmp("amount", CondOp::Gte, Some(json!(100_000))),
            Condition::Not(Box::new(eq("assignee", json!("u1")))),
        ])),
        sort: vec![sort_key("_created_at", true)],
        limit: Some(20),
        ..Default::default()
    };
    let (_, d) = run(q3, auto.clone()).await;
    let label = if d.stats.strategy == "sort" {
        "sort_drive"
    } else {
        "candidates"
    };
    let plan = explain(&pool, main_stmt(&d.statements, label), true).await;
    assert_point_probes(&plan, 2);
    assert_single_partition(&plan);

    // ④ OR 木（別の列どうし・各項が絞れている）→ OR 駆動。
    let q4 = DataQuery {
        filter: Some(Condition::Any(vec![
            eq("status", json!(PENDING)),
            eq("assignee", json!("u7")),
        ])),
        sort: vec![sort_key("_created_at", false)],
        limit: Some(20),
        ..Default::default()
    };
    let (_, d) = run(q4.clone(), auto.clone()).await;
    assert_eq!(d.stats.strategy, "union", "{:?}", d.stats);
    let st = main_stmt(&d.statements, "candidates");
    let plan = explain(&pool, st, true).await;
    let scans = index_scans(&plan, "data_index_text_p");
    assert!(
        scans
            .iter()
            .filter(|(_, idx, _)| idx.contains("val"))
            .count()
            >= 2,
        "各項の値索引から入る: {scans:?}"
    );
    assert_point_probes(&plan, 1);
    assert_single_partition(&plan);
    assert_generic_plan(&pool, st, 1).await;

    // ⑥ 任意列（値なし 10%）のソートで区間 2（擬似列 created_at の主キー順）まで進む。
    let q6 = DataQuery {
        filter: Some(eq("status", json!(TODO))),
        sort: vec![sort_key("amount", false)],
        limit: Some(200),
        ..Default::default()
    };
    let mut q = q6.clone();
    let mut seen_missing = None;
    let mut total = 0;
    for _ in 0..20 {
        let (r, d) = run(
            q.clone(),
            QueryTuning {
                force: Some(ForcedStrategy::Sort),
                ..Default::default()
            },
        )
        .await;
        total += r.items.unwrap().len();
        if let Some(st) = d.statements.iter().find(|s| s.label == "missing_drive") {
            seen_missing = Some(st.clone());
        }
        match r.next_cursor {
            Some(cur) => q.cursor = Some(cur),
            None => break,
        }
    }
    let st = seen_missing.expect("区間 2 の走査が起きる");
    let todo_total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM data_record WHERE tenant_id = $1 AND table_id = $2 AND data ->> $3 = $4",
    )
    .bind(&tenant)
    .bind(table.id)
    .bind(format!("f{}", table.schema.field("status").unwrap().id))
    .bind(TODO)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(total as i64, todo_total, "値なしの行も欠落しない");
    let plan = explain(&pool, &st, true).await;
    let scans = ordered_index_scans(&plan, "data_index_text_p");
    assert!(
        scans.iter().any(|(_, idx, _)| idx.contains("pkey")),
        "区間 2 は擬似列の主キー順: {scans:?}"
    );
    // 検査の SubPlan も主キーを読み得るので、駆動が索引順であることは並べ替えが無いことで確かめる。
    assert_eq!(
        count_nodes(&plan, "Sort"),
        0,
        "区間 2 は並べ替えをしない（索引順）: {plan}"
    );
    // 同じ主キーを Bitmap で読んで並べ替える計画は、索引順とみなさない。
    let bitmap = explain_bitmap(&pool, &st).await;
    assert!(count_nodes(&bitmap, "Sort") >= 1, "{bitmap}");
    assert!(
        index_scans(&bitmap, "data_index_text_p")
            .iter()
            .any(|(_, idx, _)| idx.contains("pkey")),
        "{bitmap}"
    );
    let scans = ordered_index_scans(&bitmap, "data_index_text_p");
    assert!(scans.is_empty(), "Bitmap は索引順ではない: {scans:?}");
    assert_point_probes(&plan, 2);
    assert_single_partition(&plan);

    // ⑦ 第 1 キーが偏った複数ソート（status は 90% が完了）。
    //    (a) 複合索引が無い間: 同値群がページの K 倍（8 × 50 = 400）を超えるので、窓を丸ごと並べて正しく返し
    //        （劣化を利用者へ明示）、その組み合わせの複合索引の材料化を要求する。
    let q7 = DataQuery {
        sort: vec![sort_key("status", false), sort_key("amount", true)],
        limit: Some(50),
        ..Default::default()
    };
    let force_sort = QueryTuning {
        force: Some(ForcedStrategy::Sort),
        ..Default::default()
    };
    let (r, d) = run(q7.clone(), force_sort.clone()).await;
    assert!(d.stats.composite_requested, "{:?}", d.stats);
    assert!(r.sort_degraded, "先読みの上限を超えた劣化を明示する");
    let before = r
        .items
        .unwrap()
        .into_iter()
        .map(|x| x.id)
        .collect::<Vec<_>>();
    assert_eq!(before.len(), 50);
    let st = main_stmt(&d.statements, "candidates");
    assert!(
        st.sql.contains("i.val <=") || st.sql.contains("i.val >="),
        "窓は第 1 キーの値の範囲: {}",
        st.sql
    );
    assert_single_partition(&explain(&pool, st, true).await);
    let (state,): (String,) = sqlx::query_as(
        "SELECT s.state FROM data_sort_set s JOIN data_table t \
           ON t.tenant_int = s.tenant_int AND t.table_int = s.table_int \
         WHERE t.tenant_id = $1 AND t.id = $2",
    )
    .bind(&tenant)
    .bind(table.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        state, "building",
        "既存行があるのでバックフィル待ち（building の間は使わない）"
    );
    let (r, d) = run(q7.clone(), force_sort.clone()).await;
    assert_ne!(d.stats.strategy, "composite");
    assert_eq!(
        r.items
            .unwrap()
            .into_iter()
            .map(|x| x.id)
            .collect::<Vec<_>>(),
        before
    );

    //    (b) バックフィル（jobq と同じ手続き）で active になると、複合索引の値索引 1 本を歩く。
    //        何ページ目でも読む行数は予算（8 × ページ）で頭打ちで、結果は複合索引前と同じ全順序。
    store.backfill_sort_sets(&tenant, table.id).await.unwrap();
    let mut q = q7.clone();
    let mut pages = Vec::new();
    for _ in 0..30 {
        let (r, d) = run(q.clone(), force_sort.clone()).await;
        assert!(!r.sort_degraded);
        assert!(!d.stats.composite_requested);
        assert_eq!(d.stats.strategy, "composite", "{:?}", d.stats);
        pages.push((r.items.unwrap(), d));
        q.cursor = r.next_cursor;
    }
    let first: Vec<_> = pages[0].0.iter().map(|x| x.id).collect();
    assert_eq!(first, before, "複合索引の前後で同じ順序");
    let (_, d) = pages.last().unwrap();
    let st = main_stmt(&d.statements, "composite_drive");
    assert!(st.sql.contains("i.val >"), "keyset 継続: {}", st.sql);
    let plan = explain(&pool, st, true).await;
    let scans = ordered_index_scans(&plan, "data_index_composite_p");
    let drive = scans
        .iter()
        // 値索引（tenant_int, table_int, sort_set_id, val）。主キー（… record_int）ではない。
        .find(|(_, idx, _)| idx.contains("sort_set_id") && !idx.contains("pkey"))
        .unwrap_or_else(|| panic!("複合索引の値索引から入る: {scans:?}"));
    assert!(drive.2 <= 8 * 50 + 1, "深いページでも走査は一定: {drive:?}");
    assert_eq!(
        count_nodes(&plan, "Sort"),
        0,
        "並べ替えをしない（索引順）: {plan}"
    );
    assert_point_probes(&plan, 0);
    assert_single_partition(&plan);
    assert_generic_plan(&pool, st, 0).await;
    // 自動選択（強制なし）でも複合索引を使う。
    let (_, d) = run(q7.clone(), auto.clone()).await;
    assert_eq!(d.stats.strategy, "composite", "{:?}", d.stats);
    eprintln!(
        "skewed multi-sort (composite): scanned={} statements={}",
        d.stats.scanned, d.stats.statements
    );
}

#[tokio::test]
async fn policy_drive_plan_for_users_who_see_few_rows() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let owner = ctx(&tenant, "alice");
    let table = seed(&pool, &store, &owner, "policy-plan", N, true, false).await;
    // u5 だけが見える行（0.01%）: フィルタなし・更新日順でも認可駆動。
    let u5 = ctx(&tenant, "u5");
    let q = DataQuery {
        limit: Some(20),
        ..Default::default()
    };
    let (r, d) = store
        .run_query_debug(&u5, table.id, &q, &QueryTuning::default())
        .await
        .unwrap();
    assert_eq!(d.stats.strategy, "policy", "{:?}", d.stats);
    assert_eq!(r.items.unwrap().len(), 2, "u5 の行は 20,000 行中 2 行");
    let st = main_stmt(&d.statements, "candidates");
    let plan = explain(&pool, st, true).await;
    // 認可駆動でも行述語の検査は残る（Guard を省かない・§7.1）。
    assert_point_probes(&plan, 1);
    assert_single_partition(&plan);
    assert_generic_plan(&pool, st, 1).await;
}

#[tokio::test]
async fn substring_search_is_driven_by_the_scoped_trigram_gin() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let c = ctx(&tenant, "alice");
    let mut title = common::field("title", data::FieldType::Text);
    title.indexed = true;
    title.searchable = true;
    let table = common::create_table(&store, &c, "search-plan", common::schema(vec![title])).await;
    let (ti, tb) = common::keys_of(&pool, &tenant, table.id).await;
    let f = i16::try_from(table.schema.field("title").unwrap().id).unwrap();
    // 2 万行（一致は 20 行）。本体・擬似列・値索引・部分一致索引を直接投入する。
    sqlx::query(
        "INSERT INTO data_record (id, table_id, table_int, record_int, tenant_int, tenant_id, org, owner, data) \
         SELECT gen_random_uuid(), $1, $2, nextval('data_record_int_seq'), $3, $4, 'acme', 'alice', \
                jsonb_build_object('f' || $5::int, CASE WHEN g % 1000 = 0 THEN '見積書 zebra-' || g ELSE '議事録 ' || md5(g::text) END) \
         FROM generate_series(1, 20000) g",
    )
    .bind(table.id)
    .bind(tb)
    .bind(ti)
    .bind(&tenant)
    .bind(i32::from(f))
    .execute(&pool)
    .await
    .unwrap();
    for (fid, expr) in [
        (0i16, "owner".to_string()),
        (
            1,
            "to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')".into(),
        ),
        (
            2,
            "to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')".into(),
        ),
        (f, format!("data ->> 'f{f}'")),
    ] {
        sqlx::query(&format!(
            "INSERT INTO data_index_text (tenant_int, table_int, field_id, record_int, ord, val, truncated) \
             SELECT tenant_int, table_int, $3, record_int, 0, {expr}, false FROM data_record \
             WHERE tenant_int = $1 AND table_int = $2"
        ))
        .bind(ti)
        .bind(tb)
        .bind(fid)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(&format!(
        "INSERT INTO data_index_search (tenant_int, table_int, field_id, record_int, ord, val) \
         SELECT tenant_int, table_int, $3, record_int, 0, data ->> 'f{f}' FROM data_record \
         WHERE tenant_int = $1 AND table_int = $2"
    ))
    .bind(ti)
    .bind(tb)
    .bind(f)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE data_index_search")
        .execute(&pool)
        .await
        .unwrap();
    let q = DataQuery {
        search: Some("zebra".into()),
        limit: Some(50),
        ..Default::default()
    };
    let (r, d) = store
        .run_query_debug(&c, table.id, &q, &QueryTuning::default())
        .await
        .unwrap();
    assert_eq!(r.items.unwrap().len(), 20);
    assert_eq!(d.stats.strategy, "filter", "{:?}", d.stats);
    let st = main_stmt(&d.statements, "candidates");
    let plan = explain(&pool, st, true).await;
    let text = plan.to_string();
    assert!(
        text.contains("\"Node Type\":\"Bitmap Index Scan\"")
            && text.contains("\"Index Name\":\"data_index_search_p"),
        "部分一致はスコープ列つきの trigram GIN から入る: {plan}"
    );
    assert_single_partition(&plan);
}

/// 計画中の走査ノード（種別, 関係名）。
fn scan_nodes(plan: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    fn walk(v: &Value, out: &mut Vec<(String, String)>) {
        match v {
            Value::Object(m) => {
                if let (Some(nt), Some(rel)) = (
                    m.get("Node Type").and_then(Value::as_str),
                    m.get("Relation Name").and_then(Value::as_str),
                ) {
                    out.push((nt.to_string(), rel.to_string()));
                }
                m.values().for_each(|x| walk(x, out));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    walk(plan, &mut out);
    out
}

/// 計画中の `prefix` で始まる表の Seq Scan の数。
fn seq_scans_on(plan: &Value, prefix: &str) -> usize {
    fn walk(v: &Value, p: &str) -> usize {
        match v {
            Value::Object(m) => {
                let here = usize::from(
                    m.get("Node Type").and_then(Value::as_str) == Some("Seq Scan")
                        && m.get("Relation Name")
                            .and_then(Value::as_str)
                            .is_some_and(|r| r.starts_with(p)),
                );
                here + m.values().map(|x| walk(x, p)).sum::<usize>()
            }
            Value::Array(a) => a.iter().map(|x| walk(x, p)).sum(),
            _ => 0,
        }
    }
    walk(plan, prefix)
}

/// O3（Task 15.12・query-optimizer.md §6.4・§9.1）の計画の形:
/// - 交差駆動は等値 2 つの値索引を読んで `record_int` で突き合わせる（SetOp・ハッシュ結合なし）
/// - バッチ駆動の一括検査（`record_int = ANY($ids)`）は、配列長 1 / 100 / 上限（1,000）×
///   個別プラン・汎用プランのいずれでも索引から読み（Seq Scan なし）、1 パーティションに枝刈りされる。
///   `record_int` が `Index Cond` に入ること（点検索）は確かめていない（値の範囲を読んで後から絞る計画も通る）
#[tokio::test]
async fn o3_plan_shapes_are_point_lookups() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let c = ctx(&tenant, "alice");
    let table = seed(&pool, &store, &c, "o3plan", N, false, false).await;
    let run = |q: DataQuery, f: ForcedStrategy| {
        let store = store.clone();
        let c = c.clone();
        async move {
            store
                .run_query_debug(
                    &c,
                    table.id,
                    &q,
                    &QueryTuning {
                        force: Some(f),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
        }
    };
    // 交差駆動: 未着手（5%）∧ 担当 u2（0.01%）を金額順。
    let q = DataQuery {
        filter: Some(Condition::All(vec![
            eq("status", json!(TODO)),
            eq("assignee", json!("u2")),
        ])),
        sort: vec![sort_key("amount", true)],
        limit: Some(20),
        ..Default::default()
    };
    let (_, d) = run(q, ForcedStrategy::Intersect).await;
    assert_eq!(d.stats.strategy, "intersect", "{:?}", d.stats);
    // 値索引を Index Scan で読むか Bitmap で読むかは統計しだいなので、自然な計画と Bitmap に固定した計画の両方で見る。
    let st = main_stmt(&d.statements, "candidates");
    let natural = explain(&pool, st, true).await;
    let bitmap = explain_bitmap(&pool, st).await;
    assert!(count_nodes(&bitmap, "Bitmap Index Scan") >= 2, "{bitmap}");
    for plan in [natural, bitmap] {
        assert!(
            count_nodes(&plan, "SetOp") + count_nodes(&plan, "HashSetOp") >= 1,
            "INTERSECT で突き合わせる: {plan}"
        );
        let scans = index_scans(&plan, "data_index_text_p");
        assert!(
            scans
                .iter()
                .filter(|(_, idx, _)| idx.contains("val"))
                .count()
                >= 2,
            "両方の等値範囲を値索引から読む: {scans:?}"
        );
        assert_eq!(count_nodes(&plan, "Hash Join"), 0);
        assert_eq!(seq_scans_on(&plan, "data_index"), 0);
        assert_single_partition(&plan);
    }

    // バッチ駆動: 完了（90%）を金額順。一括検査の文を配列長を変えて EXPLAIN する。
    let q = DataQuery {
        filter: Some(Condition::All(vec![
            eq("status", json!(DONE)),
            Condition::Not(Box::new(eq("assignee", json!("u7")))),
        ])),
        sort: vec![sort_key("amount", true)],
        limit: Some(20),
        ..Default::default()
    };
    let (_, d) = run(q, ForcedStrategy::Batch).await;
    assert_eq!(d.stats.strategy, "batch", "{:?}", d.stats);
    let check = main_stmt(&d.statements, "batch_check").clone();
    assert!(check.sql.contains("= ANY("), "{}", check.sql);
    let (ti, tb) = common::keys_of(&pool, &tenant, table.id).await;
    let ints: Vec<i64> = sqlx::query_scalar(
        "SELECT record_int FROM data_record WHERE tenant_int = $1 AND table_int = $2 \
         ORDER BY record_int LIMIT 1000",
    )
    .bind(ti)
    .bind(tb)
    .fetch_all(&pool)
    .await
    .unwrap();
    for len in [1usize, 100, 1_000] {
        let mut st = check.clone();
        for p in &mut st.params {
            if let DebugParam::I64Array(v) = p {
                *v = ints[..len].to_vec();
            }
        }
        let plan = explain(&pool, &st, true).await;
        assert_eq!(
            seq_scans_on(&plan, "data_index"),
            0,
            "配列長 {len}: 一括検査は索引から読む: {plan}"
        );
        for plan in [&plan, &explain_bitmap(&pool, &st).await] {
            assert!(
                !index_scans(plan, "data_index_text_p").is_empty(),
                "配列長 {len}: {plan}"
            );
        }
        assert_eq!(count_nodes(&plan, "Hash Join"), 0, "配列長 {len}");
        assert_single_partition(&plan);
        // 汎用プランの形（計画時）と、force_generic_plan 下の実行（実行時の枝刈り）。
        let mut conn = pool.acquire().await.unwrap();
        // 汎用プランは全パーティションを載せる（実行時に枝刈りされる）。このテーブルの
        // パーティションは索引から読む（ここで見るのは走査の種類だけで、読む行数は見ていない）。
        let parts: BTreeSet<String> = relations_in_plan(&plan, "data_index_text_p")
            .into_iter()
            .collect();
        for off in [&[][..], &BITMAP_ONLY] {
            for name in off {
                sqlx::query(&format!("SET {name} = off"))
                    .execute(&mut *conn)
                    .await
                    .unwrap();
            }
            let row = sqlx::raw_sql(&format!("EXPLAIN (GENERIC_PLAN, FORMAT JSON) {}", st.sql))
                .fetch_one(&mut *conn)
                .await
                .unwrap();
            let generic: Value = sqlx::Row::try_get(&row, 0).unwrap();
            for (node, rel) in scan_nodes(&generic) {
                if parts.contains(&rel) {
                    // Bitmap Heap Scan の下は必ず Bitmap Index Scan なので、これも索引から読んでいる。
                    assert!(
                        node.contains("Index") || node == "Bitmap Heap Scan",
                        "汎用プラン: {rel} を {node} で読む"
                    );
                }
            }
            for name in off {
                sqlx::query(&format!("RESET {name}"))
                    .execute(&mut *conn)
                    .await
                    .unwrap();
            }
        }
        sqlx::query("SET plan_cache_mode = force_generic_plan")
            .execute(&mut *conn)
            .await
            .unwrap();
        let name = format!("p{}", uuid::Uuid::new_v4().simple());
        sqlx::raw_sql(&format!("PREPARE {name} AS {}", st.sql))
            .execute(&mut *conn)
            .await
            .unwrap();
        let args: Vec<String> = st.params.iter().map(literal).collect();
        let row = sqlx::raw_sql(&format!(
            "EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) EXECUTE {name}({})",
            args.join(", ")
        ))
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        let exec: Value = sqlx::Row::try_get(&row, 0).unwrap();
        assert!(
            runtime_pruned(&exec) > 0,
            "汎用プランでも実行時に枝刈り: {exec}"
        );
        assert_eq!(
            seq_scans_on(&exec, "data_index"),
            0,
            "汎用プランの実行: {exec}"
        );
        sqlx::query(&format!("DEALLOCATE {name}"))
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query("RESET plan_cache_mode")
            .execute(&mut *conn)
            .await
            .unwrap();
    }
}

/// 第 1 ソートキーと同じ列の範囲条件で、ソート駆動が範囲の端からシークし、反対の端で止まる（検証 D-3）。
///
/// 「日付の範囲＋同じ列の昇順」で、統計が無いとソート駆動が索引を先頭から歩き、範囲より前の行を全部
/// 読み飛ばしていた（30 万行で statement timeout）。ソート駆動を強制して（統計なし O1 が選ぶのと同じ文）、
/// 駆動索引で読む行数が範囲の中だけであることを EXPLAIN ANALYZE で固定する。
#[tokio::test]
async fn range_on_the_sort_key_seeks_into_the_range() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let c = ctx(&tenant, "alice");
    let table = seed(&pool, &store, &c, "seek", N, false, false).await;
    let forced = QueryTuning {
        force: Some(ForcedStrategy::Sort),
        ..QueryTuning::default()
    };
    let range = |lo: i64, hi: i64| {
        Some(Condition::All(vec![
            Condition::cmp("amount", CondOp::Gte, Some(json!(lo))),
            Condition::cmp("amount", CondOp::Lt, Some(json!(hi))),
        ]))
    };
    for desc in [false, true] {
        // 範囲の前（昇順）・後（降順）に約 9,000 行ある。
        let q = DataQuery {
            filter: range(500_000, 520_000),
            sort: vec![sort_key("amount", desc)],
            limit: Some(50),
            ..Default::default()
        };
        let (r, d) = store
            .run_query_debug(&c, table.id, &q, &forced)
            .await
            .unwrap();
        let st = main_stmt(&d.statements, "sort_drive");
        let plan = explain(&pool, st, true).await;
        let scans = ordered_index_scans(&plan, "data_index_num_p");
        let drive = scans
            .iter()
            .find(|(_, idx, _)| idx.contains("val"))
            .unwrap_or_else(|| panic!("金額の値索引から入る: {scans:?}"));
        assert!(
            drive.2 <= 60,
            "範囲の端からシークする（desc={desc}・読んだ行数）: {drive:?}"
        );
        assert!(d.stats.scanned <= 60, "{:?}", d.stats);
        // 結果は同じ（自然な選択の結果と一致・範囲の中で正しい順）。
        let (want, _) = store
            .run_query_debug(&c, table.id, &q, &QueryTuning::default())
            .await
            .unwrap();
        let ids = |r: &data::QueryResult| -> Vec<uuid::Uuid> {
            r.items.as_ref().unwrap().iter().map(|x| x.id).collect()
        };
        assert_eq!(ids(&r), ids(&want), "desc={desc}");
        let amounts: Vec<i64> = r
            .items
            .as_ref()
            .unwrap()
            .iter()
            .map(|x| x.data["amount"].as_i64().unwrap())
            .collect();
        assert_eq!(amounts.len(), 50);
        assert!(amounts.iter().all(|a| (500_000..520_000).contains(a)));
        assert!(amounts
            .windows(2)
            .all(|w| if desc { w[0] >= w[1] } else { w[0] <= w[1] }));
    }
    // 範囲の行数がページより少ない: 反対の端で止まり、値の無い行（区間 2）は歩かない。
    let q = DataQuery {
        filter: range(500_000, 502_000),
        sort: vec![sort_key("amount", false)],
        limit: Some(50),
        ..Default::default()
    };
    let (r, d) = store
        .run_query_debug(&c, table.id, &q, &forced)
        .await
        .unwrap();
    let n = r.items.as_ref().unwrap().len();
    assert!(n > 0 && n < 50, "{n}");
    assert!(
        d.statements.iter().all(|s| s.label != "missing_drive"),
        "範囲条件があれば値の無い行は歩かない: {:?}",
        d.statements.iter().map(|s| s.label).collect::<Vec<_>>()
    );
    assert!(d.stats.scanned <= 60, "範囲の外を読まない: {:?}", d.stats);
    assert_single_partition(&explain(&pool, main_stmt(&d.statements, "sort_drive"), true).await);
}
