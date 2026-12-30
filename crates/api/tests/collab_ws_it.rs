//! collab WebSocket の結合テスト（実 axum サーバ＋実 WS クライアント＋実 Postgres）。
//!
//! `STORAGE_TEST_DATABASE_URL` が設定されている時のみ実行し、未設定ならスキップする。
//! 受け入れ条件（Task 11P.1）を y-websocket 互換ワイヤの実接続で検証する:
//! - 2 クライアントの並行編集が収束する（オフライン→再接続含む）
//! - viewer は読めるが書けない
//! - 共有解除（relation 剥奪）で接続が切断される
//! - relation が無い主体は HTTP（存在秘匿の 404）で拒否される

// テストコード: pedantic/安全系 lint は本番コードのみ厳格化する方針のため許容する。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::pedantic,
    clippy::cognitive_complexity
)]

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use api::{
    build_router,
    config::*,
    session::{MemorySessionStore, SessionRecord, SessionStore},
    state::AppState,
};
use async_trait::async_trait;
use authz::{
    AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal, ReadTupleKey, Relation,
    Subject,
};
use futures::{SinkExt, StreamExt};
use sqlx::{postgres::PgPoolOptions, PgPool};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as TgMessage;
use uuid::Uuid;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{Doc, GetString, ReadTxn, Text, Transact, Update};

/// (subject, relation) の付与集合を実行中に増減できる authz モック（剥奪切断の検証用）。
struct RoleAuthz {
    grants: RwLock<HashSet<(String, Relation)>>,
    /// 次の 1 回の判定の応答を遅らせる（判定はすぐ行い、答えだけが遅れて届く）。
    slow_next: Mutex<Option<Duration>>,
}

impl RoleAuthz {
    fn new() -> Self {
        RoleAuthz {
            grants: RwLock::new(HashSet::new()),
            slow_next: Mutex::new(None),
        }
    }

    fn grant(&self, subject: &Subject, relation: Relation) {
        self.grants
            .write()
            .unwrap()
            .insert((subject.as_str().to_string(), relation));
    }

    fn revoke(&self, subject: &Subject, relation: Relation) {
        self.grants
            .write()
            .unwrap()
            .remove(&(subject.as_str().to_string(), relation));
    }

    fn revoke_all(&self, subject: &Subject) {
        self.grants
            .write()
            .unwrap()
            .retain(|(s, _)| s != subject.as_str());
    }
}

#[async_trait]
impl AuthzClient for RoleAuthz {
    async fn check(
        &self,
        subject: &Subject,
        relation: Relation,
        _object: &FgaObject,
        _consistency: Consistency,
    ) -> Result<bool, AuthzError> {
        let allowed = self
            .grants
            .read()
            .unwrap()
            .contains(&(subject.as_str().to_string(), relation));
        let wait = self.slow_next.lock().unwrap().take();
        if let Some(wait) = wait {
            tokio::time::sleep(wait).await;
        }
        Ok(allowed)
    }

    async fn write_tuple(
        &self,
        _subject: &Subject,
        _relation: Relation,
        _object: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }

    async fn delete_tuple(
        &self,
        _subject: &Subject,
        _relation: Relation,
        _object: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }

    async fn read_tuples(
        &self,
        _object: &FgaObject,
        _relation: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        Ok(vec![])
    }

    async fn list_objects(
        &self,
        _subject: &Subject,
        _relation: Relation,
        _object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }

    async fn delete_object_tuples(&self, _object: &FgaObject) -> Result<u32, AuthzError> {
        Ok(0)
    }

    async fn read_subject_objects(
        &self,
        _subject: &Subject,
        _object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
}

/// ストレージのバイト層スタブ（collab はメタデータしか読まない）。
struct FakeStore;

#[async_trait]
impl storage::object_store::ObjectStore for FakeStore {
    async fn ensure_bucket(&self) -> Result<(), storage::ObjectStoreError> {
        Ok(())
    }
    async fn presign_get_internal(
        &self,
        _key: &str,
        _ttl: Duration,
    ) -> Result<String, storage::ObjectStoreError> {
        Ok("http://fake/internal".into())
    }
    async fn presign_put(
        &self,
        _key: &str,
        _ttl: Duration,
        _content_length: i64,
    ) -> Result<String, storage::ObjectStoreError> {
        Ok("http://test/put".into())
    }
    async fn presign_get(
        &self,
        _key: &str,
        _ttl: Duration,
        _filename: Option<&str>,
        _content_type: Option<&str>,
    ) -> Result<String, storage::ObjectStoreError> {
        Ok("http://test/get".into())
    }
    async fn read_and_hash(&self, _key: &str) -> Result<(String, u64), storage::ObjectStoreError> {
        Err(storage::ObjectStoreError::NotFound("test".into()))
    }
    async fn put_object(
        &self,
        _key: &str,
        _bytes: Vec<u8>,
        _content_type: &str,
    ) -> Result<(), storage::ObjectStoreError> {
        Ok(())
    }
    async fn get_object(&self, _key: &str) -> Result<Vec<u8>, storage::ObjectStoreError> {
        Err(storage::ObjectStoreError::NotFound("test".into()))
    }
    async fn exists(&self, _key: &str) -> Result<bool, storage::ObjectStoreError> {
        Ok(false)
    }
    async fn copy(&self, _src: &str, _dst: &str) -> Result<(), storage::ObjectStoreError> {
        Ok(())
    }
    async fn delete(&self, _key: &str) -> Result<(), storage::ObjectStoreError> {
        Ok(())
    }
    async fn list_prefix(
        &self,
        _prefix: &str,
        _continuation: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), storage::ObjectStoreError> {
        Ok((vec![], None))
    }
    async fn delete_batch(&self, _keys: &[String]) -> Result<(), storage::ObjectStoreError> {
        Ok(())
    }
}

fn base_config(db_url: &str) -> AppConfig {
    AppConfig {
        bug_report: Default::default(),
        server: ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            cors_allowed_origins: vec![],
        },
        database: DatabaseConfig {
            url: db_url.into(),
            migrate_url: None,
            max_connections: 5,
        },
        auth: AuthConfig {
            directory_ldap_allowed_hosts: vec![],
            issuer: "http://localhost/realms/shiki".into(),
            internal_base_url: None,
            jwks_uri: None,
            audience: "shiki-api".into(),
            jwks_ttl_secs: 300,
            client_id: "shiki-web".into(),
            client_secret: None,
            redirect_uri: "http://localhost:3000/auth/callback".into(),
            post_logout_redirect_uri: "http://localhost:3000/".into(),
            scopes: "openid profile".into(),
            tenancy: Tenancy::Single,
            tenant_id: Some("default".into()),
            provisioner_client_id: None,
            provisioner_client_secret: None,
            admin_base_url: None,
        },
        authz: AuthzConfig {
            base_url: "http://localhost:8080".into(),
            store_name: "shiki".into(),
        },
        session: SessionConfig {
            redis_url: "redis://localhost:6379".into(),
            ttl_secs: 86400,
            secure: false,
            refresh_leeway_secs: 60,
        },
        telemetry: TelemetryConfig {
            otlp_endpoint: None,
            service_name: "test".into(),
            log_format: LogFormat::Json,
            trust_incoming_trace_context: false,
        },
        storage: StorageConfig {
            backend: ObjectStoreBackend::S3,
            s3: None,
            max_upload_size_bytes: 5 * 1024 * 1024 * 1024,
            upload_gc: api::config::UploadGcConfig::default(),
            audit_retention: api::config::AuditRetentionConfig::default(),
            version_storage: storage::blob_storage::VersionStorageOptions::default(),
        },
        vector: VectorConfig {
            backend: VectorStoreBackend::Qdrant,
        },
        rag: rag::RagConfig::default(),
        help: rag::help::HelpConfig::default(),
        llm: LlmConfig {
            backend: LlmBackend::Vllm,
            base_url: None,
            api_key: None,
            default_model: None,
            models: vec![],
            context_window_tokens: None,
            langfuse: None,
            user_agent: None,
            session_header: None,
            ..Default::default()
        },
        chat: api::config::ChatConfig::default(),
        websearch: api::config::WebSearchConfig::default(),
        secrets: api::config::SecretsConfig::default(),
        data: api::config::DataConfig::default(),
        workflow: api::workflow_runtime::WorkflowConfig::default(),
        gateway: api::config::GatewayConfig::default(),
        tabular: api::config::TabularConfig::default(),
        office: api::config::OfficeConfig::default(),
        insights: api::insights::InsightsConfig::default(),
        membership_reconcile: api::membership_reconcile::MembershipReconcileConfig::default(),
        egress: Default::default(),
        map: api::config::MapConfig::default(),
    }
}

fn principal(id: &str) -> Principal {
    Principal {
        kind: authz::PrincipalKind::User,
        id: id.into(),
        email: None,
        groups: vec!["/acme".into()],
        roles: vec![],
        tenant_id: None,
    }
}

/// テスト全体の足場（サーバ・authz モック・セッション・播種済みノード）。
struct Harness {
    addr: SocketAddr,
    authz: Arc<RoleAuthz>,
    pool: PgPool,
    node_id: Uuid,
    hub: Arc<collab::CollabHub>,
    storage: Arc<storage::StorageService>,
}

fn context(id: &str) -> authz::AuthContext {
    authz::AuthContext::new(
        principal(id),
        "acme".into(),
        authz::TenantId::parse("default").unwrap(),
    )
}

async fn node_of(h: &Harness) -> storage::Node {
    h.storage
        .get_metadata(&context("alice"), h.node_id, None)
        .await
        .unwrap()
}

/// subject 文字列（`user:<tenant>|<id>` 形式）を AuthContext と同じ経路で作る。
fn subject_of(id: &str) -> Subject {
    let ctx = authz::AuthContext::new(
        principal(id),
        "acme".into(),
        authz::TenantId::parse("default").unwrap(),
    );
    ctx.subject()
}

async fn seed_session(sessions: &MemorySessionStore, sid: &str, user_id: &str) {
    let record = SessionRecord {
        principal: principal(user_id),
        tenant_id: "default".into(),
        access_token: "access".into(),
        refresh_token: None,
        id_token: None,
        access_expires_at: chrono::Utc::now().timestamp() + 3600,
        csrf_token: "csrf".into(),
        keycloak_sid: None,
    };
    sessions
        .put("default", sid, &record, Duration::from_secs(3600))
        .await
        .unwrap();
}

async fn seed_file_node(pool: &PgPool) -> Uuid {
    let sha = format!("{:0>64}", hex::encode(Uuid::new_v4().as_bytes()));
    sqlx::query(
        "INSERT INTO blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount)
         VALUES ('default', 'acme', $1, 1, 'text/markdown', $2, 1)",
    )
    .bind(&sha)
    .bind(format!("default/acme/{sha}"))
    .execute(pool)
    .await
    .unwrap();
    let node_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO node (id, org, tenant_id, kind, name, blob_sha256, size_bytes, content_type, created_by, updated_by)
         VALUES ($1, 'acme', 'default', 'file', $1::text || '-doc.bin', $2, 1, 'application/octet-stream', 'tester', 'tester')",
    )
    .bind(node_id)
    .bind(&sha)
    .execute(pool)
    .await
    .unwrap();
    node_id
}

async fn setup() -> Option<Harness> {
    // 剥奪切断を短時間で検証するため再チェック間隔を 200ms に縮める。
    setup_with(Duration::from_millis(200)).await
}

async fn setup_with(recheck: Duration) -> Option<Harness> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();

    let authz_mock = Arc::new(RoleAuthz::new());
    let authz_dyn: Arc<dyn AuthzClient> = Arc::clone(&authz_mock) as Arc<dyn AuthzClient>;
    let sessions = Arc::new(MemorySessionStore::default());
    seed_session(&sessions, "sid-alice", "alice").await;
    seed_session(&sessions, "sid-bob", "bob").await;
    seed_session(&sessions, "sid-charlie", "charlie").await;

    let config = base_config(&db_url);
    let storage_svc = Arc::new(storage::StorageService::new(
        pool.clone(),
        Arc::new(FakeStore),
        Arc::clone(&authz_dyn),
        Duration::from_secs(120),
        Duration::from_secs(900),
        1024,
    ));
    let directory = Arc::new(storage::DirectoryStore::new(pool.clone()));
    let tenants = Arc::new(storage::TenantStore::new(pool.clone()));
    let rag_admin = Arc::new(rag::RagAdmin::new(pool.clone(), None, None));
    let artifacts = Arc::new(artifact::ArtifactStore::new(
        pool.clone(),
        Arc::clone(&authz_dyn),
    ));
    let workflows = Arc::new(workflow_engine::WorkflowStore::new(Arc::clone(&artifacts)));
    let ui_actions = Arc::new(gui::ActionDispatcher::new(
        storage::audit::AuditRecorder::new(pool.clone()),
    ));
    let skills = Arc::new(gui::SkillStore::new(Arc::clone(&artifacts)));
    let mini_apps = Arc::new(gui::MiniAppStore::new(Arc::clone(&artifacts), pool.clone()));
    let data_store = Arc::new(data::DataStore::new(
        pool.clone(),
        Arc::clone(&authz_dyn),
        Arc::new(api::data_refs::ApiRefResolver {
            directory: Arc::clone(&directory),
            storage: Arc::clone(&storage_svc),
        }),
    ));
    let data_views = Arc::new(data::DataViewStore::new(
        Arc::clone(&artifacts),
        (*data_store).clone(),
    ));
    let fsms = Arc::new(data::FsmStore::new(
        Arc::clone(&artifacts),
        (*data_store).clone(),
    ));
    let mini_app_code = Arc::new(app_platform::MiniAppCodeStore::new(
        Arc::clone(&artifacts),
        app_platform::Registry::new(pool.clone()),
    ));
    let workflow_registration = Arc::new(workflow_engine::RegistrationService::new(
        pool.clone(),
        workflow_engine::DelegationStore::new(pool.clone(), Arc::clone(&authz_dyn)),
    ));
    let audit_rec = Arc::new(storage::audit::AuditRecorder::new(pool.clone()));
    let workflow_summaries = Arc::new(workflow_engine::WorkflowSummaryStore::new(pool.clone()));
    let workflow_layout = Arc::new(workflow_engine::EditorLayoutStore::new(pool.clone()));
    let workflow_approvals = Arc::new(workflow_engine::ApprovalStore::new(pool.clone()));
    let collab_hub = Arc::new(
        collab::CollabHub::new(
            pool.clone(),
            Arc::clone(&authz_dyn),
            Arc::clone(&storage_svc),
        )
        .with_recheck_interval(recheck),
    );
    let jwks = Arc::new(api::middleware::JwksCache::new(
        reqwest::Client::new(),
        config.auth.effective_jwks_uri(),
        Duration::from_secs(300),
    ));
    let installs = Arc::new(app_platform::InstallService::new(
        pool.clone(),
        app_platform::Registry::new(pool.clone()),
        Arc::clone(&mini_app_code),
        Arc::clone(&data_store),
        Arc::clone(&authz_dyn),
        None,
        vec![],
    ));
    let skill_installs = Arc::new(app_platform::SkillInstallService::new(
        pool.clone(),
        app_platform::Registry::new(pool.clone()),
        app_platform::TrustedKeyStore::new(pool.clone()),
        Arc::clone(&artifacts),
        Arc::clone(&authz_dyn),
    ));
    let bundles = Arc::new(app_platform::BundleStore::new(
        Arc::new(FakeStore),
        Arc::clone(&authz_dyn),
        storage::audit::AuditRecorder::new(pool.clone()),
    ));
    let app_usage = Arc::new(app_platform::AppUsageStore::new(
        pool.clone(),
        Arc::clone(&authz_dyn),
    ));
    let tabular_svc = std::sync::Arc::new(tabular::TabularService::new(
        std::sync::Arc::clone(&storage_svc),
        tabular::RunnerConfig::new("shiki-tabular-runner", std::time::Duration::from_secs(5)),
        tabular::Quotas::default(),
    ));
    let state = AppState {
        bug_report: None,
        config: Arc::new(config),
        insights: std::sync::Arc::new(api::insights::InsightsService::new(pool.clone())),
        db: api::state::ReadinessProbe::new(pool.clone()),
        authz: authz_dyn,
        jwks,
        sessions,
        http: reqwest::Client::new(),
        storage: Arc::clone(&storage_svc),
        collab: Arc::clone(&collab_hub),
        tabular: tabular_svc,
        artifacts,
        data: data_store,
        data_views,
        fsms,
        mini_app_code,
        installs,
        skill_installs,
        bundles,
        app_usage,
        ui_actions,
        skills,
        mini_apps,
        secrets: None,
        workflows,
        workflow_launcher: None,
        workflow_registration,
        workflow_summaries,
        workflow_layout,
        workflow_approvals,
        webhooks: None,
        audit: audit_rec,
        workflow_runs: None,
        directory,
        tenants,
        search: None,
        chat: None,
        llm: None,
        rag_admin,
        office: None,
        egress_proxy: None,
        docx_composer: std::sync::Arc::new(office::DocxComposer::new(
            reqwest::Client::new(),
            "http://127.0.0.1:1",
        )),
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });

    let node_id = seed_file_node(&pool).await;
    Some(Harness {
        addr,
        authz: authz_mock,
        pool,
        node_id,
        hub: collab_hub,
        storage: storage_svc,
    })
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// セッション Cookie 付きで WS 接続する。
async fn connect_ws(
    harness: &Harness,
    sid: &str,
) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
    let url = format!("ws://{}/collab/docs/{}/ws", harness.addr, harness.node_id);
    let mut request = url.into_client_request()?;
    request.headers_mut().insert(
        "Cookie",
        format!("shiki_session={sid}.default").parse().unwrap(),
    );
    let (ws, _) = tokio_tungstenite::connect_async(request).await?;
    Ok(ws)
}

/// サーバの初期ハンドシェイク（SyncStep1）を 1 通受け取り、サーバ側セッションの
/// `doc.subscribe()` 完了を待つ。サーバは購読の**後**に SyncStep1 を送るため、これを
/// 受け取れた時点で以降の broadcast を取りこぼさない。connect 直後に編集を送ると相手
/// セッションの購読が間に合わず最初の update を落とす競合を防ぐ。
async fn await_server_ready(ws: &mut Ws) {
    let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("サーバ初期ハンドシェイク待ちタイムアウト")
        .expect("接続が閉じた")
        .expect("ws 受信エラー");
    assert!(
        matches!(msg, TgMessage::Binary(_)),
        "初期メッセージは binary（SyncStep1）"
    );
}

/// サーバへ yrs sync メッセージを送る。
async fn send_msg(ws: &mut Ws, msg: yrs::sync::Message) {
    ws.send(TgMessage::Binary(msg.encode_v1().into()))
        .await
        .unwrap();
}

/// 受信メッセージを doc に適用し続け、`pred` が真になったら true を返す（タイムアウトで false）。
async fn pump_until(ws: &mut Ws, doc: &Doc, pred: impl Fn(&Doc) -> bool) -> bool {
    if pred(doc) {
        return true;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let Ok(Some(Ok(msg))) = tokio::time::timeout(remaining, ws.next()).await else {
            return false;
        };
        if let TgMessage::Binary(bytes) = msg {
            apply_server_message(doc, &bytes);
            if pred(doc) {
                return true;
            }
        }
    }
}

/// サーバからの 1 メッセージをクライアント doc に適用する（sync step1 には応答しない
/// 簡易クライアント。テストは明示的に SyncStep1 を送って diff を取りに行く）。
fn apply_server_message(doc: &Doc, bytes: &[u8]) {
    let Ok(msg) = yrs::sync::Message::decode_v1(bytes) else {
        return;
    };
    if let yrs::sync::Message::Sync(
        yrs::sync::SyncMessage::SyncStep2(update) | yrs::sync::SyncMessage::Update(update),
    ) = msg
    {
        if let Ok(u) = Update::decode_v1(&update) {
            let _ = doc.transact_mut().apply_update(u);
        }
    }
}

/// クライアントの現在状態との差分をサーバへ要求する（sync step1）。
async fn request_sync(ws: &mut Ws, doc: &Doc) {
    let sv = doc.transact().state_vector();
    send_msg(
        ws,
        yrs::sync::Message::Sync(yrs::sync::SyncMessage::SyncStep1(sv)),
    )
    .await;
}

/// ローカル編集を行いサーバへ update を送る。
async fn edit_and_send(ws: &mut Ws, doc: &Doc, index: u32, chunk: &str) {
    let text = doc.get_or_insert_text("t");
    let before = doc.transact().state_vector();
    text.insert(&mut doc.transact_mut(), index, chunk);
    let update = doc.transact().encode_state_as_update_v1(&before);
    send_msg(
        ws,
        yrs::sync::Message::Sync(yrs::sync::SyncMessage::Update(update)),
    )
    .await;
}

fn text_of(doc: &Doc) -> String {
    let text = doc.get_or_insert_text("t");
    text.get_string(&doc.transact())
}

/// 受け入れ条件: 2 クライアントの並行編集が収束する（再接続の全量同期含む）。
#[tokio::test]
async fn two_clients_converge_and_reconnect_syncs() {
    let Some(h) = setup().await else { return };
    let alice = subject_of("alice");
    h.authz.grant(&alice, Relation::Editor);
    h.authz.grant(&alice, Relation::Viewer);

    let mut ws1 = connect_ws(&h, "sid-alice").await.unwrap();
    let mut ws2 = connect_ws(&h, "sid-alice").await.unwrap();
    // 双方のサーバセッションが購読を確立するまで待つ（初回 update の取りこぼし防止）。
    await_server_ready(&mut ws1).await;
    await_server_ready(&mut ws2).await;
    let doc1 = Doc::new();
    let doc2 = Doc::new();

    edit_and_send(&mut ws1, &doc1, 0, "hello ").await;
    edit_and_send(&mut ws2, &doc2, 0, "world").await;

    // 互いの編集がブロードキャストで届き、両者が同一文書に収束する。
    let ok1 = pump_until(&mut ws1, &doc1, |d| {
        let t = text_of(d);
        t.contains("hello") && t.contains("world")
    })
    .await;
    let ok2 = pump_until(&mut ws2, &doc2, |d| {
        let t = text_of(d);
        t.contains("hello") && t.contains("world")
    })
    .await;
    assert!(ok1 && ok2, "両クライアントに全編集が届くこと");
    assert_eq!(text_of(&doc1), text_of(&doc2), "収束すること");

    // 再接続（オフライン復帰相当）: まっさらなクライアントが step1 で全量を取得する。
    let expected = text_of(&doc1);
    let mut ws3 = connect_ws(&h, "sid-alice").await.unwrap();
    let doc3 = Doc::new();
    request_sync(&mut ws3, &doc3).await;
    let ok3 = pump_until(&mut ws3, &doc3, |d| text_of(d) == expected).await;
    assert!(ok3, "再接続クライアントが全量同期で収束すること");
}

/// 受け入れ条件: viewer は読めるが書けない。
#[tokio::test]
async fn viewer_reads_but_cannot_write() {
    let Some(h) = setup().await else { return };
    let alice = subject_of("alice");
    let bob = subject_of("bob");
    h.authz.grant(&alice, Relation::Editor);
    h.authz.grant(&alice, Relation::Viewer);
    h.authz.grant(&bob, Relation::Viewer);

    // alice が編集し、bob（viewer）は読み取れる。
    let mut ws_alice = connect_ws(&h, "sid-alice").await.unwrap();
    let doc_alice = Doc::new();
    edit_and_send(&mut ws_alice, &doc_alice, 0, "readable").await;

    let mut ws_bob = connect_ws(&h, "sid-bob").await.unwrap();
    let doc_bob = Doc::new();
    request_sync(&mut ws_bob, &doc_bob).await;
    let ok = pump_until(&mut ws_bob, &doc_bob, |d| text_of(d).contains("readable")).await;
    assert!(ok, "viewer が読めること");

    // bob が書き込みを試みる → サーバは適用しない。
    edit_and_send(&mut ws_bob, &doc_bob, 0, "EVIL").await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    // まっさらな alice セッションで全量を取り直し、EVIL が入っていないことを確認。
    let mut ws_check = connect_ws(&h, "sid-alice").await.unwrap();
    let doc_check = Doc::new();
    request_sync(&mut ws_check, &doc_check).await;
    let ok = pump_until(&mut ws_check, &doc_check, |d| {
        text_of(d).contains("readable")
    })
    .await;
    assert!(ok, "全量同期が返ること");
    assert!(
        !text_of(&doc_check).contains("EVIL"),
        "viewer の書込がサーバ状態へ反映されていないこと"
    );
}

/// 受け入れ条件: 共有解除で接続が切断される（定期再チェック・fail-closed）。
#[tokio::test]
async fn revocation_disconnects_session() {
    let Some(h) = setup().await else { return };
    let alice = subject_of("alice");
    h.authz.grant(&alice, Relation::Editor);
    h.authz.grant(&alice, Relation::Viewer);

    let mut ws = connect_ws(&h, "sid-alice").await.unwrap();
    let doc = Doc::new();
    edit_and_send(&mut ws, &doc, 0, "before revoke").await;

    // 剥奪 → 再チェック（200ms 間隔）で Close が届き、ストリームが終端すること。
    h.authz.revoke_all(&alice);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut closed = false;
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, ws.next()).await {
            Ok(Some(Ok(TgMessage::Close(_)))) | Ok(Some(Err(_))) | Ok(None) => {
                closed = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Err(_) => break,
        }
    }
    assert!(closed, "剥奪後にサーバから切断されること");
}

/// 閲覧に下げた直後の更新は、定期再チェックを待たずに捨てる（保存も配信もしない）。読み取りは続く。
#[tokio::test]
async fn demoted_session_cannot_save_before_the_periodic_recheck() {
    let Some(h) = setup_with(Duration::from_hours(1)).await else {
        return;
    };
    let (alice, bob) = (subject_of("alice"), subject_of("bob"));
    for who in [&alice, &bob] {
        h.authz.grant(who, Relation::Editor);
        h.authz.grant(who, Relation::Viewer);
    }
    let mut ws_alice = connect_ws(&h, "sid-alice").await.unwrap();
    let mut ws_bob = connect_ws(&h, "sid-bob").await.unwrap();
    await_server_ready(&mut ws_alice).await;
    await_server_ready(&mut ws_bob).await;
    let (doc_alice, doc_bob) = (Doc::new(), Doc::new());
    edit_and_send(&mut ws_bob, &doc_bob, 0, "allowed").await;
    assert!(
        pump_until(&mut ws_alice, &doc_alice, |d| text_of(d) == "allowed").await,
        "下げる前の編集は届くこと"
    );

    h.authz.revoke(&bob, Relation::Editor);
    edit_and_send(&mut ws_bob, &doc_bob, 0, "EVIL").await;
    // 同じ接続の応答を待つ（サーバは 1 接続のメッセージを順に処理するので、上の更新は処理済みになる）。
    let doc_probe = Doc::new();
    request_sync(&mut ws_bob, &doc_probe).await;
    assert!(
        pump_until(&mut ws_bob, &doc_probe, |d| text_of(d).contains("allowed")).await,
        "閲覧として読めること"
    );
    assert_eq!(text_of(&doc_probe), "allowed", "サーバの内容に入らないこと");
    let saved: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT payload FROM collab_update WHERE node_id = $1")
            .bind(h.node_id)
            .fetch_all(&h.pool)
            .await
            .unwrap();
    assert_eq!(saved.len(), 1, "下げた後の更新は保存されないこと");

    // 閲覧の接続は生きていて、ほかの人の編集が届く。alice には EVIL が配信されていない。
    edit_and_send(&mut ws_alice, &doc_alice, 0, "next ").await;
    assert!(
        pump_until(&mut ws_bob, &doc_probe, |d| text_of(d) == "next allowed").await,
        "閲覧の相手への配信は続くこと"
    );
    assert_eq!(text_of(&doc_alice), "next allowed");
}

/// 共有を外した相手には、定期再チェックを待たずに配信を止めて切断する。
#[tokio::test]
async fn revoked_session_stops_receiving_before_the_periodic_recheck() {
    let Some(h) = setup_with(Duration::from_hours(1)).await else {
        return;
    };
    let (alice, bob) = (subject_of("alice"), subject_of("bob"));
    h.authz.grant(&alice, Relation::Editor);
    h.authz.grant(&alice, Relation::Viewer);
    h.authz.grant(&bob, Relation::Viewer);
    let mut ws_alice = connect_ws(&h, "sid-alice").await.unwrap();
    let mut ws_bob = connect_ws(&h, "sid-bob").await.unwrap();
    await_server_ready(&mut ws_alice).await;
    await_server_ready(&mut ws_bob).await;

    h.authz.revoke_all(&bob);
    // 確認を使い回してよい時間（1 秒）を過ぎてから編集する。
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let doc_alice = Doc::new();
    edit_and_send(&mut ws_alice, &doc_alice, 0, "secret").await;

    let doc_bob = Doc::new();
    let mut code = None;
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_secs(5), ws_bob.next()).await
    {
        match msg {
            TgMessage::Binary(bytes) => apply_server_message(&doc_bob, &bytes),
            TgMessage::Close(frame) => {
                code = frame.map(|f| u16::from(f.code));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(code, Some(4403), "切断されること");
    assert_eq!(text_of(&doc_bob), "", "外した後の内容は届かないこと");
}

/// 接続が閉じるまでに届いた本文と、閉じたときの番号。
async fn drain(ws: &mut Ws) -> (String, usize, Option<u16>) {
    let (doc, mut frames) = (Doc::new(), 0);
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_secs(8), ws.next()).await {
        match msg {
            TgMessage::Binary(bytes) => {
                frames += 1;
                apply_server_message(&doc, &bytes);
            }
            TgMessage::Close(frame) => {
                return (text_of(&doc), frames, frame.map(|f| u16::from(f.code)))
            }
            _ => {}
        }
    }
    (text_of(&doc), frames, None)
}

/// 権限の応答が遅れ、届いたときにはもう古ければ、それでは配信しない。
#[tokio::test]
async fn late_permission_answer_is_not_used() {
    let Some(h) = setup_with(Duration::from_hours(1)).await else {
        return;
    };
    let (alice, bob) = (subject_of("alice"), subject_of("bob"));
    for relation in [Relation::Editor, Relation::Viewer] {
        h.authz.grant(&alice, relation);
        h.authz.grant(&bob, relation);
    }
    let mut ws_bob = connect_ws(&h, "sid-bob").await.unwrap();
    await_server_ready(&mut ws_bob).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;

    // bob への配信の前の確認が「編集できる」と答えかけたところで、共有が外れる。
    let doc = h
        .hub
        .join(&context("alice"), &node_of(&h).await)
        .await
        .unwrap();
    *h.authz.slow_next.lock().unwrap() = Some(Duration::from_millis(1500));
    let source = Doc::new();
    let text = source.get_or_insert_text("t");
    text.insert(&mut source.transact_mut(), 0, "secret");
    let update = source
        .transact()
        .encode_state_as_update_v1(&yrs::StateVector::default());
    doc.broadcast(
        0,
        yrs::sync::Message::Sync(yrs::sync::SyncMessage::Update(update)).encode_v1(),
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        h.authz.slow_next.lock().unwrap().is_none(),
        "確認が始まっていること"
    );
    h.authz.revoke_all(&bob);
    let (text, _, code) = drain(&mut ws_bob).await;
    assert_eq!((text.as_str(), code), ("", Some(4403)));
    h.hub.leave(&doc).await;
}

/// 文書のロードを待つ間に共有が外れたら、最初のフレームも送らない。AI の読み取りも同じ。
#[tokio::test]
async fn permission_is_confirmed_after_loading() {
    let Some(h) = setup_with(Duration::from_hours(1)).await else {
        return;
    };
    let bob = subject_of("bob");
    h.authz.grant(&bob, Relation::Viewer);
    h.authz.grant(&subject_of("alice"), Relation::Viewer);
    sqlx::query("UPDATE node SET name = id::text || '.md' WHERE id = $1")
        .bind(h.node_id)
        .execute(&h.pool)
        .await
        .unwrap();
    let node = node_of(&h).await;
    sqlx::query(
        "INSERT INTO collab_doc (node_id, org, tenant_id, saved_node_version) \
         VALUES ($1, 'acme', 'default', $2)",
    )
    .bind(h.node_id)
    .bind(node.version)
    .execute(&h.pool)
    .await
    .unwrap();
    // 文書の行を未確定のまま消して、ロード（行の確保）を待たせる。巻き戻すと続きが動く。
    let block = || async {
        let mut tx = h.pool.begin().await.unwrap();
        sqlx::query("DELETE FROM collab_doc WHERE node_id = $1")
            .bind(h.node_id)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    };

    let tx = block().await;
    let mut ws = connect_ws(&h, "sid-bob").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    h.authz.revoke_all(&bob);
    tx.rollback().await.unwrap();
    let (_, frames, code) = drain(&mut ws).await;
    assert_eq!((frames, code), (0, Some(4403)));

    // 前の接続が離れて、文書がアンロードされるのを待つ。
    tokio::time::sleep(Duration::from_millis(300)).await;
    h.authz.grant(&bob, Relation::Viewer);
    let ctx = context("bob");
    assert!(
        h.hub.read_note_markdown(&ctx, &node).await.is_ok(),
        "外れなければ読めること"
    );
    let tx = block().await;
    let (read, ()) = tokio::join!(h.hub.read_note_markdown(&ctx, &node), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        h.authz.revoke_all(&bob);
        tx.rollback().await.unwrap();
    });
    assert!(
        matches!(read, Err(collab::CollabError::Forbidden(_))),
        "{read:?}"
    );
}

/// relation が無い主体は WS ハンドシェイク前に HTTP で拒否される。
///
/// StorageService の読取認可は存在秘匿のため 404 を返す（`require_read` の設計・
/// 権限が無いことと存在しないことを区別させない）。403 ではなく 404 が正。
#[tokio::test]
async fn no_relation_is_rejected_before_upgrade() {
    let Some(h) = setup().await else { return };
    let err = connect_ws(&h, "sid-charlie").await;
    match err {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            assert_eq!(resp.status(), 404, "存在秘匿の 404 で拒否されること");
        }
        other => panic!("HTTP 404 拒否を期待したが {other:?}"),
    }
    // 存在しないノードは 404（editor 持ちでも実在チェックが先）。
    let alice = subject_of("alice");
    h.authz.grant(&alice, Relation::Editor);
    h.authz.grant(&alice, Relation::Viewer);
    let url = format!("ws://{}/collab/docs/{}/ws", h.addr, Uuid::new_v4());
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Cookie", "shiki_session=sid-alice.default".parse().unwrap());
    match tokio_tungstenite::connect_async(request).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            assert_eq!(resp.status(), 404, "実在しないノードは 404");
        }
        other => panic!("HTTP 404 拒否を期待したが {other:?}"),
    }
    let _ = &h.pool;
}
