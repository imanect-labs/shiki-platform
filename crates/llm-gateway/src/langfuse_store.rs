//! Langfuse に残るテナントの記録を消す・数える（テナント撤去）。
//!
//! Langfuse v2 の公開 API は trace と observation の DELETE を持たない（405 を返す。2.95.11 で確認）。
//! そのため Langfuse の保存先（Postgres）に直接つなぐ。表の形は v2 のものに限る。v3 は trace を
//! ClickHouse に置き、この方法では消せないので、版を確かめて違えばエラーにする（消したことにしない）。
//!
//! # どれがテナントの記録か
//!
//! - trace: `metadata.tenant_id`（gateway が必ず付ける）。同じ id への後からの更新は metadata を併合するので、
//!   印だけを後で送っても消えない
//! - observation: 自分の `metadata.tenant_id`。付いていない古いものは、属する trace のテナントに従う
//! - score・コメントなど: 属する trace / observation に従う
//!
//! v2 の表の間に trace・observation からの連鎖削除は無いので、表ごとに消す。

use std::{collections::BTreeMap, time::Duration};

use authz::TenantId;
use serde_json::Value;
use shiki_http_trace::TracedSend;
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool, Postgres, Transaction,
};

use crate::config::LangfuseConfig;

/// 対応する Langfuse のメジャー版。
const SUPPORTED_MAJOR: &str = "2";

/// Langfuse の撤去・集計の失敗。文言に接続先の資格情報は入れない。
#[derive(Debug, thiserror::Error)]
pub enum LangfuseStoreError {
    #[error(
        "Langfuse の保存先が未設定です。llm.langfuse.database_url（SHIKI__LLM__LANGFUSE__DATABASE_URL）に、\
         Langfuse が使っている Postgres の接続先を設定してください"
    )]
    DatabaseNotConfigured,
    #[error("Langfuse の保存先の接続文字列を読めません")]
    InvalidDatabaseUrl,
    #[error("Langfuse に届きません: {0}")]
    Unreachable(String),
    #[error("Langfuse の版 {0} の記録の消し方には対応していません（対応: v{SUPPORTED_MAJOR}）")]
    UnsupportedVersion(String),
    #[error("Langfuse の保存先に、設定の公開キーのプロジェクトがありません（別の DB を指していませんか）")]
    ProjectNotFound,
    #[error("Langfuse の保存先の操作に失敗: {0}")]
    Db(#[from] sqlx::Error),
}

/// Langfuse の保存先（v2 の Postgres）。1 つの project に限って操作する。
pub struct LangfuseStore {
    pool: PgPool,
    project_id: String,
}

/// テナントの trace と observation を一時表に集める。以降の削除・集計はこの 2 表を見る。
async fn collect(
    tx: &mut Transaction<'_, Postgres>,
    project_id: &str,
    tenant: &TenantId,
) -> Result<(), sqlx::Error> {
    sqlx::query("CREATE TEMP TABLE shiki_erase_trace (id text PRIMARY KEY) ON COMMIT DROP")
        .execute(&mut **tx)
        .await?;
    sqlx::query("CREATE TEMP TABLE shiki_erase_observation (id text PRIMARY KEY) ON COMMIT DROP")
        .execute(&mut **tx)
        .await?;
    // querylint: allow(schema) Langfuse の DB の表（shiki の migration には無い）
    sqlx::query(
        "INSERT INTO shiki_erase_trace \
         SELECT id FROM traces WHERE project_id = $1 AND metadata->>'tenant_id' = $2",
    )
    .bind(project_id)
    .bind(tenant.as_str())
    .execute(&mut **tx)
    .await?;
    // 別テナントの印が付いた observation は、同じ trace にあっても対象にしない。
    // querylint: allow(schema) Langfuse の DB の表（shiki の migration には無い）
    sqlx::query(
        "INSERT INTO shiki_erase_observation \
         SELECT o.id FROM observations o WHERE o.project_id = $1 \
           AND (o.metadata->>'tenant_id' = $2 \
                OR (o.metadata->>'tenant_id' IS NULL \
                    AND o.trace_id IN (SELECT id FROM shiki_erase_trace)))",
    )
    .bind(project_id)
    .bind(tenant.as_str())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// 集めた trace / observation に従う表と、その条件（`$1` = project_id）。子から並べる。
const DEPENDENTS: &[(&str, &str)] = &[
    (
        "annotation_queue_items",
        "(object_type = 'TRACE' AND object_id IN (SELECT id FROM shiki_erase_trace)) \
         OR (object_type = 'OBSERVATION' AND object_id IN (SELECT id FROM shiki_erase_observation))",
    ),
    (
        "comments",
        "(object_type = 'TRACE' AND object_id IN (SELECT id FROM shiki_erase_trace)) \
         OR (object_type = 'OBSERVATION' AND object_id IN (SELECT id FROM shiki_erase_observation))",
    ),
    (
        "job_executions",
        "job_input_trace_id IN (SELECT id FROM shiki_erase_trace) \
         OR job_input_observation_id IN (SELECT id FROM shiki_erase_observation)",
    ),
    (
        "dataset_run_items",
        "trace_id IN (SELECT id FROM shiki_erase_trace) \
         OR observation_id IN (SELECT id FROM shiki_erase_observation)",
    ),
    (
        "dataset_items",
        "source_trace_id IN (SELECT id FROM shiki_erase_trace) \
         OR source_observation_id IN (SELECT id FROM shiki_erase_observation)",
    ),
    (
        "observation_media",
        "observation_id IN (SELECT id FROM shiki_erase_observation)",
    ),
    (
        "trace_media",
        "trace_id IN (SELECT id FROM shiki_erase_trace)",
    ),
    (
        "scores",
        "trace_id IN (SELECT id FROM shiki_erase_trace) \
         OR observation_id IN (SELECT id FROM shiki_erase_observation)",
    ),
    (
        "observations",
        "id IN (SELECT id FROM shiki_erase_observation)",
    ),
    ("traces", "id IN (SELECT id FROM shiki_erase_trace)"),
];

impl LangfuseStore {
    /// 版と project を確かめてつなぐ。**Langfuse 本体か DB のどちらかに届かなければエラー**にする。
    ///
    /// # Errors
    ///
    /// 接続先が未設定・届かない・v2 でない・project が無いとき。
    pub async fn connect(
        http: &reqwest::Client,
        cfg: &LangfuseConfig,
        database_url: Option<&str>,
    ) -> Result<Self, LangfuseStoreError> {
        let url = database_url
            .filter(|u| !u.trim().is_empty())
            .ok_or(LangfuseStoreError::DatabaseNotConfigured)?;
        // 解析の失敗の文言には URL の一部（パスワードを含みうる）が載るので、捨てる。
        let options: PgConnectOptions = url
            .parse()
            .map_err(|_| LangfuseStoreError::InvalidDatabaseUrl)?;
        check_version(http, cfg).await?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options.application_name("shiki-tenant-erasure"))
            .await?;
        // querylint: allow(schema) Langfuse の DB の表（shiki の migration には無い）
        let project_id: Option<String> =
            sqlx::query_scalar("SELECT project_id FROM api_keys WHERE public_key = $1")
                .bind(&cfg.public_key)
                .fetch_optional(&pool)
                .await?;
        Ok(LangfuseStore {
            pool,
            project_id: project_id.ok_or(LangfuseStoreError::ProjectNotFound)?,
        })
    }

    /// テナントの記録をすべて消し、消した行数を返す（冪等・1 トランザクション）。
    pub async fn purge_tenant(&self, tenant: &TenantId) -> Result<u64, LangfuseStoreError> {
        let mut tx = self.pool.begin().await?;
        collect(&mut tx, &self.project_id, tenant).await?;
        let mut deleted = 0;
        for (table, condition) in DEPENDENTS {
            // querylint: allow(injection/format-sql) 表名と条件はこのファイルの定数だけ（値は bind する）
            let sql = format!("DELETE FROM {table} WHERE project_id = $1 AND ({condition})");
            deleted += sqlx::query(&sql)
                .bind(&self.project_id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        }
        tx.commit().await?;
        Ok(deleted)
    }

    /// テナントの記録の残りを、表ごとに数える（0 の表は載せない）。
    pub async fn count_tenant(
        &self,
        tenant: &TenantId,
    ) -> Result<BTreeMap<String, u64>, LangfuseStoreError> {
        let mut tx = self.pool.begin().await?;
        collect(&mut tx, &self.project_id, tenant).await?;
        let mut counts = BTreeMap::new();
        for (table, condition) in DEPENDENTS {
            // querylint: allow(injection/format-sql) 表名と条件はこのファイルの定数だけ（値は bind する）
            let sql =
                format!("SELECT count(*) FROM {table} WHERE project_id = $1 AND ({condition})");
            let n: i64 = sqlx::query_scalar(&sql)
                .bind(&self.project_id)
                .fetch_one(&mut *tx)
                .await?;
            if n > 0 {
                counts.insert((*table).to_string(), n.unsigned_abs());
            }
        }
        tx.rollback().await?;
        Ok(counts)
    }
}

/// Langfuse 本体の版を確かめる（`GET /api/public/health`）。
async fn check_version(
    http: &reqwest::Client,
    cfg: &LangfuseConfig,
) -> Result<(), LangfuseStoreError> {
    let url = format!("{}/api/public/health", cfg.base_url.trim_end_matches('/'));
    let unreachable = |e: reqwest::Error| LangfuseStoreError::Unreachable(e.to_string());
    let body: Value = http
        .get(url)
        .timeout(Duration::from_secs(10))
        .send_traced()
        .await
        .map_err(unreachable)?
        .error_for_status()
        .map_err(unreachable)?
        .json()
        .await
        .map_err(unreachable)?;
    let version = body
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("不明");
    if major(version) == SUPPORTED_MAJOR {
        return Ok(());
    }
    Err(LangfuseStoreError::UnsupportedVersion(version.to_string()))
}

/// 版の文字列（`2.95.11`・`v2.95.11`）のメジャー部。
fn major(version: &str) -> &str {
    version
        .trim_start_matches('v')
        .split('.')
        .next()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn major_version_is_compared_exactly() {
        assert_eq!(major("2.95.11"), "2");
        assert_eq!(major("v2.0.0"), "2");
        for other in ["3.1.0", "20.0.0", "不明", ""] {
            assert_ne!(major(other), SUPPORTED_MAJOR, "{other}");
        }
    }
}
