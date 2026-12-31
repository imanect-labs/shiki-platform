//! ID の束から本人が見られるノードの名前だけを引く（`StorageService::visible_names`）の結合テスト。
//! 実 Postgres と OpenFGA が必要（`STORAGE_TEST_DATABASE_URL`・`OPENFGA_TEST_URL`。未設定ならスキップ・
//! `SHIKI_REQUIRE_IT=1` なら失敗）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::sync::Arc;
use std::time::Duration;

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, Relation, TenantId};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::object_store::S3Config;
use storage::{
    GeneralAccessLevel, NodeKind, ObjectStore, S3ObjectStore, ShareRole, ShareTarget,
    StorageService,
};
use uuid::Uuid;

struct Env {
    service: StorageService,
    pool: PgPool,
    fga: Arc<dyn AuthzClient>,
}

async fn setup() -> Option<Env> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let Ok(openfga_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    let fga: Arc<dyn AuthzClient> = Arc::new(
        OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url: openfga_url,
                store_name: format!("shiki-visible-names-it-{}", Uuid::new_v4().simple()),
            },
            &authz::model::default_model(),
        )
        .await
        .expect("OpenFGA へ接続できること"),
    );
    // フォルダしか作らないので、オブジェクトストアへは繋がない。
    let store: Arc<dyn ObjectStore> = Arc::new(S3ObjectStore::new(&S3Config {
        internal_endpoint: "http://localhost:9000".into(),
        public_endpoint: "http://localhost:9000".into(),
        bucket: "unused".into(),
        access_key: "unused".into(),
        secret_key: "unused".into(),
        region: "us-east-1".into(),
        presign_get_ttl_secs: 300,
        presign_put_ttl_secs: 900,
        cors_allowed_origins: vec![],
    }));
    let service = StorageService::new(
        pool.clone(),
        store,
        fga.clone(),
        Duration::from_secs(300),
        Duration::from_secs(900),
        1024 * 1024,
    );
    Some(Env { service, pool, fga })
}

async fn member(env: &Env, org: &str, uid: &str) -> AuthContext {
    let ctx = AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: uid.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: None,
        },
        org.into(),
        TenantId::parse("default").unwrap(),
    );
    env.fga
        .write_tuple(
            &ctx.subject(),
            Relation::Member,
            &ctx.ns().organization(org),
        )
        .await
        .unwrap();
    ctx
}

async fn folder(env: &Env, ctx: &AuthContext, name: &str) -> Uuid {
    env.service
        .create_folder(ctx, None, name, None)
        .await
        .unwrap()
        .id
}

/// 見られるものの名前だけが返る。見られない・消えた・種別違い・存在しない・別の組織は、区別なく入らない。
#[tokio::test]
async fn only_live_nodes_the_caller_can_view_are_named() {
    let Some(env) = setup().await else { return };
    let org = format!("org{}", Uuid::new_v4().simple());
    let alice = member(&env, &org, "alice").await;
    let bob = member(&env, &org, "bob").await;
    let shared = folder(&env, &alice, "共有").await;
    let private = folder(&env, &alice, "非公開").await;
    let gone = folder(&env, &alice, "削除済み").await;
    let to_bob = ShareTarget::User { id: "bob".into() };
    for id in [shared, gone] {
        env.service
            .share_node(&alice, id, &to_bob, ShareRole::Viewer, None)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE node SET deleted_at = now() WHERE id = $1 AND tenant_id = 'default'")
        .bind(gone)
        .execute(&env.pool)
        .await
        .unwrap();
    let targets = [
        (NodeKind::Folder, shared),
        (NodeKind::Folder, private),
        (NodeKind::Folder, gone),
        (NodeKind::File, shared),
        (NodeKind::Folder, Uuid::new_v4()),
    ];
    let names = |ctx: AuthContext| {
        let service = &env.service;
        async move {
            let got = service
                .visible_names(&ctx, &targets, Some("t-names"))
                .await
                .unwrap();
            let mut got: Vec<_> = got.into_iter().map(|((_, id), n)| (id, n)).collect();
            got.sort_by(|a, b| a.1.cmp(&b.1));
            got
        }
    };
    assert_eq!(names(bob.clone()).await, [(shared, "共有".to_string())]);
    assert_eq!(
        names(alice).await,
        [
            (shared, "共有".to_string()),
            (private, "非公開".to_string())
        ]
    );
    // 別の組織からは、同じ ID を渡しても 1 つも返らない。
    let other = member(&env, &format!("org{}", Uuid::new_v4().simple()), "bob").await;
    assert_eq!(names(other).await, []);

    assert!(env
        .service
        .visible_names(&bob, &[], None)
        .await
        .unwrap()
        .is_empty());
    // 監査は 1 回 1 行で、件数だけを残す。
    let audited: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT metadata FROM audit_log \
         WHERE org = $1 AND actor = 'bob' AND object_id = 'names'",
    )
    .bind(&org)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        audited,
        [serde_json::json!({ "requested": 5, "returned": 1 })]
    );
}

/// 期限の切れた共有リンクだけで見えていたものは、判定の前に失効して返らない。
#[tokio::test]
async fn expired_share_links_do_not_reveal_names() {
    let Some(env) = setup().await else { return };
    let org = format!("org{}", Uuid::new_v4().simple());
    let alice = member(&env, &org, "alice").await;
    let bob = member(&env, &org, "bob").await;
    let linked = folder(&env, &alice, "リンクで共有").await;
    let targets = [(NodeKind::Folder, linked)];
    let link = env
        .service
        .create_share_link(
            &alice,
            linked,
            GeneralAccessLevel::Organization,
            ShareRole::Viewer,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let count = async || {
        env.service
            .visible_names(&bob, &targets, None)
            .await
            .unwrap()
            .len()
    };
    assert_eq!(count().await, 1, "有効な間は見える");
    sqlx::query(
        "UPDATE node_share_link SET expires_at = now() - interval '1 minute' WHERE link_id = $1",
    )
    .bind(link.link_id)
    .execute(&env.pool)
    .await
    .unwrap();
    assert_eq!(count().await, 0, "期限が切れたら見えない");
}
