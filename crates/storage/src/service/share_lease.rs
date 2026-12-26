//! 直接の共有の付け外しの間、同じノードのほかの付け外しとテナント撤去を待たせるロック。
//!
//! ロックは Tx ではなく **DB のセッション**に持つ。Tx のロック（`pg_advisory_xact_lock`・行ロック）は、文か COMMIT が
//! 失敗した時点で外れ、その後の補償（OpenFGA のタプルを戻す）がロックの外で走る。その間に成功した解除を、補償が
//! 付け直してしまう。セッションのロックは Tx の失敗では外れない。
//!
//! 接続そのものが切れたときだけはロックも消える。補償はそれを見つけたらロックを取り直し、その間に確定した
//! 付け外しが無いかを確かめてから戻す（`share_change.rs` の `ShareSession::undo`）。

use std::time::Duration;

use authz::AuthContext;
use sqlx::{pool::PoolConnection, PgConnection, PgPool, Postgres};
use uuid::Uuid;

use crate::error::StorageError;

/// ロックを外す応答を待つ上限（切れかけた接続で止まらない）。
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

/// 共有の付け外し 1 回分のロックと、それを持つ接続。
pub(super) struct ShareLease {
    /// `None` は [`Self::release`] で返した後だけ。
    conn: Option<PoolConnection<Postgres>>,
    tenant: String,
    /// 取った順のロックの対象（ノードか会話の id）。
    ids: Vec<Uuid>,
}

/// ロックを DB の中で待つ長さ。取れなければ接続をプールへ返してから、[`RETRY_WAIT`] だけ置いてやり直す。
const LOCK_WAIT: &str = "20ms";
const RETRY_WAIT: Duration = Duration::from_millis(80);

/// ロックを待つ上限（プールの接続を待つ時間も含む）。超えたら [`StorageError::Busy`]（やり直せる誤り）を返す。
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

impl ShareLease {
    /// テナント撤去との排他（共有）→ `ids`（排他・並べた順）の順に取る。
    ///
    /// 前者のキーは [`crate::blob_storage::TenantPurgeGuard`] と同じ。撤去が進行中か順番を待っていれば、待たずに
    /// [`StorageError::NotFound`] で断る。取れたら、撤去はこの付け外しの終わりを待つ。
    ///
    /// `ids` を待つ間は、ほとんど接続を持たない（待つリクエストが共用のプールを使い切らない）。一部だけ取れたときも
    /// 全部外してからやり直すので、取る順が違う相手とも待ち合わない。
    pub(super) async fn acquire(
        db: &PgPool,
        ctx: &AuthContext,
        ids: Vec<Uuid>,
    ) -> Result<Self, StorageError> {
        let attempts = async {
            loop {
                if let Some(lease) = Self::try_acquire(db, ctx, &ids).await? {
                    return Ok(lease);
                }
                tokio::time::sleep(RETRY_WAIT).await;
            }
        };
        // 途中で打ち切られた試行は、接続ごと閉じてロックを外す（`Drop`）。
        tokio::time::timeout(ACQUIRE_TIMEOUT, attempts)
            .await
            .unwrap_or(Err(StorageError::Busy))
    }

    /// 1 回だけ試す。取れなければ接続を返して `None`。
    async fn try_acquire(
        db: &PgPool,
        ctx: &AuthContext,
        ids: &[Uuid],
    ) -> Result<Option<Self>, StorageError> {
        let mut lease = ShareLease {
            conn: Some(db.acquire().await?),
            tenant: ctx.tenant_id().to_owned(),
            ids: Vec::with_capacity(ids.len()),
        };
        let shared: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_lock_shared(hashtextextended($1, 118488))")
                .bind(ctx.tenant_id())
                .fetch_one(lease.conn()?)
                .await?;
        if !shared {
            return Err(StorageError::NotFound);
        }
        for id in ids {
            if !lease.lock(*id).await? {
                lease.release().await;
                return Ok(None);
            }
        }
        Ok(Some(lease))
    }

    /// `id` のロックを足す。[`LOCK_WAIT`] の間に取れなければ `false`。
    async fn lock(&mut self, id: Uuid) -> Result<bool, StorageError> {
        // `lock_timeout` をこの文だけに効かせるための Tx。セッションのロックは Tx が終わっても残る。
        let mut tx = sqlx::Connection::begin(self.conn()?).await?;
        sqlx::query("SELECT set_config('lock_timeout', $1, true)")
            .bind(LOCK_WAIT)
            .execute(&mut *tx)
            .await?;
        let locked =
            sqlx::query("SELECT pg_advisory_lock(hashtextextended('node_share:' || $1, 0))")
                .bind(id.to_string())
                .execute(&mut *tx)
                .await;
        match locked {
            Ok(_) => {
                tx.commit().await?;
                self.ids.push(id);
                Ok(true)
            }
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("55P03") => {
                tx.rollback().await?;
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// 取ったロックの対象。
    pub(super) fn ids(&self) -> Vec<Uuid> {
        self.ids.clone()
    }

    /// ロックを持つ接続。付け外しの Tx はこの接続で開く（2 本目を取ってプールを詰まらせない）。
    pub(super) fn conn(&mut self) -> Result<&mut PgConnection, StorageError> {
        self.conn
            .as_deref_mut()
            .ok_or(StorageError::Db(sqlx::Error::PoolClosed))
    }

    /// ロックを外して接続をプールへ返す。外せなければ接続ごと閉じる。2 回目以降は何もしない。
    pub(super) async fn release(&mut self) {
        let Some(conn) = self.conn.as_deref_mut() else {
            return;
        };
        let unlocked = sqlx::query_scalar::<_, bool>(
            "SELECT coalesce(bool_and(pg_advisory_unlock(hashtextextended('node_share:' || id, 0))), true) \
                AND pg_advisory_unlock_shared(hashtextextended($2, 118488)) \
             FROM unnest($1::text[]) AS id",
        )
        .bind(self.ids.iter().map(Uuid::to_string).collect::<Vec<_>>())
        .bind(self.tenant.as_str());
        let unlocked = tokio::time::timeout(RELEASE_TIMEOUT, unlocked.fetch_one(conn)).await;
        if let Some(mut conn) = self.conn.take() {
            if !matches!(unlocked, Ok(Ok(true))) {
                conn.close_on_drop();
            }
        }
    }
}

impl Drop for ShareLease {
    /// 途中で捨てられた（panic・取得の失敗）ときは接続を閉じる。ロックを持ったままプールへ返すと、次に使う処理が
    /// 気づかずに持ち続ける。
    fn drop(&mut self) {
        if let Some(conn) = self.conn.as_mut() {
            conn.close_on_drop();
        }
    }
}
