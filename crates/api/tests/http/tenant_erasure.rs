//! テナント撤去（`DELETE /admin/tenants/{id}`）と残りの確認（`api::tenant_erasure`）の結合テスト。
//!
//! 実 Postgres・OpenFGA・RustFS・Redis・Qdrant に 2 テナント分のデータを全置き場所へ置いて、片方だけを消す。
//! Keycloak はメモリ上のモック、Langfuse は実 Postgres の専用 DB（v2 の表）と、版を答える受け口で代える。

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    },
};

use api::{
    error::ApiError,
    routes::admin::{delete_tenant, ProvisionerIdentity},
    session::RedisSessionStore,
    tenant_erasure::{Finding, Place, Report, Stores},
};
use authz::{AuthContext, OpenFgaClient, OpenFgaConfig, TenantId};
use axum::{
    extract::{Extension, Path, Query, State},
    routing::{delete, get, post},
    Json, Router,
};
use serde_json::{json, Value};
use sqlx::{Executor, PgPool};
use storage::{
    tenant_fence::{FencedAuthz, TenantFence},
    ObjectStore, S3ObjectStore, TenantStatus,
};
use uuid::Uuid;

use super::*;

/// メモリ上の Keycloak（利用者の属性検索・group の木・LDAP 接続だけ）。
#[derive(Default)]
struct Kc {
    /// 利用者 id → テナント。
    users: BTreeMap<String, String>,
    /// group id → (親, 名前)。id は親からのパス。
    groups: BTreeMap<String, (Option<String>, String)>,
    /// LDAP 接続 id → 所有テナント。
    ldap: BTreeMap<String, String>,
}

type KcState = Arc<Mutex<Kc>>;

impl Kc {
    fn add_group(&mut self, path: &[&str]) {
        for i in 1..=path.len() {
            let parent = (i > 1).then(|| path[..i - 1].join("."));
            self.groups
                .insert(path[..i].join("."), (parent, path[i - 1].to_string()));
        }
    }

    fn children(&self, parent: Option<&str>) -> Value {
        self.groups
            .iter()
            .filter(|(_, (p, _))| p.as_deref() == parent)
            .map(|(id, (_, name))| json!({ "id": id, "name": name }))
            .collect()
    }
}

async fn keycloak(kc: KcState) -> String {
    type Q = Query<BTreeMap<String, String>>;
    let app = Router::new()
        .route(
            "/realms/shiki/protocol/openid-connect/token",
            post(|| async { Json(json!({ "access_token": "t", "expires_in": 60 })) }),
        )
        .route(
            "/admin/realms/shiki/users",
            get(|State(kc): State<KcState>, Query(q): Q| async move {
                let first: usize = q["first"].parse().unwrap();
                let tenant = q["q"].strip_prefix("tenant:").unwrap().to_string();
                let kc = kc.lock().unwrap();
                let found = kc.users.iter().filter(|(_, t)| **t == tenant);
                Json::<Value>(
                    found
                        .skip(first)
                        .map(|(id, _)| json!({ "id": id, "username": id }))
                        .collect(),
                )
            }),
        )
        .route(
            "/admin/realms/shiki/users/{id}",
            delete(
                |State(kc): State<KcState>, Path(id): Path<String>| async move {
                    kc.lock().unwrap().users.remove(&id);
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route(
            "/admin/realms/shiki/groups",
            get(|State(kc): State<KcState>, Query(q): Q| async move {
                let all = kc.lock().unwrap().children(None);
                Json(page(all, &q))
            }),
        )
        .route(
            "/admin/realms/shiki/groups/{id}/children",
            get(
                |State(kc): State<KcState>, Path(id): Path<String>, Query(q): Q| async move {
                    let all = kc.lock().unwrap().children(Some(&id));
                    Json(page(all, &q))
                },
            ),
        )
        .route(
            "/admin/realms/shiki/groups/{id}",
            delete(
                |State(kc): State<KcState>, Path(id): Path<String>| async move {
                    let under = format!("{id}.");
                    kc.lock()
                        .unwrap()
                        .groups
                        .retain(|g, _| *g != id && !g.starts_with(&under));
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route(
            "/admin/realms/shiki/components",
            get(|State(kc): State<KcState>| async move {
                let kc = kc.lock().unwrap();
                Json::<Value>(
                    kc.ldap
                        .iter()
                        .map(|(id, tenant)| {
                            json!({
                                "id": id, "name": id, "providerId": "ldap",
                                "providerType": "org.keycloak.storage.UserStorageProvider",
                                "parentId": "realm", "config": { "shiki.tenant": [tenant] },
                            })
                        })
                        .collect(),
                )
            }),
        )
        .route(
            "/admin/realms/shiki/components/{id}",
            delete(
                |State(kc): State<KcState>, Path(id): Path<String>| async move {
                    kc.lock().unwrap().ldap.remove(&id);
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(kc);
    serve(app).await
}

/// 2 ページ目以降は空にする（モックは 1 ページに全部入る）。
fn page(all: Value, q: &BTreeMap<String, String>) -> Value {
    match q.get("first").map(String::as_str) {
        None | Some("0") => all,
        _ => json!([]),
    }
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

struct Env {
    state: AppState,
    stores: Stores,
    pool: PgPool,
    fga: Arc<OpenFgaClient>,
    objects: S3ObjectStore,
    sessions: Arc<RedisSessionStore>,
    vectors: rag::QdrantVectorStore,
    fulltext: Arc<rag::TantivyFulltext>,
    langfuse: PgPool,
    /// Langfuse 本体が答えるか。
    langfuse_up: Arc<AtomicBool>,
    /// Langfuse 本体が受け取った記録の数。
    ingested: Arc<AtomicUsize>,
    kc: KcState,
    dir: PathBuf,
}

async fn env() -> Option<Env> {
    let db_url = shiki_testenv::var("STORAGE_TEST_DATABASE_URL").ok()?;
    let fga_url = shiki_testenv::var("OPENFGA_TEST_URL").ok()?;
    let redis_url = shiki_testenv::var("REDIS_TEST_URL").ok()?;
    let s3_url = shiki_testenv::var("STORAGE_TEST_S3_ENDPOINT").ok()?;
    let qdrant_url = shiki_testenv::var("RAG_TEST_QDRANT_URL").ok()?;
    let qdrant_key = shiki_testenv::var("RAG_TEST_QDRANT_API_KEY").ok();
    let pool = PgPoolOptions::new()
        .max_connections(6)
        .connect(&db_url)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    let run = Uuid::new_v4().simple().to_string();
    let dir = std::env::temp_dir().join(format!("shiki-erasure-{run}"));
    std::fs::create_dir_all(dir.join("index")).unwrap();

    // Langfuse（v2 の表だけの専用 DB ＋ 版を答える受け口）。
    let lf_name = format!("erasure_lf_{run}");
    pool.execute(format!("CREATE DATABASE {lf_name}").as_str())
        .await
        .unwrap();
    let mut lf_url = reqwest::Url::parse(&db_url).unwrap();
    lf_url.set_path(&lf_name);
    let langfuse = PgPoolOptions::new()
        .max_connections(1)
        .connect(lf_url.as_str())
        .await
        .unwrap();
    langfuse
        .execute(include_str!(
            "../../../llm-gateway/tests/fixtures/langfuse_v2.sql"
        ))
        .await
        .unwrap();
    langfuse
        .execute("INSERT INTO api_keys VALUES ('k', 'pk', 'shiki')")
        .await
        .unwrap();
    let langfuse_up = Arc::new(AtomicBool::new(true));
    let up = Arc::clone(&langfuse_up);
    let ingested = Arc::new(AtomicUsize::new(0));
    let received = Arc::clone(&ingested);
    let lf_base = serve(
        Router::new()
            .route(
                "/api/public/health",
                get(move || async move {
                    if up.load(Ordering::SeqCst) {
                        Ok(Json(json!({ "version": "2.95.11" })))
                    } else {
                        Err(StatusCode::BAD_GATEWAY)
                    }
                }),
            )
            .route(
                "/api/public/ingestion",
                post(move || async move {
                    received.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "successes": [], "errors": [] }))
                }),
            ),
    )
    .await;
    let kc = KcState::default();
    let kc_base = keycloak(Arc::clone(&kc)).await;

    let s3 = storage::S3Config {
        internal_endpoint: s3_url.clone(),
        public_endpoint: s3_url,
        bucket: "shiki-it-blobs".into(),
        access_key: std::env::var("STORAGE_TEST_S3_ACCESS_KEY")
            .unwrap_or_else(|_| "minioadmin".into()),
        secret_key: std::env::var("STORAGE_TEST_S3_SECRET_KEY")
            .unwrap_or_else(|_| "minioadmin".into()),
        region: "us-east-1".into(),
        presign_get_ttl_secs: 60,
        presign_put_ttl_secs: 60,
        cors_allowed_origins: vec![],
    };
    let mut config = base_config();
    config.database.url = db_url;
    config.auth.tenancy = Tenancy::Multi;
    config.auth.internal_base_url = Some(format!("{kc_base}/realms/shiki"));
    config.auth.provisioner_client_id = Some("p".into());
    config.auth.provisioner_client_secret = Some("s".into());
    config.authz = AuthzConfig {
        base_url: fga_url,
        store_name: format!("shiki-erasure-it-{run}"),
    };
    config.session.redis_url = redis_url;
    config.storage.s3 = Some(s3.clone());
    config.rag.enabled = true;
    config.rag.qdrant_url = qdrant_url;
    config.rag.qdrant_api_key = qdrant_key;
    config.rag.embedding_model_version = format!("erasure-{run}");
    config.rag.index_data_dir = dir.join("index").to_string_lossy().into_owned();
    config.llm.chatgpt.credential_path = dir.join("chatgpt.json").to_string_lossy().into_owned();
    config.llm.langfuse = Some(LangfuseConfig {
        base_url: lf_base,
        public_key: "pk".into(),
        secret_key: "sk".into(),
        database_url: Some(lf_url.to_string()),
    });

    let fga = Arc::new(
        OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url: config.authz.base_url.clone(),
                store_name: config.authz.store_name.clone(),
            },
            &authz::model::default_model(),
        )
        .await
        .unwrap(),
    );
    let fence = TenantFence::connect_lazy(pool.connect_options().as_ref().clone(), 2);
    let authz: Arc<dyn AuthzClient> = Arc::new(FencedAuthz::new(fga.clone(), fence));
    let objects = S3ObjectStore::new(&s3);
    objects.ensure_bucket().await.unwrap();
    let sessions = Arc::new(
        RedisSessionStore::connect(&config.session.redis_url)
            .await
            .unwrap(),
    );
    let vector_store = || {
        rag::QdrantVectorStore::new(
            reqwest::Client::new(),
            &config.rag.qdrant_url,
            &config.rag.embedding_model_version,
        )
        .with_api_key(config.rag.qdrant_api_key.as_deref())
        .unwrap()
    };
    let fulltext = Arc::new(rag::TantivyFulltext::with_limits(
        &config.rag.index_data_dir,
        config.rag.tantivy_limits(),
    ));

    let mut state = state_with_authz(sessions.clone(), authz.clone());
    state.storage = Arc::new(storage::StorageService::new(
        pool.clone(),
        Arc::new(S3ObjectStore::new(&s3)),
        authz.clone(),
        Duration::from_secs(60),
        Duration::from_secs(60),
        1024,
    ));
    state.directory = Arc::new(storage::DirectoryStore::new(pool.clone()));
    state.tenants = Arc::new(storage::TenantStore::new(pool.clone()));
    state.data = Arc::new(data::DataStore::new(
        pool.clone(),
        authz,
        Arc::new(api::data_refs::ApiRefResolver {
            directory: state.directory.clone(),
            storage: state.storage.clone(),
        }),
    ));
    state.rag_admin = Arc::new(rag::RagAdmin::new(
        pool.clone(),
        Some(Arc::new(vector_store())),
        Some(fulltext.clone()),
    ));
    let vectors = vector_store();
    state.config = Arc::new(config);
    let stores = Stores::from_config(Arc::clone(&state.config)).unwrap();
    Some(Env {
        state,
        stores,
        pool,
        fga,
        objects,
        sessions,
        vectors,
        fulltext,
        langfuse,
        langfuse_up,
        ingested,
        kc,
        dir,
    })
}

fn context(tenant: &TenantId) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.to_string()),
        },
        tenant.to_string(),
        tenant.clone(),
    )
}

impl Env {
    /// `place` に `tenant` のデータを 1 件置く。
    async fn leave(&self, place: Place, tenant: &TenantId) {
        let t = tenant.as_str();
        match place {
            Place::Sessions => {
                let record = session_record(now() + 600, None, "csrf");
                self.sessions
                    .put(t, "s1", &record, Duration::from_secs(600))
                    .await
                    .unwrap();
            }
            Place::IdentityProvider => {
                let mut kc = self.kc.lock().unwrap();
                kc.users.insert(format!("{t}-user"), t.into());
                kc.add_group(&["tenants", t, "org"]);
                kc.add_group(&["__shiki_roles", t]);
                kc.ldap.insert(format!("{t}-ldap"), t.into());
            }
            Place::Database => {
                sqlx::query(
                    "INSERT INTO directory_user (tenant_id, org, user_id, email, display_name) \
                     VALUES ($1, 'o', $2, 'x@example.com', 'x')",
                )
                .bind(t)
                .bind(Uuid::new_v4().to_string())
                .execute(&self.pool)
                .await
                .unwrap();
                // 文脈が無いと見えない表（RLS の厳格なポリシー）も数え、消せること。
                let mut tx = storage::db_tenant::begin_tenant_tx(&self.pool, tenant)
                    .await
                    .unwrap();
                sqlx::query(
                    "INSERT INTO bug_report_policy (tenant_id, org, settings, rev, updated_by) \
                     VALUES ($1, $2, '{}', 1, 'x')",
                )
                .bind(t)
                .bind(Uuid::new_v4().to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
                tx.commit().await.unwrap();
            }
            Place::Objects => {
                let bundle = storage::content_address::miniapp_bundle_key(t, "sha");
                for key in [format!("{t}/o/sha"), bundle] {
                    self.objects
                        .put_object(&key, b"x".to_vec(), "text/plain")
                        .await
                        .unwrap();
                }
            }
            Place::SearchIndex => self.index(tenant).await,
            Place::PersonalCredential => std::fs::write(
                self.dir.join("chatgpt.json"),
                json!({ "owner": { "tenant_id": t, "org": "o", "principal_id": "alice" } })
                    .to_string(),
            )
            .unwrap(),
            Place::LlmTraces => {
                let sql = format!(
                    "INSERT INTO traces VALUES ('{t}', 'shiki', '{{\"tenant_id\":\"{t}\"}}')"
                );
                self.langfuse.execute(sql.as_str()).await.unwrap();
            }
            Place::Permissions => {
                // 台帳に行の無いタプル（撤去の途中で届いた書き込みや、個別共有した行の形）。柵を通さずに直接置く。
                let ns = authz::Namespace::for_tenant(t);
                self.fga
                    .write_tuple(&ns.user("bob"), Relation::Viewer, &ns.data_record("r"))
                    .await
                    .unwrap();
            }
        }
    }

    async fn index(&self, tenant: &TenantId) {
        let ctx = context(tenant);
        rag::VectorStore::ensure_ready(&self.vectors, 2)
            .await
            .unwrap();
        let node = Uuid::new_v4();
        let chunk = Uuid::new_v4();
        rag::VectorStore::upsert(
            &self.vectors,
            &ctx,
            &[rag::ChunkPoint {
                chunk_id: chunk,
                node_id: node,
                version: 1,
                authz_tags: vec![],
                vector: vec![0.1, 0.2],
            }],
        )
        .await
        .unwrap();
        rag::FulltextIndex::replace_node(
            self.fulltext.as_ref(),
            &ctx,
            node,
            &[rag::FulltextDoc {
                chunk_id: chunk,
                node_id: node,
                version: 1,
                text: "x",
                authz_tags: &[],
            }],
        )
        .unwrap();
    }

    async fn delete(&self, tenant: &TenantId) -> Result<StatusCode, ApiError> {
        delete_tenant(
            State(self.state.clone()),
            Extension(ProvisionerIdentity("test".into())),
            Path(tenant.to_string()),
        )
        .await
    }

    async fn status(&self, tenant: &TenantId) -> TenantStatus {
        self.state
            .tenants
            .get(tenant)
            .await
            .unwrap()
            .unwrap()
            .status
    }

    async fn tenant(&self, id: String) -> TenantId {
        let tenant = TenantId::parse(id).unwrap();
        self.state
            .tenants
            .upsert_active(&tenant, &tenant, "erasure")
            .await
            .unwrap();
        tenant
    }

    async fn close(self) {
        let name: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&self.langfuse)
            .await
            .unwrap();
        self.langfuse.close().await;
        self.pool
            .execute(format!("DROP DATABASE {name} WITH (FORCE)").as_str())
            .await
            .unwrap();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 置き場所ごとの残りの件数。調べられなかった所があれば失敗させる。
fn counts(report: &Report) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for (place, finding) in &report.findings {
        let Finding::Counted(rest) = finding else {
            panic!("{place:?}: {finding:?}");
        };
        for r in rest {
            out.insert(format!("{place:?}/{}", r.kind), r.count);
        }
    }
    out
}

/// 全置き場所に 1 件以上置いたテナントを撤去すると残りが 0 件になり、名前の前方が同じ隣のテナントは変わらない。
/// 消した後に 1 か所だけ残すと、その置き場所だけが残りとして出て、やり直すと片付く。
#[tokio::test]
async fn deleting_a_tenant_leaves_nothing_and_the_neighbour_is_untouched() {
    let Some(env) = env().await else { return };
    let id = format!("er{}", Uuid::new_v4().simple());
    let gone = env.tenant(id.clone()).await;
    let neighbour = env.tenant(format!("{id}2")).await;

    // 本物の経路でも置く（初期管理者の権限・フォルダ・構造化データの表）。
    let ctx = context(&gone);
    env.state
        .storage
        .provision_tenant_admin(&gone, &gone, "alice", "test")
        .await
        .unwrap();
    env.state
        .data
        .create_table(
            &ctx,
            data::NewDataTable {
                name: "rows".into(),
                schema: serde_json::from_value(json!({
                    "fields": [{ "key": "value", "type": "text" }]
                }))
                .unwrap(),
            },
            None,
        )
        .await
        .unwrap();
    env.state
        .storage
        .create_folder(&ctx, None, "f", None)
        .await
        .unwrap();
    for place in Place::ALL {
        // 資格情報のファイルは 1 つだけなので、消すほうのテナントのものを置く。
        if *place != Place::PersonalCredential {
            env.leave(*place, &neighbour).await;
        }
        env.leave(*place, &gone).await;
    }
    let before = env.stores.inspect(&gone).await;
    assert_eq!(
        before.unfinished(),
        Place::ALL,
        "消す前は全置き場所に残りがある"
    );
    let neighbour_before = counts(&env.stores.inspect(&neighbour).await);
    assert!(neighbour_before.len() >= Place::ALL.len() - 1);

    assert_eq!(env.delete(&gone).await.unwrap(), StatusCode::NO_CONTENT);
    assert_eq!(env.status(&gone).await, TenantStatus::Deleted);
    let after = env.stores.inspect(&gone).await;
    assert!(after.is_clean(), "{}", after.render());
    assert_eq!(after.total(), 0);
    assert!(
        after
            .retained
            .iter()
            .any(|(table, _, n)| *table == "audit_log" && *n > 0),
        "撤去の記録は残る"
    );
    assert_eq!(
        counts(&env.stores.inspect(&neighbour).await),
        neighbour_before,
        "隣のテナントは 1 件も変わらない"
    );

    // わざと 1 か所だけ残す。
    for place in Place::ALL {
        env.leave(*place, &gone).await;
        let report = env.stores.inspect(&gone).await;
        assert_eq!(report.unfinished(), vec![*place], "{}", report.render());
        assert!(report.total() >= 1);
        // 撤去済みでも、同じ要求で片付く。
        assert_eq!(env.delete(&gone).await.unwrap(), StatusCode::NO_CONTENT);
        assert!(env.stores.inspect(&gone).await.is_clean(), "{place:?}");
    }
    assert_eq!(
        counts(&env.stores.inspect(&neighbour).await),
        neighbour_before
    );
    env.close().await;
}

/// Langfuse に届かなければ何も消さずに断り、途中で失敗しても完了にしない。直した後の再実行で完了する。
#[tokio::test]
async fn deletion_does_not_complete_while_langfuse_is_unreachable() {
    let Some(mut env) = env().await else { return };
    let tenant = env.tenant(format!("er{}", Uuid::new_v4().simple())).await;
    env.leave(Place::LlmTraces, &tenant).await;
    env.leave(Place::Database, &tenant).await;
    let message = |r: Result<StatusCode, ApiError>| match r {
        Err(ApiError::RetryLaterJson { body, .. }) => body,
        other => panic!("{other:?}"),
    };

    // 止まっている: 始めない。
    env.langfuse_up.store(false, Ordering::SeqCst);
    let body = message(env.delete(&tenant).await);
    assert_eq!(body["code"], "tenant_erasure_unavailable");
    assert_eq!(env.status(&tenant).await, TenantStatus::Active);
    let report = env.stores.inspect(&tenant).await;
    assert_eq!(report.unfinished(), vec![Place::Database, Place::LlmTraces]);
    assert!(
        report.render().contains("Langfuse: 調べられませんでした"),
        "{}",
        report.render()
    );
    env.langfuse_up.store(true, Ordering::SeqCst);

    // 接続先の設定が無い: 何を設定すればよいかを返す。
    let configured = Arc::clone(&env.state.config);
    let mut config = (*configured).clone();
    config.llm.langfuse.as_mut().unwrap().database_url = None;
    env.state.config = Arc::new(config);
    let body = message(env.delete(&tenant).await);
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("SHIKI__LLM__LANGFUSE__DATABASE_URL"),
        "{body}"
    );
    env.state.config = configured;

    // 始まった後に消せなくなった: 完了にせず deleting のまま残る。
    env.langfuse
        .execute(
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'refused'; END $$; \
             CREATE TRIGGER refuse BEFORE DELETE ON traces FOR EACH ROW EXECUTE FUNCTION refuse()",
        )
        .await
        .unwrap();
    assert!(env.delete(&tenant).await.is_err());
    assert_eq!(env.status(&tenant).await, TenantStatus::Deleting);
    env.langfuse
        .execute("DROP TRIGGER refuse ON traces")
        .await
        .unwrap();

    // 直した後の再実行で完了する。
    assert_eq!(env.delete(&tenant).await.unwrap(), StatusCode::NO_CONTENT);
    assert_eq!(env.status(&tenant).await, TenantStatus::Deleted);
    assert!(env.stores.inspect(&tenant).await.is_clean());

    // Langfuse を使っていない構成では、対象なしで完了する。
    let plain = env.tenant(format!("er{}", Uuid::new_v4().simple())).await;
    let mut config = (*env.state.config).clone();
    config.llm.langfuse = None;
    env.state.config = Arc::new(config);
    assert_eq!(env.delete(&plain).await.unwrap(), StatusCode::NO_CONTENT);
    env.close().await;
}

/// 消す処理が成功を返しても残りがあれば完了にせず、どこに残ったかを返す。直した後の再実行で完了する。
#[tokio::test]
async fn residue_after_the_second_pass_keeps_the_tenant_deleting() {
    let Some(env) = env().await else { return };
    let tenant = env.tenant(format!("er{}", Uuid::new_v4().simple())).await;
    env.leave(Place::LlmTraces, &tenant).await;
    // 削除を黙って読み飛ばす（エラーにはならず、行だけが残る）。
    env.langfuse
        .execute(
            "CREATE FUNCTION skip() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RETURN NULL; END $$; \
             CREATE TRIGGER skip BEFORE DELETE ON traces FOR EACH ROW EXECUTE FUNCTION skip()",
        )
        .await
        .unwrap();
    match env.delete(&tenant).await {
        Err(ApiError::RetryLaterJson { body, .. }) => {
            assert_eq!(body["code"], "tenant_erasure_incomplete");
            assert_eq!(body["places"], json!(["Langfuse"]));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(env.status(&tenant).await, TenantStatus::Deleting);

    env.langfuse
        .execute("DROP TRIGGER skip ON traces")
        .await
        .unwrap();
    assert_eq!(env.delete(&tenant).await.unwrap(), StatusCode::NO_CONTENT);
    assert_eq!(env.status(&tenant).await, TenantStatus::Deleted);
    env.close().await;
}

/// 撤去したテナントの LLM の記録は、後から終わった生成の分も Langfuse へ送らない。
#[tokio::test]
async fn traces_of_an_erased_tenant_are_not_sent() {
    let Some(env) = env().await else { return };
    let tenant = env.tenant(format!("er{}", Uuid::new_v4().simple())).await;
    let ctx = context(&tenant);
    let cfg = env.state.config.llm.langfuse.as_ref().unwrap();
    let gateway = llm_gateway::LlmGateway::build(
        env.pool.clone(),
        reqwest::Client::new(),
        llm_gateway::GatewayConfig {
            provider: llm_gateway::ProviderConfig {
                kind: llm_gateway::ProviderKind::Stub,
                ..Default::default()
            },
            langfuse: Some(llm_gateway::LangfuseConfig {
                base_url: cfg.base_url.clone(),
                public_key: cfg.public_key.clone(),
                secret_key: cfg.secret_key.clone(),
            }),
            ..Default::default()
        },
    )
    .unwrap();
    gateway.set_trace_gate(Arc::new(api::tenant_erasure::FencedTraces::new(
        TenantFence::connect_lazy(env.pool.connect_options().as_ref().clone(), 1),
    )));
    let send = || gateway.annotate_trace(&ctx, "trace", "message", &[], &[("score", 1.0)]);

    send().await;
    assert_eq!(env.ingested.load(Ordering::SeqCst), 1, "撤去の前は送る");
    assert_eq!(env.delete(&tenant).await.unwrap(), StatusCode::NO_CONTENT);
    send().await;
    assert_eq!(env.ingested.load(Ordering::SeqCst), 1, "撤去の後は送らない");
    env.close().await;
}

/// 調べられない置き場所は「0 件」にせず、そこだけを理由つきで出す。
#[tokio::test]
async fn places_that_cannot_be_read_are_reported_as_unknown() {
    let Some(env) = env().await else { return };
    let tenant = env.tenant(format!("er{}", Uuid::new_v4().simple())).await;
    let mut config = (*env.state.config).clone();
    config.authz.store_name = "no-such-store".into();
    config.rag.index_data_dir = env.dir.join("missing").to_string_lossy().into_owned();
    config.auth.provisioner_client_secret = None;
    config.storage.s3 = None;
    std::fs::write(env.dir.join("chatgpt.json"), "{broken").unwrap();
    let report = Stores::from_config(Arc::new(config))
        .unwrap()
        .inspect(&tenant)
        .await;
    assert_eq!(
        report.unfinished(),
        vec![
            Place::IdentityProvider,
            Place::Objects,
            Place::SearchIndex,
            Place::PersonalCredential,
            Place::Permissions,
        ],
        "{}",
        report.render()
    );
    assert_eq!(report.total(), 0);
    assert!(!report.is_clean());
    env.close().await;
}
