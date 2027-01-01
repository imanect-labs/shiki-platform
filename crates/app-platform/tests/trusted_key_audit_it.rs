//! 署名を信じる鍵の登録と失効が、変更と同じ Tx で監査に残ることの結合テスト（実 Postgres）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use app_platform::TrustedKeyStore;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use storage::audit::actor_ctx;
use uuid::Uuid;

const PUBLIC_KEY: [u8; 32] = [7u8; 32];
const NOTE: &str = "鍵のメモ-4b1e";

async fn setup() -> Option<(String, PgPool)> {
    let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPool::connect(&url).await.expect("connect");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migrate");
    Some((url, pool))
}

/// 監査の行（action・org・actor・object_id・metadata・chained）。
type AuditRow = (String, String, String, String, serde_json::Value, bool);

async fn audits(pool: &PgPool, tenant: &str) -> Vec<AuditRow> {
    sqlx::query_as(
        "SELECT action, org, actor, object_id, metadata, chained FROM audit_log \
         WHERE tenant_id = $1 AND org = ANY($2) AND decision = 'allow' ORDER BY id",
    )
    .bind(tenant)
    .bind(vec!["acme".to_string(), tenant.to_string()])
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn add_and_revoke_leave_one_row_each_in_the_org_of_the_key() {
    let Some((_, pool)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let keys = TrustedKeyStore::new(pool.clone());
    let add = actor_ctx(&tenant, "acme", "provisioner:ops").unwrap();
    // 失効の API は org を受け取らず、tenant_id を org とみなす。
    let revoke = actor_ctx(&tenant, &tenant, "provisioner:ops").unwrap();

    keys.add(&add, "release", &PUBLIC_KEY, Some(NOTE))
        .await
        .unwrap();
    assert!(keys.add(&add, "release", &PUBLIC_KEY, None).await.is_err());
    keys.revoke(&revoke, "release").await.unwrap();
    assert!(keys.revoke(&revoke, "release").await.is_err());

    let rows = audits(&pool, &tenant).await;
    let actions: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        actions,
        ["app.trusted_key.add", "app.trusted_key.revoke"],
        "重複した登録と、失効済みの鍵の失効は残さない"
    );
    for (action, org, actor, key_id, metadata, chained) in &rows {
        assert_eq!(
            (org.as_str(), actor.as_str(), key_id.as_str()),
            ("acme", "provisioner:ops", "release"),
            "{action}"
        );
        assert!(chained, "{action} はチェーンにつなぐ");
        let text = metadata.to_string();
        assert!(!text.contains(&hex::encode(PUBLIC_KEY)) && !text.contains(NOTE));
    }
}

#[tokio::test]
async fn change_is_rolled_back_when_the_audit_cannot_be_written() {
    let Some((url, pool)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let ctx = actor_ctx(&tenant, "acme", "provisioner:ops").unwrap();
    TrustedKeyStore::new(pool.clone())
        .add(&ctx, "old", &PUBLIC_KEY, None)
        .await
        .unwrap();

    // 監査のチェーンのロックを握り、監査の書き込みだけを待ちの上限で失敗させる。
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('audit_chain:' || $1, 0))")
        .bind(format!("{tenant}|acme"))
        .execute(&mut *holder)
        .await
        .unwrap();
    let options: PgConnectOptions = url.parse().unwrap();
    let impatient = PgPoolOptions::new()
        .connect_with(options.options([("lock_timeout", "200ms")]))
        .await
        .unwrap();
    let keys = TrustedKeyStore::new(impatient);
    assert!(keys.add(&ctx, "new", &PUBLIC_KEY, None).await.is_err());
    assert!(keys.revoke(&ctx, "old").await.is_err());
    holder.rollback().await.unwrap();

    assert!(
        keys.find_active(&ctx, "new").await.unwrap().is_none(),
        "登録が取り消される"
    );
    assert!(
        keys.find_active(&ctx, "old").await.unwrap().is_some(),
        "失効が取り消される"
    );
    assert_eq!(audits(&pool, &tenant).await.len(), 1);
}
