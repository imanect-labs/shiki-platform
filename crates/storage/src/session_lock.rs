//! トランザクションを越えて持つ advisory lock（接続のセッションロック）。
//!
//! 外部（OpenFGA）への書込と、その巻き戻しまでを 1 つの区間で直列化するのに使う。トランザクションの
//! ロック（`pg_advisory_xact_lock`）は commit／rollback で外れるので、DB の失敗の後に行う巻き戻しが
//! 後続の操作と前後してしまう（古い判断で権限を戻す）。セッションのロックは解放するまで持つ。
//!
//! - 区間内の DB 操作は [`SessionLock::conn`] の**同じ接続**で行う。ロック用とは別の接続をプールから取ると、
//!   ロック待ちが接続を使い切ったときに、ロックを持つ側がトランザクションを開けず互いに待つ。
//! - ロックの取得・解放の途中も含め、解放を終えずに落とした（呼び出しが中断された）場合は接続ごと捨て、
//!   セッションの終了でロックを外す（ロックを持ったかもしれない接続をプールへ戻さない）。
//! - 鍵は呼び出し側が組み、テナントを含める（テナントを越えて互いを待たない）。

use authz::TenantId;
use sqlx::{pool::PoolConnection, PgConnection, PgPool, Postgres};

/// テナント撤去のガードと同じ鍵（`hashtextextended(tenant, 118488)`・[`crate::db_tenant`]）。
const TENANT_LIFECYCLE_SEED: i64 = 118_488;

/// 解放するまで持つ advisory lock と、それを持つ接続。
///
/// テナント撤去のガード（共有ロック）も同じ接続で持てる（[`Self::protect_tenant_lifecycle`]）。
/// ガードを外せなかった・途中で中断された接続はプールへ戻さず閉じる（撤去を待たせ続けない）。
pub struct SessionLock {
    conn: Option<PoolConnection<Postgres>>,
    key: Option<String>,
    /// 撤去ガードの共有ロックを持っているテナント（持っていない・外し終えたら `None`）。
    tenant: Option<String>,
    /// 外せなかったロックがある。解放時に接続を閉じる。
    poisoned: bool,
}

impl SessionLock {
    /// `key` のロックを取る（取れるまで待つ）。
    ///
    /// # Errors
    ///
    /// 接続の取得・ロックの問い合わせの失敗。
    pub async fn acquire(pool: &PgPool, key: String) -> Result<Self, sqlx::Error> {
        // 先にガードへ入れてから取得する（取得を待つ間に中断されても Drop が接続を捨てる）。
        let mut lock = Self {
            conn: Some(pool.acquire().await?),
            key: Some(key.clone()),
            tenant: None,
            poisoned: false,
        };
        if let Some(conn) = lock.conn.as_deref_mut() {
            sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
                .bind(key)
                .execute(conn)
                .await?;
        }
        Ok(lock)
    }

    /// 自前の鍵は持たず、テナント撤去のガードだけを持つ（[`Self::protect_tenant_lifecycle`]）。
    ///
    /// # Errors
    ///
    /// 撤去中・撤去済みなら [`crate::StorageError::NotFound`]。接続・問い合わせの失敗。
    pub async fn tenant_lifecycle(
        pool: &PgPool,
        tenant: &TenantId,
    ) -> Result<Self, crate::StorageError> {
        let mut lock = Self {
            conn: Some(pool.acquire().await?),
            key: None,
            tenant: None,
            poisoned: false,
        };
        match lock.protect_tenant_lifecycle(tenant).await {
            Ok(()) => Ok(lock),
            Err(e) => {
                lock.release().await;
                Err(e)
            }
        }
    }

    /// トランザクションを開かずに外部（OpenFGA）へ書く区間を、テナント撤去と直列化する（同じ鍵の共有ロックを
    /// この接続のセッションで取る）。撤去中・撤去済みなら取らずに [`crate::StorageError::NotFound`]。
    /// 取ったロックは [`Self::release`] で外す（外せない・中断されたら接続ごと閉じる）。
    ///
    /// # Errors
    ///
    /// 撤去中・撤去済みなら [`crate::StorageError::NotFound`]。DB の失敗はそのまま返す。
    pub async fn protect_tenant_lifecycle(
        &mut self,
        tenant: &TenantId,
    ) -> Result<(), crate::StorageError> {
        let Some(conn) = self.conn.as_deref_mut() else {
            return Err(crate::StorageError::Integrity(
                "ロックの接続がありません".into(),
            ));
        };
        // 問い合わせの前に記録する（取得を待つ間に中断されても、解放時に外す・Drop は接続を閉じる）。
        self.tenant = Some(tenant.as_str().to_owned());
        let acquired: Result<bool, sqlx::Error> =
            sqlx::query_scalar("SELECT pg_try_advisory_lock_shared(hashtextextended($1, $2))")
                .bind(tenant.as_str())
                .bind(TENANT_LIFECYCLE_SEED)
                .fetch_one(&mut *conn)
                .await;
        match acquired {
            Ok(true) => {}
            Ok(false) => {
                self.tenant = None;
                return Err(crate::StorageError::NotFound);
            }
            Err(e) => {
                // 取れたかどうか分からない。接続を閉じる。
                self.poisoned = true;
                return Err(e.into());
            }
        }
        // querylint: allow(scope/missing-predicate) テナント台帳はテナントに 1 行（org を持たない）
        let active: Result<bool, sqlx::Error> = sqlx::query_scalar(
            "SELECT NOT EXISTS (SELECT 1 FROM tenant WHERE tenant_id = $1 AND status IN ('deleting', 'deleted'))",
        )
        .bind(tenant.as_str())
        .fetch_one(&mut *conn)
        .await;
        match active {
            Ok(true) => Ok(()),
            Ok(false) => {
                self.release_tenant_lifecycle().await;
                Err(crate::StorageError::NotFound)
            }
            Err(e) => {
                self.release_tenant_lifecycle().await;
                Err(e.into())
            }
        }
    }

    /// 撤去ガードの共有ロックだけを先に外す。外せなければ解放時に接続を閉じる。
    async fn release_tenant_lifecycle(&mut self) {
        let (Some(conn), Some(tenant)) = (self.conn.as_deref_mut(), self.tenant.take()) else {
            return;
        };
        let unlocked: Result<bool, sqlx::Error> =
            sqlx::query_scalar("SELECT pg_advisory_unlock_shared(hashtextextended($1, $2))")
                .bind(tenant)
                .bind(TENANT_LIFECYCLE_SEED)
                .fetch_one(conn)
                .await;
        if !matches!(unlocked, Ok(true)) {
            tracing::warn!("tenant lifecycle: 撤去ガードの共有ロックを外せないため接続を閉じる");
            self.poisoned = true;
        }
    }

    /// ロックを持っている接続（区間内の DB 操作に使う）。解放後は `None`。
    pub fn conn(&mut self) -> Option<&mut PgConnection> {
        self.conn.as_deref_mut()
    }

    /// ロックを外して接続をプールへ返す。外せなかったら接続を閉じる（セッションの終了で外れる）。
    /// 外し終えるまで接続はガードの中に置く（解放を待つ間に中断されても Drop が接続を捨てる）。
    pub async fn release(mut self) {
        self.release_tenant_lifecycle().await;
        let unlocked: Result<bool, sqlx::Error> = match (self.conn.as_deref_mut(), self.key.take())
        {
            (Some(conn), Some(key)) => {
                sqlx::query_scalar("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                    .bind(key)
                    .fetch_one(conn)
                    .await
            }
            (Some(_), None) => Ok(true),
            (None, _) => return,
        };
        if matches!(unlocked, Ok(true)) && !self.poisoned {
            // 外せたので、接続はプールへ戻してよい（Drop で捨てない）。
            drop(self.conn.take());
        } else {
            tracing::warn!("session lock: ロックを外せないため接続を閉じる");
        }
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            // 解放を終えずに落とされた。ロックを持った接続をプールに戻さず、接続ごと閉じる。
            drop(conn.detach());
        }
    }
}
