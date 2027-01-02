//! 突き合わせ: Postgres の `rag_chunk` と各索引を、チャンクの id の順に 1 ページずつ比べる。
//!
//! どちらも id の順に読んで同じ範囲だけを比べるので、索引の大きさによらずメモリは増えない。取り込みは `rag_chunk` を
//! 先に書いてから索引に書くので、読んだ瞬間に取り込み・削除が動いていた文書は食い違って見える。そういう文書は
//! 判定せずに別に数える。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use authz::{AuthContext, TenantId};
use chrono::{DateTime, Utc};
use sqlx::Postgres;
use uuid::Uuid;

use super::{
    postpone, run_context, DiffExample, Run, VerifyReport, FULLTEXT, MAX_ATTEMPTS, MAX_EXAMPLES,
    VECTOR,
};
use crate::error::RagError;
use crate::pipeline::{PipelineDeps, RAG_INGEST_QUEUE};
use crate::vector_store::IndexedChunk;

/// 1 ページのチャンクの数。
const PAGE: usize = 1000;

/// 索引にあるはずのチャンク。
#[derive(Debug, Clone, Copy, sqlx::FromRow)]
struct ExpectedChunk {
    chunk_id: Uuid,
    node_id: Uuid,
    version: i64,
    /// 索引に入れる文書か（消した・ごみ箱にある・システム領域の文書は `false`）。
    live: bool,
}

/// 1 件の食い違い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mismatch {
    missing: bool,
    node_id: Uuid,
}

/// 1 ページ進める。続けて失敗したら、そのテナントの突き合わせを失敗として終える（ほかのテナントを止めない）。
pub(super) async fn step(
    deps: &Arc<PipelineDeps>,
    run: &Run,
    tenant: &TenantId,
) -> Result<(), RagError> {
    let Err(e) = compare_page(deps, run, tenant).await else {
        return Ok(());
    };
    if e.is_transient() && run.attempts + 1 < MAX_ATTEMPTS {
        postpone(deps, run, &e).await?;
    } else {
        sqlx::query(
            "update rag_index_run set phase = 'failed', last_error = $3, \
                 updated_at = now(), finished_at = now() \
             where tenant_id = $1 and id = $2 and phase = 'verify'",
        )
        .bind(&run.tenant_id)
        .bind(run.id)
        .bind(e.kind())
        .execute(&deps.pool)
        .await?;
    }
    Err(e)
}

/// 1 ページを比べて、続きの位置を進める。最後まで読んだら終える。
async fn compare_page(
    deps: &Arc<PipelineDeps>,
    run: &Run,
    tenant: &TenantId,
) -> Result<(), RagError> {
    // 組織は索引の境界に使わない（境界はテナント）。
    let ctx = run_context(run, tenant, "");
    let page_start: DateTime<Utc> = sqlx::query_scalar("select clock_timestamp()")
        .fetch_one(&deps.pool)
        .await?;
    let (expected, vector, fulltext) = tokio::try_join!(
        expected_chunks(deps, run),
        deps.vector.list_chunks(&ctx, run.after_chunk, PAGE),
        fulltext_chunks(deps, &ctx, run.after_chunk),
    )?;
    let indexes = [(VECTOR, vector), (FULLTEXT, fulltext)];

    // どの一覧も読み切った範囲（いちばん早く切れた一覧の最後）までを比べる。
    let mut ends = Vec::new();
    if expected.len() >= PAGE {
        ends.extend(expected.last().map(|c| c.chunk_id));
    }
    for (_, chunks) in &indexes {
        // 終わりの合図は空の応答だけ（`list_chunks` の約束）。
        ends.extend(chunks.last().map(|c| c.chunk_id));
    }
    let end = ends.into_iter().min();
    let within = |id: Uuid| end.is_none_or(|end| id <= end);
    let expected: Vec<ExpectedChunk> = expected
        .into_iter()
        .filter(|c| within(c.chunk_id))
        .collect();

    let mut diffs: Vec<(&str, usize, Vec<Mismatch>)> = Vec::new();
    for (name, chunks) in indexes {
        let chunks: Vec<IndexedChunk> = chunks.into_iter().filter(|c| within(c.chunk_id)).collect();
        diffs.push((name, chunks.len(), compare(&expected, &chunks)));
    }
    let suspects: Vec<Uuid> = diffs
        .iter()
        .flat_map(|(_, _, m)| m.iter().map(|m| m.node_id))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let moving = moving_nodes(deps, run, &suspects, page_start).await?;

    let mut report = run.report.0.clone();
    report.expected += count(expected.iter().filter(|c| c.live).count());
    for (name, found, mismatches) in diffs {
        add(&mut report, name, found, &mismatches, &moving);
    }
    let Some(end) = end else {
        return finish(deps, run, &report).await;
    };
    sqlx::query(
        "update rag_index_run set after_chunk = $3, report = $5, attempts = 0, next_at = now(), updated_at = now() \
         where tenant_id = $1 and id = $2 and phase = 'verify' \
           and after_chunk is not distinct from $4",
    )
    .bind(&run.tenant_id)
    .bind(run.id)
    .bind(end)
    .bind(run.after_chunk)
    .bind(sqlx::types::Json(&report))
    .execute(&deps.pool)
    .await?;
    Ok(())
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// 食い違いを結果に足す。
fn add(
    report: &mut VerifyReport,
    name: &str,
    found: usize,
    mismatches: &[Mismatch],
    moving: &HashSet<Uuid>,
) {
    let mut diff = report.indexes.get(name).copied().unwrap_or_default();
    diff.found += count(found);
    for m in mismatches {
        if moving.contains(&m.node_id) {
            report.unsettled += 1;
            continue;
        }
        if m.missing {
            diff.missing += 1;
        } else {
            diff.surplus += 1;
        }
        let example = DiffExample {
            index: name.to_string(),
            missing: m.missing,
            node_id: m.node_id,
        };
        if report.examples.len() < MAX_EXAMPLES && !report.examples.contains(&example) {
            report.examples.push(example);
        }
    }
    report.indexes.insert(name.to_string(), diff);
}

/// 同じ範囲の、あるはずのチャンクと索引のチャンクを比べる。
fn compare(expected: &[ExpectedChunk], indexed: &[IndexedChunk]) -> Vec<Mismatch> {
    let mut rest: HashMap<Uuid, &ExpectedChunk> = expected
        .iter()
        .filter(|c| c.live)
        .map(|c| (c.chunk_id, c))
        .collect();
    let mut out = Vec::new();
    for c in indexed {
        // 取り除きながら見るので、同じチャンクの 2 件目は余りになる。
        match rest.remove(&c.chunk_id) {
            Some(e) if e.node_id == c.node_id && e.version == c.version => {}
            other => {
                out.push(Mismatch {
                    missing: false,
                    node_id: c.node_id,
                });
                out.extend(other.map(|e| Mismatch {
                    missing: true,
                    node_id: e.node_id,
                }));
            }
        }
    }
    out.extend(rest.into_values().map(|e| Mismatch {
        missing: true,
        node_id: e.node_id,
    }));
    out
}

async fn expected_chunks(deps: &PipelineDeps, run: &Run) -> Result<Vec<ExpectedChunk>, RagError> {
    // querylint: allow(scope/missing-predicate) 索引の境界はテナントで、テナントの全組織をまとめて突き合わせる
    Ok(sqlx::query_as(
        "select c.id as chunk_id, c.node_id, c.version, n.id is not null as live \
         from rag_chunk c \
         left join node n on n.id = c.node_id and n.tenant_id = c.tenant_id \
              and n.deleted_at is null and not n.system \
         where c.tenant_id = $1 and c.kind <> 'parent' and c.id > $2 \
         order by c.id limit $3",
    )
    .bind(&run.tenant_id)
    .bind(run.after_chunk.unwrap_or(Uuid::nil()))
    .bind(i64::try_from(PAGE).unwrap_or(i64::MAX))
    .fetch_all(&deps.pool)
    .await?)
}

async fn fulltext_chunks(
    deps: &Arc<PipelineDeps>,
    ctx: &AuthContext,
    after: Option<Uuid>,
) -> Result<Vec<IndexedChunk>, RagError> {
    let deps = Arc::clone(deps);
    let ctx = ctx.clone();
    tokio::task::spawn_blocking(move || deps.fulltext.list_chunks(&ctx, after, PAGE))
        .await
        .map_err(|e| RagError::Fulltext(format!("spawn_blocking: {e}")))?
}

/// `ids` のうち、取り込み・移動・削除が待っている・動いている・`since` の後に終わった文書。
async fn moving_nodes(
    deps: &PipelineDeps,
    run: &Run,
    ids: &[Uuid],
    since: DateTime<Utc>,
) -> Result<HashSet<Uuid>, RagError> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    // querylint: allow(scope/missing-predicate) 索引の境界はテナントで、テナントの全組織をまとめて突き合わせる
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "select j.node_id from rag_ingest_job j \
         where j.tenant_id = $1 and j.node_id = any($2) \
           and (j.status = 'running' or j.updated_at >= $3) \
         union \
         select o.node_id from storage_event_outbox o \
         where o.tenant_id = $1 and o.node_id = any($2) and o.processed_at is null \
         union \
         select (q.payload->>'node_id')::uuid from job_queue q \
         where q.tenant_id = $1 and q.queue = $4 \
           and q.payload->>'node_id' = any(array(select unnest($2::uuid[])::text))",
    )
    .bind(&run.tenant_id)
    .bind(ids)
    .bind(since)
    .bind(RAG_INGEST_QUEUE)
    .fetch_all(&deps.pool)
    .await?;
    Ok(rows.into_iter().collect())
}

/// 終える。全体の実行の最後なら、Postgres に文書が無く索引にだけ残るテナントの突き合わせを足す。
async fn finish(
    deps: &Arc<PipelineDeps>,
    run: &Run,
    report: &VerifyReport,
) -> Result<(), RagError> {
    let extra = if run.whole {
        leftover_tenants(deps, run).await?
    } else {
        Vec::new()
    };
    let mut tx = deps.pool.begin().await?;
    let closed = sqlx::query(
        "update rag_index_run set phase = 'done', report = $3, updated_at = now(), finished_at = now() \
         where tenant_id = $1 and id = $2 and phase = 'verify'",
    )
    .bind(&run.tenant_id)
    .bind(run.id)
    .bind(sqlx::types::Json(report))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if closed == 1 {
        for tenant in &extra {
            insert_leftover(&mut tx, run, tenant).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// 索引にあって、この実行の対象に入っていないテナント（この実行のほかの行がまだ動いていれば空）。
async fn leftover_tenants(deps: &Arc<PipelineDeps>, run: &Run) -> Result<Vec<String>, RagError> {
    // querylint: allow(scope/missing-predicate) 全体の実行の対象のテナントの一覧（1 回の実行の行だけを batch_id で引く）
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "select tenant_id, phase in ('rebuild', 'verify') and id <> $2 \
         from rag_index_run where batch_id = $1",
    )
    .bind(run.batch_id)
    .bind(run.id)
    .fetch_all(&deps.pool)
    .await?;
    if rows.iter().any(|(_, active)| *active) {
        return Ok(Vec::new());
    }
    let known: BTreeMap<String, bool> = rows.into_iter().collect();
    let deps2 = Arc::clone(deps);
    let mut found = tokio::task::spawn_blocking(move || deps2.fulltext.list_tenants())
        .await
        .map_err(|e| RagError::Fulltext(format!("spawn_blocking: {e}")))??;
    found.extend(deps.vector.list_tenants().await?);
    found.sort_unstable();
    found.dedup();
    found.retain(|t| {
        if known.contains_key(t) {
            return false;
        }
        let valid = TenantId::parse(t.as_str()).is_ok();
        if !valid {
            tracing::error!(
                "索引に tenant_id として不正な名前が残っています（突き合わせから除外）"
            );
        }
        valid
    });
    // 本文が Postgres にあるテナントは、残りではない（始めた後に増えたか、別の実行で動いている）。
    // querylint: allow(scope/missing-predicate) 索引で見つけたテナントの一覧のうち、本文のあるものを除く（中身は返さない）
    Ok(sqlx::query_scalar(
        "select t.id from unnest($1::text[]) as t(id) \
         where not exists (select 1 from rag_chunk c where c.tenant_id = t.id)",
    )
    .bind(&found)
    .fetch_all(&deps.pool)
    .await?)
}

async fn insert_leftover(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    run: &Run,
    tenant_id: &str,
) -> Result<(), RagError> {
    sqlx::query(
        "insert into rag_index_run (tenant_id, batch_id, whole, rebuilds, requested_by, phase) \
         values ($1, $2, true, false, $3, 'verify') on conflict do nothing",
    )
    .bind(tenant_id)
    .bind(run.batch_id)
    .bind(&run.requested_by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn expected(n: u128, live: bool) -> ExpectedChunk {
        ExpectedChunk {
            chunk_id: id(n),
            node_id: id(100 + n),
            version: 1,
            live,
        }
    }

    fn indexed(n: u128, version: i64) -> IndexedChunk {
        IndexedChunk {
            chunk_id: id(n),
            node_id: id(100 + n),
            version,
        }
    }

    #[test]
    fn compare_finds_missing_surplus_duplicates_and_dead_documents() {
        let want = [expected(1, true), expected(2, true), expected(3, false)];
        assert_eq!(compare(&want, &[indexed(1, 1), indexed(2, 1)]), vec![]);
        // 2 が足りない・1 が二重・3 は消した文書の残り・4 は知らない文書。
        let got = compare(
            &want,
            &[indexed(1, 1), indexed(1, 1), indexed(3, 1), indexed(4, 1)],
        );
        let of = |missing: bool| -> Vec<Uuid> {
            got.iter()
                .filter(|m| m.missing == missing)
                .map(|m| m.node_id)
                .collect()
        };
        assert_eq!(of(true), vec![id(102)]);
        assert_eq!(of(false), vec![id(101), id(103), id(104)]);
        // 版が違うものは、古いものが余り・新しいものが不足。
        assert_eq!(compare(&want[..1], &[indexed(1, 9)]).len(), 2);
    }

    #[test]
    fn documents_being_ingested_are_not_judged() {
        let mut report = VerifyReport::default();
        let miss = |n: u128| Mismatch {
            missing: true,
            node_id: id(n),
        };
        add(
            &mut report,
            VECTOR,
            5,
            &[miss(1), miss(2)],
            &HashSet::from([id(1)]),
        );
        assert_eq!(report.unsettled, 1);
        assert_eq!(report.indexes[VECTOR].missing, 1);
        assert_eq!(report.examples.len(), 1);
        assert!(!report.is_clean());
    }
}
