//! Langfuse の保存先からテナントの記録を消す・数える（[`llm_gateway::langfuse_store`]）の結合テスト。
//!
//! 実 Postgres の専用 DB に v2 の表を作り、Langfuse 本体（版を答える口）は小さな HTTP の受け口で代える。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::pedantic
)]

use authz::TenantId;
use llm_gateway::{
    langfuse_store::{LangfuseStore, LangfuseStoreError},
    LangfuseConfig,
};
use sqlx::{postgres::PgPoolOptions, Executor, PgPool};

const SCHEMA: &str = include_str!("fixtures/langfuse_v2.sql");

/// 版を答えるだけの Langfuse。
async fn langfuse(version: &'static str) -> String {
    let app = axum::Router::new().route(
        "/api/public/health",
        axum::routing::get(move || async move {
            axum::Json(serde_json::json!({ "status": "OK", "version": version }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn config(base_url: &str) -> LangfuseConfig {
    LangfuseConfig {
        base_url: base_url.into(),
        public_key: "pk".into(),
        secret_key: "sk".into(),
    }
}

/// v2 の表だけを持つ専用の DB を作り、(接続文字列, プール) を返す。
async fn database() -> Option<(String, PgPool, PgPool, String)> {
    let base = shiki_testenv::var("STORAGE_TEST_DATABASE_URL").ok()?;
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&base)
        .await
        .unwrap();
    let name = format!("langfuse_it_{}", uuid::Uuid::new_v4().simple());
    admin
        .execute(format!("CREATE DATABASE {name}").as_str())
        .await
        .unwrap();
    let mut url = reqwest::Url::parse(&base).unwrap();
    url.set_path(&name);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(url.as_str())
        .await
        .unwrap();
    pool.execute(SCHEMA).await.unwrap();
    pool.execute("INSERT INTO api_keys VALUES ('k', 'pk', 'shiki'), ('k2', 'other', 'other')")
        .await
        .unwrap();
    Some((url.to_string(), pool, admin, name))
}

/// 1 テナント分の記録を、従う表も含めて入れる。`o-old` は tenant_id の付いていない古い observation。
async fn seed(pool: &PgPool, project: &str, p: &str, tenant: &str) {
    let sql = format!(
        "INSERT INTO traces VALUES ('{p}t', '{project}', '{{\"tenant_id\":\"{tenant}\"}}', '\"q\"', '\"a\"');
         INSERT INTO observations VALUES
           ('{p}o', '{project}', '{p}t', '{{\"tenant_id\":\"{tenant}\"}}', '\"q\"', '\"a\"'),
           ('{p}o-old', '{project}', '{p}t', '{{\"provider\":\"x\"}}', '\"q\"', '\"a\"'),
           ('{p}o-alone', '{project}', '{p}lost', '{{\"tenant_id\":\"{tenant}\"}}', '\"q\"', '\"a\"');
         INSERT INTO scores VALUES ('{p}s', '{project}', '{p}t', NULL), ('{p}s2', '{project}', '{p}lost', '{p}o-alone');
         INSERT INTO comments VALUES ('{p}c', '{project}', 'TRACE', '{p}t', 'x'), ('{p}c2', '{project}', 'OBSERVATION', '{p}o', 'x');
         INSERT INTO annotation_queue_items VALUES ('{p}q', '{project}', 'TRACE', '{p}t');
         INSERT INTO job_executions VALUES ('{p}j', '{project}', '{p}t', NULL, '{p}s');
         INSERT INTO dataset_items VALUES ('{p}d', '{project}', '{p}t', NULL), ('{p}manual', '{project}', NULL, NULL);
         INSERT INTO dataset_run_items VALUES ('{p}r', '{project}', '{p}manual', '{p}t', NULL);
         INSERT INTO trace_media VALUES ('{p}m', '{project}', '{p}t');
         INSERT INTO observation_media VALUES ('{p}m', '{project}', '{p}t', '{p}o');"
    );
    pool.execute(sql.as_str()).await.unwrap();
}

#[tokio::test]
async fn purge_removes_only_the_tenant_in_the_configured_project() {
    let Some((url, pool, admin, name)) = database().await else {
        return;
    };
    seed(&pool, "shiki", "a", "acme").await;
    seed(&pool, "shiki", "b", "acme2").await;
    // 別の project の同名のテナント・同じ trace に別テナントの印で付いた observation。
    seed(&pool, "other", "z", "acme").await;
    pool.execute(
        "INSERT INTO observations VALUES ('mixed', 'shiki', 'at', '{\"tenant_id\":\"acme2\"}')",
    )
    .await
    .unwrap();

    let base = langfuse("2.95.11").await;
    let store = LangfuseStore::connect(&reqwest::Client::new(), &config(&base), Some(&url))
        .await
        .unwrap();
    let (acme, acme2) = (
        TenantId::parse("acme").unwrap(),
        TenantId::parse("acme2").unwrap(),
    );
    let before = store.count_tenant(&acme).await.unwrap();
    assert_eq!(before["traces"], 1);
    assert_eq!(
        before["observations"], 3,
        "印の無い古いものも、trace からたどる"
    );
    assert_eq!(before.len(), 10, "従う表も数える: {before:?}");
    let neighbour = store.count_tenant(&acme2).await.unwrap();

    let deleted = store.purge_tenant(&acme).await.unwrap();
    assert_eq!(deleted, before.values().sum::<u64>());
    assert!(store.count_tenant(&acme).await.unwrap().is_empty());
    assert_eq!(store.count_tenant(&acme2).await.unwrap(), neighbour);
    let other: i64 = sqlx::query_scalar("SELECT count(*) FROM traces WHERE project_id = 'other'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(other, 1, "ほかの project には触らない");
    assert_eq!(store.purge_tenant(&acme).await.unwrap(), 0, "やり直せる");

    drop(store);
    pool.close().await;
    admin
        .execute(format!("DROP DATABASE {name} WITH (FORCE)").as_str())
        .await
        .unwrap();
}

/// 消せると言えないときは、つながない（理由が分かる）。
#[tokio::test]
async fn connect_refuses_when_it_cannot_promise_erasure() {
    let Some((url, pool, admin, name)) = database().await else {
        return;
    };
    let http = reqwest::Client::new();
    let v2 = langfuse("2.95.11").await;
    let connect = |base: String, db: Option<String>| {
        let http = http.clone();
        async move {
            LangfuseStore::connect(&http, &config(&base), db.as_deref())
                .await
                .err()
                .expect("断る")
        }
    };
    for empty in [None, Some(" ".to_string())] {
        let e = connect(v2.clone(), empty).await;
        assert!(matches!(e, LangfuseStoreError::DatabaseNotConfigured));
        assert!(e.to_string().contains("SHIKI__LLM__LANGFUSE__DATABASE_URL"));
    }
    let secret = "postgres://u:hunter2@host:bad/x";
    let e = connect(v2.clone(), Some(secret.into())).await;
    assert!(matches!(e, LangfuseStoreError::InvalidDatabaseUrl));
    assert!(!e.to_string().contains("hunter2"));

    let v3 = langfuse("3.10.0").await;
    let e = connect(v3, Some(url.clone())).await;
    assert!(matches!(e, LangfuseStoreError::UnsupportedVersion(v) if v == "3.10.0"));
    let e = connect("http://127.0.0.1:1".into(), Some(url.clone())).await;
    assert!(matches!(e, LangfuseStoreError::Unreachable(_)), "{e}");

    pool.execute("DELETE FROM api_keys WHERE public_key = 'pk'")
        .await
        .unwrap();
    let e = connect(v2.clone(), Some(url.clone())).await;
    assert!(matches!(e, LangfuseStoreError::ProjectNotFound));
    pool.close().await;
    admin
        .execute(format!("DROP DATABASE {name} WITH (FORCE)").as_str())
        .await
        .unwrap();
    let e = connect(v2, Some(url)).await;
    assert!(matches!(e, LangfuseStoreError::Db(_)), "{e}");
}
