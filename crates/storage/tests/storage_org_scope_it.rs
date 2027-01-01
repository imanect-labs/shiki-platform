//! ファイルとフォルダの共有は、呼ぶ人の組織の中だけ（design-caveats PIT-45）。
//!
//! 実 Postgres・RustFS・OpenFGA。同じ組織の人と部署への共有が通ることも並べて見る。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;
use std::time::Duration;

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, FgaObject, Principal, Relation};
use shiki_testenv::directory::{add_role, add_user};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use storage::object_store::S3Config;
use storage::{ObjectStore, S3ObjectStore, ShareRole, ShareTarget, StorageError, StorageService};
use uuid::Uuid;

struct Ctx {
    service: Arc<StorageService>,
    pool: PgPool,
    authz: Arc<dyn AuthzClient>,
}

async fn setup() -> Option<Ctx> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let Ok(openfga_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return None;
    };
    let s3_endpoint = std::env::var("STORAGE_TEST_S3_ENDPOINT")
        .unwrap_or_else(|_| "http://localhost:9000".into());
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    let fga = OpenFgaClient::connect(
        reqwest::Client::new(),
        &OpenFgaConfig {
            base_url: openfga_url,
            store_name: format!("shiki-org-scope-it-{}", Uuid::new_v4().simple()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA へ接続できること");
    let authz: Arc<dyn AuthzClient> = Arc::new(fga);
    let s3 = S3Config {
        internal_endpoint: s3_endpoint.clone(),
        public_endpoint: s3_endpoint,
        bucket: "shiki-it-blobs".into(),
        access_key: std::env::var("STORAGE_TEST_S3_ACCESS_KEY")
            .unwrap_or_else(|_| "minioadmin".into()),
        secret_key: std::env::var("STORAGE_TEST_S3_SECRET_KEY")
            .unwrap_or_else(|_| "minioadmin".into()),
        region: "us-east-1".into(),
        presign_get_ttl_secs: 300,
        presign_put_ttl_secs: 900,
        cors_allowed_origins: vec![],
    };
    let store: Arc<dyn ObjectStore> = Arc::new(S3ObjectStore::new(&s3));
    store.ensure_bucket().await.expect("バケット準備");
    let service = Arc::new(StorageService::new(
        pool.clone(),
        store.clone(),
        authz.clone(),
        Duration::from_mins(5),
        Duration::from_mins(15),
        5 * 1024 * 1024 * 1024,
    ));
    Some(Ctx {
        service,
        pool,
        authz,
    })
}

fn ctx(tenant: &str, org: &str, user: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: user.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        org.into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

async fn tuples(c: &Ctx, obj: &FgaObject) -> Vec<String> {
    let mut out: Vec<String> = c
        .authz
        .read_tuples(obj, None)
        .await
        .unwrap()
        .into_iter()
        .map(|t| format!("{} {}", t.user, t.relation))
        .collect();
    out.sort();
    out
}

/// 共有できるのは同じ組織の名簿にいる人と部署だけ。断ったときは relation を書かない。解除は名簿を見ない。
/// relation が直接付いていても、組織が違えば場所もたどれない。
#[tokio::test]
async fn share_targets_are_limited_to_the_org_directory() {
    let Some(c) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let t = tenant.as_str();
    let (alice, carol) = (ctx(t, "acme", "alice"), ctx(t, "acme", "carol"));
    let bob = ctx(t, "beta", "bob");
    add_user(&c.pool, t, "acme", "carol").await;
    add_role(&c.pool, t, "acme", "sales").await;
    add_user(&c.pool, t, "beta", "bob").await;
    add_role(&c.pool, t, "beta", "legal").await;
    let org = alice.ns().organization("acme");
    c.authz
        .write_tuple(&alice.subject(), Relation::Member, &org)
        .await
        .unwrap();
    let s = &c.service;
    let folder = s.create_folder(&alice, None, "共有", None).await.unwrap();
    let file = s
        .write_file_internal(&alice, None, "共有.txt", b"org", "text/plain", None)
        .await
        .unwrap();
    let user = |id: &str| ShareTarget::User { id: id.into() };
    let role = |id: &str| ShareTarget::Role { id: id.into() };
    let ns = alice.ns();
    for (id, obj) in [
        (folder.id, ns.folder(&folder.id.to_string())),
        (file.id, ns.file(&file.id.to_string())),
    ] {
        let before = tuples(&c, &obj).await;
        for target in [user("bob"), role("legal"), user("nobody"), role("nowhere")] {
            for r in [ShareRole::Viewer, ShareRole::Editor] {
                let res = s.share_node(&alice, id, &target, r, None).await;
                assert!(
                    matches!(res, Err(StorageError::Invalid(_))),
                    "{target:?}: {res:?}"
                );
            }
        }
        assert_eq!(tuples(&c, &obj).await, before);
        assert!(s.list_shares(&alice, id, None).await.unwrap().is_empty());

        for target in [user("carol"), role("sales")] {
            s.share_node(&alice, id, &target, ShareRole::Viewer, None)
                .await
                .unwrap();
        }
        assert_eq!(s.list_shares(&alice, id, None).await.unwrap().len(), 2);
        c.authz
            .write_tuple(&bob.subject(), Relation::Viewer, &obj)
            .await
            .unwrap();
        s.breadcrumb(&carol, id, None).await.unwrap();
        for away in [&bob, &ctx(t, "beta", "carol")] {
            let res = s.breadcrumb(away, id, None).await;
            assert!(matches!(res, Err(StorageError::NotFound)), "{res:?}");
        }

        for target in [user("bob"), user("carol"), role("sales")] {
            s.unshare_node(&alice, id, &target, ShareRole::Viewer, None)
                .await
                .unwrap();
        }
        assert_eq!(tuples(&c, &obj).await, before);
    }
}
