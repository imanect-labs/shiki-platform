//! フォルダの中の変更の記録（`folder_change`）の期限切れの掃除。
//!
//! 続きの位置は [`FOLDER_CHANGE_RETENTION_DAYS`] 日で使えなくなる。それより [`MARGIN_DAYS`] 日長く残してから消すので、
//! 使える位置より後の変化が消えていることは無い（記録の時刻はコミットより前なので、長い書き込みの分の余裕を置く）。
//! 全レプリカで同時に走っても安全（`SKIP LOCKED` で刻む）。

use std::time::Duration;

use sqlx::PgPool;

use crate::db_tenant::begin_cross_tenant_tx;
use crate::error::StorageError;
use crate::service::FOLDER_CHANGE_RETENTION_DAYS;

/// 位置の期限に足す余裕。
const MARGIN_DAYS: i64 = 1;
/// 1 トランザクションで消す行数。
const BATCH: i64 = 5_000;
/// 1 周で消すバッチの上限（残りは次の周）。
const MAX_BATCHES: u32 = 200;
/// 掃除の間隔。
const INTERVAL: Duration = Duration::from_hours(1);

/// 期限を過ぎた記録を消す。消した行数を返す。
///
/// # Errors
///
/// DB に届かないとき。
pub async fn sweep_folder_changes(pool: &PgPool) -> Result<u64, StorageError> {
    // しばらく読まれていないフォルダの登録（以後は記録しない）。使える位置は、最後に使った日時から期限 + 1 日より前の
    // ものは無い（使った日時は 1 日に 1 回進める）。
    let mut tx = begin_cross_tenant_tx(pool, "folder_change_gc").await?;
    let mut total = sqlx::query(
        // tenant-sql: allow(全テナント横断の、読まれていないフォルダの登録の掃除)
        // org-sql: allow(全テナント横断の、読まれていないフォルダの登録の掃除)
        "DELETE FROM folder_change_scope WHERE used_at < now() - make_interval(days => $1)",
    )
    .bind(i32::try_from(FOLDER_CHANGE_RETENTION_DAYS + 2 * MARGIN_DAYS).unwrap_or(i32::MAX))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    for _ in 0..MAX_BATCHES {
        let mut tx = begin_cross_tenant_tx(pool, "folder_change_gc").await?;
        let n = sqlx::query(
            // tenant-sql: allow(全テナント横断の、期限を過ぎた変更の記録の掃除)
            // org-sql: allow(全テナント横断の、期限を過ぎた変更の記録の掃除)
            "DELETE FROM folder_change WHERE ctid = ANY (ARRAY( \
               SELECT ctid FROM folder_change \
               WHERE changed_on < (now() AT TIME ZONE 'UTC')::date - $1::int \
               ORDER BY changed_on LIMIT $2 FOR UPDATE SKIP LOCKED))",
        )
        .bind(i32::try_from(FOLDER_CHANGE_RETENTION_DAYS + MARGIN_DAYS).unwrap_or(i32::MAX))
        .bind(BATCH)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        total += n;
        if n < BATCH.unsigned_abs() {
            break;
        }
    }
    Ok(total)
}

/// 掃除をバックグラウンドで起動する（shiki-server の起動フローから呼ぶ）。
pub fn spawn_folder_change_gc(pool: PgPool) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(INTERVAL).await;
            match sweep_folder_changes(&pool).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(count = n, "期限を過ぎたフォルダの変更の記録を消しました"),
                Err(e) => {
                    tracing::warn!(error = %e, "フォルダの変更の記録の掃除に失敗しました（次の周で再試行）");
                }
            }
        }
    })
}
