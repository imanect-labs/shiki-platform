//! 作り直し・突き合わせの実行を作る・見る・止める（`shiki-admin search-index` が使う）。

use authz::TenantId;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::VerifyReport;
use crate::error::RagError;

/// やり直しの対象として覚えておく、失敗した文書の数。超えた分は全部の作り直しでやり直す。
pub const MAX_FAILED_NODES: i64 = super::rebuild::MAX_FAILED_NODES;

/// 全テナントの突き合わせの対象が無いときに、最初の行に使うテナント（単一テナント構成の既定の名前）。
const SEED_TENANT: &str = "default";

/// 何をするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexRunMode {
    /// 全部の文書を作り直して、突き合わせる。
    Rebuild,
    /// 前回の作り直しで失敗した文書だけを作り直して、突き合わせる。
    RetryFailed,
    /// 突き合わせだけ。
    Verify,
}

/// 作り直しの対象の件数（テナントごと）。
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct IndexRunPlan {
    pub tenant_id: String,
    /// 本文が残っている文書。
    pub nodes: i64,
    /// 索引に入れるチャンク。
    pub chunks: i64,
    /// 本文が残っていないファイル（取り込める種類のものだけが、ふつうの取り込みに回る）。
    pub files_without_body: i64,
}

/// 実行 1 件（テナントごと）の進み具合。
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct IndexRunStatus {
    pub id: i64,
    pub tenant_id: String,
    pub batch_id: Uuid,
    pub rebuilds: bool,
    /// `rebuild`・`verify`・`done`・`failed`・`cancelled`。
    pub phase: String,
    pub nodes_total: i64,
    pub nodes_done: i64,
    pub nodes_skipped: i64,
    pub nodes_failed: i64,
    /// 同じ所で続けて失敗した回数。
    pub attempts: i32,
    /// いちばん新しい失敗の種類。
    pub last_error: Option<String>,
    #[sqlx(json)]
    pub report: VerifyReport,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

impl IndexRunStatus {
    /// まだ動いているか。
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self.phase.as_str(), "rebuild" | "verify")
    }

    /// まだ作り直していない文書の数（始めた後に増減した分はずれる）。
    #[must_use]
    pub fn nodes_left(&self) -> i64 {
        if self.phase == "rebuild" {
            (self.nodes_total - self.nodes_done - self.nodes_skipped - self.nodes_failed).max(0)
        } else {
            0
        }
    }
}

/// 対象の件数を数える（何も書かない）。`tenant` が `None` なら全テナント。
pub async fn plan(pool: &PgPool, tenant: Option<&TenantId>) -> Result<Vec<IndexRunPlan>, RagError> {
    // querylint: allow(scope/missing-predicate) 運用者が全テナントの件数を見るコマンド（指定があればそのテナントだけ）
    Ok(sqlx::query_as(
        "with body as ( \
             select tenant_id, count(distinct node_id) as nodes, \
                    count(*) filter (where kind <> 'parent') as chunks \
             from rag_chunk where $1::text is null or tenant_id = $1 group by tenant_id), \
         bare as ( \
             select n.tenant_id, count(*) as files from node n \
             where ($1::text is null or n.tenant_id = $1) and n.kind = 'file' \
               and n.deleted_at is null and not n.system \
               and not exists (select 1 from rag_chunk c \
                               where c.tenant_id = n.tenant_id and c.node_id = n.id) \
             group by n.tenant_id) \
         select tenant_id, coalesce(body.nodes, 0) as nodes, coalesce(body.chunks, 0) as chunks, \
                coalesce(bare.files, 0) as files_without_body \
         from body full join bare using (tenant_id) order by tenant_id",
    )
    .bind(tenant.map(TenantId::as_str))
    .fetch_all(pool)
    .await?)
}

/// 前回失敗した文書（[`IndexRunMode::RetryFailed`] の対象）。
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct FailedNodes {
    pub tenant_id: String,
    pub nodes: Vec<Uuid>,
}

/// テナントごとの、いちばん新しい作り直しで失敗した文書（無いテナントは返さない）。
///
/// 失敗した文書のやり直しを途中で止めていたら、まだやり直していない分も含める。
pub async fn failed_nodes(
    pool: &PgPool,
    tenant: Option<&TenantId>,
) -> Result<Vec<FailedNodes>, RagError> {
    // querylint: allow(scope/missing-predicate) 運用者が全テナントの失敗を見るコマンド（指定があればそのテナントだけ）
    let rows: Vec<FailedNodes> = sqlx::query_as(
        "select distinct on (tenant_id) tenant_id, \
                failed_nodes || array(select n from unnest(only_nodes) as n \
                                      where phase <> 'done' \
                                        and (after_node is null or n > after_node)) as nodes \
         from rag_index_run \
         where rebuilds and phase in ('done', 'failed', 'cancelled') \
           and ($1::text is null or tenant_id = $1) \
         order by tenant_id, id desc",
    )
    .bind(tenant.map(TenantId::as_str))
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().filter(|r| !r.nodes.is_empty()).collect())
}

/// 実行を始めて、そのまとまりの番号と始めたテナントを返す。すでに動いているテナントの行は作らない。
///
/// 行は 1 つのトランザクションでまとめて作る（作っている途中で先の行が終わり、後のテナントが「索引にだけ残る」と
/// 見なされないように）。[`IndexRunMode::Rebuild`] は、本文が残っていないファイルを、記録の無いファイルのまとめての
/// 取り込み（`rag_backfill`）にも回す。
pub async fn start(
    pool: &PgPool,
    mode: IndexRunMode,
    tenant: Option<&TenantId>,
    requested_by: &str,
) -> Result<(Uuid, Vec<String>), RagError> {
    let batch = Uuid::new_v4();
    let mut targets: Vec<(String, Option<Vec<Uuid>>)> = match (mode, tenant) {
        (IndexRunMode::RetryFailed, _) => failed_nodes(pool, tenant)
            .await?
            .into_iter()
            .map(|f| (f.tenant_id, Some(f.nodes)))
            .collect(),
        (_, Some(t)) => vec![(t.as_str().to_string(), None)],
        (_, None) => plan(pool, None)
            .await?
            .into_iter()
            .map(|p| (p.tenant_id, None))
            .collect(),
    };
    // Postgres に文書が 1 件も無くても、索引にだけ残るテナントは確かめる。それを探すのは全体の実行の最後の行なので、
    // きっかけの行を 1 つ作る（どの名前でも、そのテナントを正しく突き合わせるだけで害は無い）。
    if targets.is_empty() && tenant.is_none() && mode == IndexRunMode::Verify {
        targets.push((SEED_TENANT.to_string(), None));
    }
    let rebuilds = mode != IndexRunMode::Verify;
    // 索引にだけ残るテナントを確かめるのは、全テナントを対象にしたときだけ。
    let whole = tenant.is_none() && mode != IndexRunMode::RetryFailed;
    let mut started = Vec::new();
    let mut tx = pool.begin().await?;
    for (tenant_id, only) in targets {
        // querylint: allow(scope/missing-predicate) 索引の境界はテナントで、テナントの全組織をまとめて作り直す
        let inserted = sqlx::query(
            "insert into rag_index_run \
                 (tenant_id, batch_id, whole, rebuilds, requested_by, phase, only_nodes, nodes_total) \
             values ($1, $2, $3, $4, $5, $6, $7, case when $4 then ( \
                 select count(distinct node_id) from rag_chunk \
                 where tenant_id = $1 and ($7::uuid[] is null or node_id = any($7))) else 0 end) \
             on conflict do nothing",
        )
        .bind(&tenant_id)
        .bind(batch)
        .bind(whole)
        .bind(rebuilds)
        .bind(requested_by)
        .bind(if rebuilds { "rebuild" } else { "verify" })
        .bind(&only)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 0 {
            continue;
        }
        if mode == IndexRunMode::Rebuild {
            // querylint: allow(scope/missing-predicate, scope/insert-unbound) テナントの組織ごとに 1 行作る。org は同じテナントの node の値
            sqlx::query(
                "insert into rag_backfill (tenant_id, org, requested_by, status, files_total) \
                 select n.tenant_id, n.org, $2, 'running', count(*) from node n \
                 where n.tenant_id = $1 and n.kind = 'file' and n.deleted_at is null and not n.system \
                 group by n.tenant_id, n.org on conflict do nothing",
            )
            .bind(&tenant_id)
            .bind(requested_by)
            .execute(&mut *tx)
            .await?;
        }
        started.push(tenant_id);
    }
    tx.commit().await?;
    Ok((batch, started))
}

const STATUS_COLS: &str = "id, tenant_id, batch_id, rebuilds, phase, nodes_total, nodes_done, \
     nodes_skipped, nodes_failed, attempts, last_error, report, started_at, updated_at, finished_at";

/// 1 回のコマンドで始めた実行（最後に足した、索引にだけ残るテナントの分を含む）。
pub async fn batch_status(pool: &PgPool, batch: Uuid) -> Result<Vec<IndexRunStatus>, RagError> {
    // querylint: allow(scope/missing-predicate, injection/format-sql) 運用者が始めた 1 回の実行の行だけを引く。埋め込むのは列名の定数だけ
    Ok(sqlx::query_as(&format!(
        "select {STATUS_COLS} from rag_index_run where batch_id = $1 order by tenant_id"
    ))
    .bind(batch)
    .fetch_all(pool)
    .await?)
}

/// テナントごとの、いちばん新しい実行。
pub async fn latest_status(
    pool: &PgPool,
    tenant: Option<&TenantId>,
) -> Result<Vec<IndexRunStatus>, RagError> {
    // querylint: allow(scope/missing-predicate, injection/format-sql) 運用者が全テナントの進み具合を見るコマンド。埋め込むのは列名の定数だけ
    Ok(sqlx::query_as(&format!(
        "select distinct on (tenant_id) {STATUS_COLS} from rag_index_run \
         where $1::text is null or tenant_id = $1 order by tenant_id, id desc"
    ))
    .bind(tenant.map(TenantId::as_str))
    .fetch_all(pool)
    .await?)
}

/// 動いている実行を止める。止めた数を返す（作り直した分は残る）。
pub async fn cancel(pool: &PgPool, tenant: Option<&TenantId>) -> Result<u64, RagError> {
    // querylint: allow(scope/missing-predicate) 運用者が全テナントの実行を止めるコマンド（指定があればそのテナントだけ）
    Ok(sqlx::query(
        "update rag_index_run set phase = 'cancelled', updated_at = now(), finished_at = now() \
         where phase in ('rebuild', 'verify') and ($1::text is null or tenant_id = $1)",
    )
    .bind(tenant.map(TenantId::as_str))
    .execute(pool)
    .await?
    .rows_affected())
}

/// 1 件だけ止める。
pub(super) async fn cancel_run(pool: &PgPool, tenant_id: &str, id: i64) -> Result<(), RagError> {
    sqlx::query(
        "update rag_index_run set phase = 'cancelled', updated_at = now(), finished_at = now() \
         where tenant_id = $1 and id = $2",
    )
    .bind(tenant_id)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}
