//! セッションの advisory lock（[`storage::session_lock::SessionLock`]）とテナント撤去のガードの結合テスト。
//!
//! 撤去のガード（共有ロック）を持ったまま中断・落とされた接続をプールへ戻さないこと（撤去の排他ロックを
//! 待たせ続けない）、解放したら接続を戻して再利用できることを確かめる。
//!
//! `STORAGE_TEST_DATABASE_URL` 未設定ならスキップ。

// テストコード: pedantic/安全系 lint は本番コードのみ厳格化する方針のため許容する。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::time::Duration;

use authz::TenantId;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use storage::session_lock::SessionLock;
use uuid::Uuid;

async fn pool() -> Option<PgPool> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    Some(pool)
}

fn tenant() -> TenantId {
    TenantId::parse(format!(
        "tlock{}",
        &Uuid::new_v4().simple().to_string()[..12]
    ))
    .unwrap()
}

/// 撤去と同じ排他ロックが（待てば）取れるか。取れたらすぐ外す。
async fn purge_can_lock(pool: &PgPool, tenant: &TenantId) -> bool {
    for _ in 0..40 {
        let mut conn = pool.acquire().await.unwrap();
        let got: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 118488))")
                .bind(tenant.as_str())
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        if got {
            sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 118488))")
                .bind(tenant.as_str())
                .execute(&mut *conn)
                .await
                .unwrap();
            return true;
        }
        drop(conn);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// 撤去のガードを持つ間は撤去が排他ロックを取れず、解放した後は取れる。
#[tokio::test]
async fn tenant_guard_blocks_purge_until_released() {
    let Some(pool) = pool().await else { return };
    let t = tenant();
    let guard = SessionLock::tenant_lifecycle(&pool, &t).await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 118488))")
        .bind(t.as_str())
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert!(!got, "ガードを持つ間は撤去の排他ロックが取れない");
    drop(conn);
    guard.release().await;
    assert!(purge_can_lock(&pool, &t).await);
}

/// 区間の途中で中断された（リクエストの打ち切り）接続はプールへ戻さず閉じ、撤去を待たせ続けない。
#[tokio::test]
async fn cancelled_section_does_not_leave_the_tenant_guard_in_the_pool() {
    let Some(pool) = pool().await else { return };
    let t = tenant();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task = {
        let pool = pool.clone();
        let t = t.clone();
        tokio::spawn(async move {
            let _guard = SessionLock::tenant_lifecycle(&pool, &t).await.unwrap();
            tx.send(()).unwrap();
            // 外部（OpenFGA）の応答を待っている間に中断される。
            tokio::time::sleep(Duration::from_secs(3600)).await;
        })
    };
    rx.await.unwrap();
    task.abort();
    let _ = task.await;
    assert!(
        purge_can_lock(&pool, &t).await,
        "中断された接続の共有ロックが残っていない"
    );
}

/// チャンネルなどの鍵と撤去のガードを同じ接続で持ち、解放で両方とも外す（接続は再利用できる）。
#[tokio::test]
async fn session_lock_releases_the_tenant_guard_with_its_key() {
    let Some(pool) = pool().await else { return };
    let t = tenant();
    let key = format!("lock-it:{}", Uuid::new_v4());
    let mut lock = SessionLock::acquire(&pool, key.clone()).await.unwrap();
    lock.protect_tenant_lifecycle(&t).await.unwrap();
    assert!(lock.conn().is_some());
    lock.release().await;
    assert!(purge_can_lock(&pool, &t).await);
    let mut conn = pool.acquire().await.unwrap();
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
        .bind(&key)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert!(got, "鍵も外れている");
}

/// 撤去中のテナントではガードを取らない（NotFound）。
#[tokio::test]
async fn tenant_guard_is_refused_while_the_purge_holds_the_lock() {
    let Some(pool) = pool().await else { return };
    let t = tenant();
    let mut purge = pool.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 118488))")
        .bind(t.as_str())
        .execute(&mut *purge)
        .await
        .unwrap();
    let r = SessionLock::tenant_lifecycle(&pool, &t).await;
    assert!(matches!(r, Err(storage::StorageError::NotFound)));
    sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 118488))")
        .bind(t.as_str())
        .execute(&mut *purge)
        .await
        .unwrap();
}
