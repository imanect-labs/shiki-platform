//! 組織の名簿（`directory_user`・`directory_role`）に、テストの登場人物を載せる。
//!
//! 共有できる相手は同じ組織の名簿にいる人と部署だけなので（design-caveats PIT-45）、共有を使う結合テストは先にここで
//! 相手を載せる。名簿への登録は、本番ではログインのときの同期と管理画面が行う。

use sqlx::PgPool;

/// 人を組織の名簿に載せる（載っていれば、その組織へ移す）。
///
/// # Panics
///
/// DB に書けないとき。
pub async fn add_user(pool: &PgPool, tenant: &str, org: &str, user: &str) {
    // querylint: allow(scope/column-write, scope/conflict-target) 名簿は 1 テナント 1 人（1 部署）1 組織で、本番の同期と同じく今の組織へ移す。テスト専用。
    let result = sqlx::query(
        "INSERT INTO directory_user (user_id, tenant_id, org, email, display_name) \
         VALUES ($1, $2, $3, $1, $1) \
         ON CONFLICT (tenant_id, user_id) DO UPDATE SET org = excluded.org",
    )
    .bind(user)
    .bind(tenant)
    .bind(org)
    .execute(pool)
    .await;
    if let Err(e) = result {
        crate::fail(&format!("名簿に {user} を載せられません: {e}"));
    }
}

/// 部署（ロール）を組織の名簿に載せる（載っていれば、その組織へ移す）。
///
/// # Panics
///
/// DB に書けないとき。
pub async fn add_role(pool: &PgPool, tenant: &str, org: &str, role: &str) {
    // querylint: allow(scope/column-write, scope/conflict-target) 名簿は 1 テナント 1 人（1 部署）1 組織で、本番の同期と同じく今の組織へ移す。テスト専用。
    let result = sqlx::query(
        "INSERT INTO directory_role (role_id, tenant_id, org, display_name) \
         VALUES ($1, $2, $3, $1) \
         ON CONFLICT (tenant_id, role_id) DO UPDATE SET org = excluded.org",
    )
    .bind(role)
    .bind(tenant)
    .bind(org)
    .execute(pool)
    .await;
    if let Err(e) = result {
        crate::fail(&format!("名簿に {role} を載せられません: {e}"));
    }
}
