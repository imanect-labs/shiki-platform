//! テナント設定（ワークフロー実行履歴の保持期間）の結合テスト（#448）。
//!
//! 検証:
//! - 既定は 90 日（migration 0064）で、設定が `get` から読み戻せる
//! - **active なテナントにしか効かない**（撤去中/tombstone は更新しない = 戻り値 None）
//! - 範囲検証が境界を正しく弾く
//! - 設定の変更（保持期間・自律ポリシ）が同じ TX で監査に残る（actor・旧値・新値・チェーン連結・#460）
//!
//! `STORAGE_TEST_DATABASE_URL` 未設定ならスキップ（他の結合テストと同じ env ゲート）。

// テストコード: pedantic/安全系 lint は本番コードのみ厳格化する方針のため許容する。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use storage::tenant::{
    validate_workflow_retention_days, TenantStore, MAX_WORKFLOW_RETENTION_DAYS,
    MIN_WORKFLOW_RETENTION_DAYS,
};
use uuid::Uuid;

async fn setup() -> Option<PgPool> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&db_url)
        .await
        .expect("connect");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migrate");
    Some(pool)
}

#[tokio::test]
async fn workflow_retention_is_readable_and_writable() {
    let Some(pool) = setup().await else { return };
    let store = TenantStore::new(pool);
    let tenant = format!("t{}", Uuid::new_v4().simple());

    let created = store
        .upsert_active(&tenant, "org", "retention test")
        .await
        .unwrap();
    assert_eq!(
        created.workflow_retention_days, 90,
        "既定は 90 日（migration 0064 の DEFAULT）"
    );

    assert_eq!(
        store
            .set_workflow_retention_days(&tenant, 7, "provisioner:test")
            .await
            .unwrap(),
        Some(90),
        "戻りは変更前の日数"
    );
    let after = store.get(&tenant).await.unwrap().unwrap();
    assert_eq!(
        after.workflow_retention_days, 7,
        "設定値が読み戻せる（GC はこの値で消す）"
    );
}

#[tokio::test]
async fn workflow_retention_only_applies_to_active_tenants() {
    let Some(pool) = setup().await else { return };
    let store = TenantStore::new(pool.clone());
    let tenant = format!("t{}", Uuid::new_v4().simple());
    store
        .upsert_active(&tenant, "org", "retention test")
        .await
        .unwrap();

    // 撤去処理中へ遷移すると設定は通らない（進行中の purge と設定変更を競合させない）。
    store.mark_deleting(&tenant).await.unwrap();
    assert_eq!(
        store
            .set_workflow_retention_days(&tenant, 30, "provisioner:test")
            .await
            .unwrap(),
        None,
        "deleting のテナントは更新しない（API は 404 を返す）"
    );

    store.mark_deleted(&tenant).await.unwrap();
    assert_eq!(
        store
            .set_workflow_retention_days(&tenant, 30, "provisioner:test")
            .await
            .unwrap(),
        None,
        "tombstone も更新しない"
    );

    // 存在しないテナントも None（誤って作らない）。
    assert_eq!(
        store
            .set_workflow_retention_days("t-nonexistent", 30, "provisioner:test")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        store
            .set_autonomous_bypass(&tenant, false, "provisioner:test")
            .await
            .unwrap(),
        None,
        "自律ポリシも active でなければ更新しない"
    );
    assert_eq!(
        audit_rows(&pool, &tenant).await,
        vec![],
        "更新しなかった操作は監査に残さない"
    );
}

#[test]
fn workflow_retention_range_is_enforced_at_the_boundaries() {
    for ok in [MIN_WORKFLOW_RETENTION_DAYS, 90, MAX_WORKFLOW_RETENTION_DAYS] {
        assert!(validate_workflow_retention_days(ok).is_ok(), "{ok} は許可");
    }
    for ng in [
        MIN_WORKFLOW_RETENTION_DAYS - 1,
        MAX_WORKFLOW_RETENTION_DAYS + 1,
        -1,
    ] {
        assert!(validate_workflow_retention_days(ng).is_err(), "{ng} は拒否");
    }
}

/// テナントの設定変更の監査行（action・actor・metadata・chained）を記録順に返す。
async fn audit_rows(pool: &PgPool, tenant: &str) -> Vec<(String, String, Value, bool)> {
    sqlx::query_as(
        "SELECT action, actor, metadata, chained FROM audit_log \
         WHERE tenant_id = $1 AND action IN \
           ('tenant.workflow_retention.set', 'tenant.autonomous_policy.set') \
         ORDER BY id",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn setting_changes_are_audited_in_the_same_tx() {
    let Some(pool) = setup().await else { return };
    let store = TenantStore::new(pool.clone());
    let tenant = format!("t{}", Uuid::new_v4().simple());
    let org = format!("o{}", Uuid::new_v4().simple());
    store
        .upsert_active(&tenant, &org, "audit test")
        .await
        .unwrap();

    assert_eq!(
        store
            .set_workflow_retention_days(&tenant, 1, "provisioner:test")
            .await
            .unwrap(),
        Some(90)
    );
    // 範囲外は書込も監査もしない。
    assert!(store
        .set_workflow_retention_days(&tenant, 0, "provisioner:test")
        .await
        .is_err());
    let before: bool =
        sqlx::query_scalar("SELECT allow_autonomous_bypass FROM tenant WHERE tenant_id = $1")
            .bind(&tenant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        store
            .set_autonomous_bypass(&tenant, !before, "provisioner:other")
            .await
            .unwrap(),
        Some(before),
        "戻りは変更前の値"
    );
    let after: bool =
        sqlx::query_scalar("SELECT allow_autonomous_bypass FROM tenant WHERE tenant_id = $1")
            .bind(&tenant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(after, !before);

    assert_eq!(
        audit_rows(&pool, &tenant).await,
        vec![
            (
                "tenant.workflow_retention.set".to_string(),
                "provisioner:test".to_string(),
                json!({"retention_days": 1, "previous": 90}),
                true,
            ),
            (
                "tenant.autonomous_policy.set".to_string(),
                "provisioner:other".to_string(),
                json!({"allow_bypass": !before, "previous": before}),
                true,
            ),
        ],
        "誰が・何を・何から何にしたかがチェーンに連結して残る"
    );
    // 対象は org（前例の tenant.trash_retention.set と同じ）。
    let (object_type, object_id): (String, String) = sqlx::query_as(
        "SELECT object_type, object_id FROM audit_log \
         WHERE tenant_id = $1 AND action = 'tenant.workflow_retention.set'",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (object_type.as_str(), object_id.as_str()),
        ("organization", org.as_str())
    );
}
