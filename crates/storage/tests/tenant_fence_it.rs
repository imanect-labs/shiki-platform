//! テナント撤去と、途中で届く権限の書き込みの排他（[`storage::tenant_fence`]・#855）と、名前空間ごとの一掃
//! （`OpenFgaClient::purge_tenant_tuples`・#718）の結合テスト。実 Postgres・OpenFGA・RustFS が必要。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::pedantic
)]

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use authz::{
    AuthzClient, AuthzError, Consistency, FgaObject, Namespace, ObjectType, OpenFgaClient,
    OpenFgaConfig, ReadTupleKey, Relation, Subject, TenantId,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::{
    object_store::S3Config,
    tenant_fence::{FencedAuthz, TenantFence},
    S3ObjectStore, StorageService, TenantStore,
};
use tokio::sync::Semaphore;
use uuid::Uuid;

/// 本物の OpenFGA の手前で、書き込みを止めておける [`AuthzClient`]。
struct Paused {
    inner: Arc<OpenFgaClient>,
    /// 書き込みが届いた合図。
    reached: Semaphore,
    /// 続けてよい数。
    go: Semaphore,
}

#[async_trait]
impl AuthzClient for Paused {
    async fn check(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
        c: Consistency,
    ) -> Result<bool, AuthzError> {
        self.inner.check(s, r, o, c).await
    }
    async fn write_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.reached.add_permits(1);
        self.go.acquire().await.unwrap().forget();
        self.inner.write_tuple(s, r, o).await
    }
    async fn delete_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.inner.delete_tuple(s, r, o).await
    }
    async fn read_tuples(
        &self,
        o: &FgaObject,
        r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        self.inner.read_tuples(o, r).await
    }
    async fn list_objects(
        &self,
        s: &Subject,
        r: Relation,
        t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        self.inner.list_objects(s, r, t).await
    }
    async fn delete_object_tuples(&self, o: &FgaObject) -> Result<u32, AuthzError> {
        self.inner.delete_object_tuples(o).await
    }
    async fn read_subject_objects(
        &self,
        s: &Subject,
        t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        self.inner.read_subject_objects(s, t).await
    }
}

struct Env {
    pool: PgPool,
    fga_url: String,
    fga: Arc<OpenFgaClient>,
    storage: StorageService,
    tenant: TenantId,
}

async fn setup() -> Option<Env> {
    let db_url = shiki_testenv::var("STORAGE_TEST_DATABASE_URL").ok()?;
    let fga_url = shiki_testenv::var("OPENFGA_TEST_URL").ok()?;
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&db_url)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    // store 全体を読む処理なので、ほかのテストのタプルが混ざらない専用の store を使う。
    let fga = Arc::new(
        OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url: fga_url.clone(),
                store_name: format!("shiki-fence-it-{}", Uuid::new_v4()),
            },
            &authz::model::default_model(),
        )
        .await
        .unwrap(),
    );
    let key = |name: &str| std::env::var(name).unwrap_or_else(|_| "minioadmin".to_string());
    let endpoint = shiki_testenv::var("STORAGE_TEST_S3_ENDPOINT").ok()?;
    let s3 = S3Config {
        internal_endpoint: endpoint.clone(),
        public_endpoint: endpoint,
        bucket: "shiki-it-blobs".into(),
        access_key: key("STORAGE_TEST_S3_ACCESS_KEY"),
        secret_key: key("STORAGE_TEST_S3_SECRET_KEY"),
        region: "us-east-1".into(),
        presign_get_ttl_secs: 60,
        presign_put_ttl_secs: 60,
        cors_allowed_origins: vec![],
    };
    let storage = StorageService::new(
        pool.clone(),
        Arc::new(S3ObjectStore::new(&s3)),
        fga.clone(),
        Duration::from_secs(60),
        Duration::from_secs(60),
        1024,
    );
    let tenant = TenantId::parse(format!("fence{}", Uuid::new_v4().simple())).unwrap();
    TenantStore::new(pool.clone())
        .upsert_active(&tenant, &tenant, "fence")
        .await
        .unwrap();
    Some(Env {
        pool,
        fga_url,
        fga,
        storage,
        tenant,
    })
}

fn fence(pool: &PgPool) -> TenantFence {
    TenantFence::connect_lazy(pool.connect_options().as_ref().clone(), 2)
}

async fn set_status(pool: &PgPool, tenant: &TenantId, status: &str) {
    sqlx::query("UPDATE tenant SET status = $2 WHERE tenant_id = $1")
        .bind(tenant.as_str())
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
}

/// 撤去より先に始まった書き込みは撤去が待ってから消し、撤去が始まった後の書き込みは断る。
#[tokio::test]
async fn a_write_in_flight_is_waited_for_and_later_writes_are_refused() {
    let Some(env) = setup().await else { return };
    let paused = Arc::new(Paused {
        inner: env.fga.clone(),
        reached: Semaphore::new(0),
        go: Semaphore::new(0),
    });
    let authz = Arc::new(FencedAuthz::new(paused.clone(), fence(&env.pool)));
    let ns = Namespace::for_tenant(&env.tenant);
    let (alice, record) = (ns.user("alice"), ns.data_record("r1"));

    // 柵を通り、OpenFGA に書く直前で止まっている書き込み。
    let writing = tokio::spawn({
        let (authz, alice, record) = (authz.clone(), alice.clone(), record.clone());
        async move { authz.write_tuple(&alice, Relation::Viewer, &record).await }
    });
    paused.reached.acquire().await.unwrap().forget();

    // 撤去は、その書き込みが終わるまで始まらない。
    let begin = env.storage.begin_tenant_purge(&env.tenant);
    tokio::pin!(begin);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut begin)
            .await
            .is_err(),
        "書き込みの途中で撤去が始まった"
    );
    paused.go.add_permits(1);
    assert!(writing.await.unwrap().unwrap());
    let guard = tokio::time::timeout(Duration::from_secs(10), begin)
        .await
        .expect("書き込みが終われば始まる")
        .unwrap();

    // 撤去中は付けられない。外すほうは通る（失敗した書き込みの後始末に要る）。
    let late = ns.data_record("r2");
    let refused = authz.write_tuple(&alice, Relation::Viewer, &late).await;
    assert!(
        matches!(refused, Err(AuthzError::TenantClosed)),
        "{refused:?}"
    );
    assert!(!authz
        .delete_tuple(&alice, Relation::Viewer, &late)
        .await
        .unwrap());
    set_status(&env.pool, &env.tenant, "deleting").await;

    // 待った書き込みの分も含めて消える。
    assert_eq!(env.fga.purge_tenant_tuples(&env.tenant).await.unwrap(), 1);
    assert!(env
        .fga
        .count_tenant_tuples(&env.tenant)
        .await
        .unwrap()
        .is_empty());

    // 排他を放した後も、撤去中・撤去済みの間は付けられない。
    drop(guard);
    for status in ["deleting", "deleted"] {
        set_status(&env.pool, &env.tenant, status).await;
        let refused = authz.write_tuple(&alice, Relation::Viewer, &record).await;
        assert!(matches!(refused, Err(AuthzError::TenantClosed)), "{status}");
    }
    assert!(env
        .fga
        .count_tenant_tuples(&env.tenant)
        .await
        .unwrap()
        .is_empty());
}

/// 呼ぶ側が本体のプールの接続をすべて握っていても、柵は専用の接続で通るので固まらない。
#[tokio::test]
async fn fence_does_not_wait_for_the_callers_pool() {
    let Some(env) = setup().await else { return };
    let main = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(env.pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let authz = FencedAuthz::new(env.fga.clone(), fence(&main));
    let held = main.begin().await.unwrap();
    let ns = Namespace::for_tenant(&env.tenant);
    let written = tokio::time::timeout(
        Duration::from_secs(5),
        authz.write_tuple(&ns.user("alice"), Relation::Viewer, &ns.file("f1")),
    )
    .await
    .expect("本体のプールを待って固まった")
    .unwrap();
    assert!(written);
    held.rollback().await.unwrap();
}

/// テナントの状態を確かめられないときは、付けない。
#[tokio::test]
async fn an_unreachable_database_refuses_the_write() {
    let Some(env) = setup().await else { return };
    let unreachable = "postgres://postgres@127.0.0.1:1/none".parse().unwrap();
    let authz = FencedAuthz::new(env.fga.clone(), TenantFence::connect_lazy(unreachable, 1));
    let ns = Namespace::for_tenant(&env.tenant);
    let refused = tokio::time::timeout(
        Duration::from_secs(20),
        authz.write_tuple(&ns.user("alice"), Relation::Viewer, &ns.file("f1")),
    )
    .await
    .unwrap();
    assert!(
        matches!(refused, Err(AuthzError::TenantCheck(_))),
        "{refused:?}"
    );
}

/// モデルが許す「誰に・どの関係を」を 1 つずつ、`tenant` の名前空間のタプルにする。
///
/// モデルの JSON から読むので、型や関係を足すと自動で対象に入る。
fn every_tuple(tenant: &str) -> (Vec<serde_json::Value>, std::collections::BTreeSet<String>) {
    let model = authz::model::default_model();
    let mut tuples = Vec::new();
    let mut types = std::collections::BTreeSet::new();
    for def in model["type_definitions"].as_array().unwrap() {
        let ty = def["type"].as_str().unwrap();
        let Some(relations) = def["metadata"]["relations"].as_object() else {
            continue;
        };
        for (relation, meta) in relations {
            for who in meta["directly_related_user_types"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let who_type = who["type"].as_str().unwrap();
                let user = if who.get("wildcard").is_some() {
                    format!("{who_type}:*")
                } else if let Some(r) = who["relation"].as_str().filter(|r| !r.is_empty()) {
                    format!("{who_type}:{tenant}|w#{r}")
                } else {
                    format!("{who_type}:{tenant}|w")
                };
                types.insert(ty.to_string());
                tuples.push(serde_json::json!({
                    "user": user, "relation": relation, "object": format!("{ty}:{tenant}|o"),
                }));
            }
        }
    }
    (tuples, types)
}

/// モデルの全種類のタプルが消え、名前の前方が同じ隣のテナントのタプルは 1 件も変わらない。
#[tokio::test]
async fn every_type_in_the_model_is_swept_and_the_neighbour_is_untouched() {
    let Some(env) = setup().await else { return };
    let neighbour = TenantId::parse(format!("{}2", env.tenant)).unwrap();
    let (mine, types) = every_tuple(&env.tenant);
    let (theirs, _) = every_tuple(&neighbour);
    assert!(types.contains("data_record"), "{types:?}");
    // ページ（100 件）をまたいで消すことも確かめるため、数を足す。
    let many = (0..250).map(|i| {
        serde_json::json!({
            "user": format!("user:{}|u{i}", env.tenant),
            "relation": "viewer",
            "object": format!("file:{}|f{i}", env.tenant),
        })
    });
    let all: Vec<_> = mine.iter().chain(&theirs).cloned().chain(many).collect();
    let url = format!("{}/stores/{}/write", env.fga_url, env.fga.store_id());
    for chunk in all.chunks(50) {
        let resp = reqwest::Client::new()
            .post(&url)
            .json(&serde_json::json!({
                "writes": { "tuple_keys": chunk },
                "authorization_model_id": env.fga.model_id(),
            }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success(), "{}", resp.text().await.unwrap());
    }
    let before = env.fga.count_tenant_tuples(&env.tenant).await.unwrap();
    assert_eq!(
        before
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        types,
        "種類ごとに数えられる"
    );
    let neighbour_before = env.fga.count_tenant_tuples(&neighbour).await.unwrap();
    assert_eq!(neighbour_before.values().sum::<u64>(), theirs.len() as u64);

    let deleted = env.fga.purge_tenant_tuples(&env.tenant).await.unwrap();
    assert_eq!(deleted, mine.len() as u64 + 250);
    assert!(env
        .fga
        .count_tenant_tuples(&env.tenant)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        env.fga.count_tenant_tuples(&neighbour).await.unwrap(),
        neighbour_before
    );
    // やり直しても何も起きない。
    assert_eq!(env.fga.purge_tenant_tuples(&env.tenant).await.unwrap(), 0);
}

/// 無い store は作らずにエラーにする（名前の打ち間違いで「残りなし」と答えない）。
#[tokio::test]
async fn a_missing_store_is_an_error_and_is_not_created() {
    let Some(env) = setup().await else { return };
    let cfg = OpenFgaConfig {
        base_url: env.fga_url,
        store_name: format!("missing-{}", Uuid::new_v4()),
    };
    for _ in 0..2 {
        let opened = OpenFgaClient::open_existing(reqwest::Client::new(), &cfg).await;
        assert!(matches!(opened, Err(AuthzError::StoreUnavailable(_))));
    }
}
