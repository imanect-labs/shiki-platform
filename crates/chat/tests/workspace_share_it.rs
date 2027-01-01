//! 会話を共有した相手の、作業フォルダの権限の結合テスト（本物の Postgres・OpenFGA・S3 互換ストレージ）。
//!
//! 権限はタプルの有無ではなく、**相手としてフォルダを見られるか・書けるか**（OpenFGA の判定と StorageService）で確かめる。
//! OpenFGA の失敗は、本物のクライアントを包んだ [`Faulty`] で起こす。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

mod isolated_db;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::{ToolError, WorkspaceStore};
use async_trait::async_trait;
use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::workspace::LazyWorkspace;
use chat::{
    ChatError, ChatStore, ChatWorker, StreamEventKind, ThreadRole, ThreadShare, WorkerConfig,
    WorkspaceAccess,
};
use futures::stream::StreamExt;
use llm_gateway::{
    GatewayConfig, LlmGateway, ModelCatalog, ModelEntry, ProviderConfig, ProviderKind,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::model::{ShareRole, ShareTarget};
use storage::{object_store::S3Config, ObjectStore, S3ObjectStore, StorageError, StorageService};
use uuid::Uuid;

/// 指定したタプルの操作を失敗させる OpenFGA（ほかは本物に渡す）。
struct Faulty {
    inner: OpenFgaClient,
    /// 失敗させる操作（"write" / "delete", relation, オブジェクトの型の接頭辞）。
    fail: Mutex<Option<(&'static str, Relation, &'static str)>>,
    /// 会話のタプルの**次の 1 回の**読み取りを、読んだ後で止める。
    slow_next_read: AtomicBool,
    /// キャッシュの古い答えを返す OpenFGA のまね。最新の状態を求めない判定には、いつも「許可」と答える。
    stale_cache: AtomicBool,
}

impl Faulty {
    fn fail(&self, op: &'static str, relation: Relation, object: &'static str) {
        *self.fail.lock().unwrap() = Some((op, relation, object));
    }
    fn heal(&self) {
        *self.fail.lock().unwrap() = None;
    }
    fn check_fault(&self, op: &str, r: Relation, o: &FgaObject) -> Result<(), AuthzError> {
        match *self.fail.lock().unwrap() {
            Some((f, rel, obj)) if f == op && rel == r && o.as_str().starts_with(obj) => {
                Err(AuthzError::Unexpected {
                    status: 503,
                    body: "一時的な障害".into(),
                })
            }
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl AuthzClient for Faulty {
    async fn check(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
        c: Consistency,
    ) -> Result<bool, AuthzError> {
        if c == Consistency::MinimizeLatency && self.stale_cache.load(Ordering::SeqCst) {
            return Ok(true);
        }
        self.inner.check(s, r, o, c).await
    }
    async fn write_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.check_fault("write", r, o)?;
        self.inner.write_tuple(s, r, o).await
    }
    async fn delete_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.check_fault("delete", r, o)?;
        self.inner.delete_tuple(s, r, o).await
    }
    async fn read_tuples(
        &self,
        o: &FgaObject,
        r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        let tuples = self.inner.read_tuples(o, r).await;
        if o.as_str().starts_with("thread:") && self.slow_next_read.swap(false, Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        tuples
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
    authz: Arc<Faulty>,
    store: ChatStore,
    storage: Arc<StorageService>,
    tenant: String,
}

impl Env {
    async fn new() -> Option<Env> {
        let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
            eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
            return None;
        };
        Self::on(&db_url).await
    }

    async fn on(db_url: &str) -> Option<Env> {
        let Ok(fga_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
            eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
            return None;
        };
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(db_url)
            .await
            .expect("Postgres へ接続できること");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("マイグレーション適用");
        let model: serde_json::Value =
            serde_json::from_str(include_str!("../../authz/model/authorization-model.json"))
                .unwrap();
        let inner = OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url: fga_url,
                store_name: "shiki-chat-workspace-share-it".into(),
            },
            &model,
        )
        .await
        .expect("OpenFGA へ接続できること");
        let authz = Arc::new(Faulty {
            inner,
            fail: Mutex::new(None),
            slow_next_read: AtomicBool::new(false),
            stale_cache: AtomicBool::new(false),
        });
        let endpoint = shiki_testenv::var("STORAGE_TEST_S3_ENDPOINT")
            .unwrap_or_else(|_| "http://localhost:9000".into());
        let s3: Arc<dyn ObjectStore> = Arc::new(S3ObjectStore::new(&S3Config {
            internal_endpoint: endpoint.clone(),
            public_endpoint: endpoint,
            bucket: "shiki-it-blobs".into(),
            access_key: std::env::var("STORAGE_TEST_S3_ACCESS_KEY")
                .unwrap_or_else(|_| "minioadmin".into()),
            secret_key: std::env::var("STORAGE_TEST_S3_SECRET_KEY")
                .unwrap_or_else(|_| "minioadmin".into()),
            region: "us-east-1".into(),
            presign_get_ttl_secs: 300,
            presign_put_ttl_secs: 900,
            cors_allowed_origins: vec![],
        }));
        s3.ensure_bucket().await.expect("バケット準備");
        let storage = Arc::new(StorageService::new(
            pool.clone(),
            s3,
            authz.clone(),
            Duration::from_mins(5),
            Duration::from_mins(15),
            5 * 1024 * 1024 * 1024,
        ));
        let store = ChatStore::connect(pool.clone(), authz.clone(), None)
            .await
            .unwrap();
        let env = Env {
            pool,
            authz,
            store,
            storage,
            tenant: format!("t-{}", Uuid::new_v4()),
        };
        for user in ["alice", "bob", "carol"] {
            let c = env.ctx(user);
            env.authz
                .write_tuple(&c.subject(), Relation::Member, &c.ns().organization("acme"))
                .await
                .unwrap();
        }
        Some(env)
    }

    fn ctx(&self, user: &str) -> AuthContext {
        AuthContext::new(
            Principal {
                kind: authz::PrincipalKind::User,
                id: user.into(),
                email: None,
                groups: vec![],
                roles: vec![],
                tenant_id: Some(self.tenant.clone()),
            },
            "acme".into(),
            authz::TenantId::parse(&self.tenant).unwrap(),
        )
    }

    /// alice の会話。
    async fn thread(&self) -> Uuid {
        self.store
            .create_thread(&self.ctx("alice"), "会話", true, None, None)
            .await
            .unwrap()
            .id
    }

    /// alice の既存フォルダを作業フォルダに選んだ会話。
    async fn thread_with(&self, folder: Uuid) -> Uuid {
        let thread = self.thread().await;
        self.store
            .set_thread_workspace(thread, &self.tenant, Some(folder), None)
            .await
            .unwrap();
        thread
    }

    async fn folder(&self) -> Uuid {
        self.storage
            .create_folder(
                &self.ctx("alice"),
                None,
                &format!("資料 {}", Uuid::new_v4()),
                None,
            )
            .await
            .unwrap()
            .id
    }

    async fn share(&self, thread: Uuid, user: &str, role: ThreadRole, access: WorkspaceAccess) {
        self.try_share(thread, user, role, Some(access))
            .await
            .unwrap();
    }

    async fn try_share(
        &self,
        thread: Uuid,
        id: &str,
        role: ThreadRole,
        access: Option<WorkspaceAccess>,
    ) -> Result<(), ChatError> {
        self.store
            .share_thread_with_workspace(&self.ctx("alice"), thread, &user(id), role, access, None)
            .await
    }

    async fn unshare(&self, thread: Uuid, id: &str, role: ThreadRole) -> Result<(), ChatError> {
        self.store
            .unshare_thread(&self.ctx("alice"), thread, &user(id), role, None)
            .await
    }

    async fn can(&self, who: &str, relation: Relation, folder: Uuid) -> bool {
        let c = self.ctx(who);
        self.authz
            .check(
                &c.subject(),
                relation,
                &c.ns().folder(&folder.to_string()),
                Consistency::HigherConsistency,
            )
            .await
            .unwrap()
    }

    /// 相手のフォルダの権限（見られる・書ける）。
    async fn access(&self, who: &str, folder: Uuid) -> WorkspaceAccess {
        if self.can(who, Relation::Editor, folder).await {
            WorkspaceAccess::Editor
        } else if self.can(who, Relation::Viewer, folder).await {
            WorkspaceAccess::Viewer
        } else {
            WorkspaceAccess::None
        }
    }

    async fn shares(&self, thread: Uuid) -> Vec<ThreadShare> {
        self.store
            .list_thread_shares(&self.ctx("alice"), thread, None)
            .await
            .unwrap()
    }

    /// 話している人の AI の実行が使う作業フォルダ。
    fn workspace(&self, thread: Uuid) -> LazyWorkspace {
        LazyWorkspace::new(self.store.clone(), self.storage.clone(), thread, true)
    }

    async fn write_as(&self, who: &str, thread: Uuid) -> Result<(), ToolError> {
        self.workspace(thread)
            .write(
                &self.ctx(who),
                &format!("{who}.txt"),
                b"x".to_vec(),
                "text/plain",
                None,
            )
            .await
            .map(|_| ())
    }

    async fn folder_of(&self, thread: Uuid) -> Option<Uuid> {
        self.store
            .workspace_folder_id(thread, &self.tenant)
            .await
            .unwrap()
    }

    async fn rows(&self, thread: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM thread_workspace_share WHERE tenant_id = $1 AND thread_id = $2",
        )
        .bind(&self.tenant)
        .bind(thread)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// 前の版が会話の共有の解除で残した監査（`workspace_granted` が無い）。
    async fn legacy_unshare_audit(&self, thread: Uuid, who: &str) {
        storage::audit::AuditRecorder::new(self.pool.clone())
            .record(
                &self.ctx("alice"),
                storage::audit::AuditEntry {
                    action: storage::audit::AuditAction::ThreadUnshare,
                    object_type: "thread",
                    object_id: &thread.to_string(),
                    decision: storage::audit::Decision::Allow,
                    trace_id: None,
                    metadata: serde_json::json!({ "target": user(who), "role": ThreadRole::Editor }),
                },
            )
            .await
            .unwrap();
    }

    /// 表が入る前の版が「編集」の共有で書いていたタプル（会話の editor と、あればフォルダの editor）。
    async fn legacy_share(&self, thread: Uuid, who: &str, folder: Option<Uuid>) {
        let c = self.ctx("alice");
        let subject = c.ns().user(who);
        let mut objects = vec![c.ns().thread(&thread.to_string())];
        objects.extend(folder.map(|f| c.ns().folder(&f.to_string())));
        for object in objects {
            self.authz
                .write_tuple(&subject, Relation::Editor, &object)
                .await
                .unwrap();
        }
    }
}

fn user(id: &str) -> ShareTarget {
    ShareTarget::User { id: id.into() }
}

/// 編集で共有しただけなら、相手はファイルを見られるが、書くことも消すこともできない。許すと書け、戻すとすぐ書けなくなる。
#[tokio::test]
async fn editor_share_is_read_only_until_allowed() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    env.write_as("alice", thread).await.unwrap();

    env.try_share(thread, "bob", ThreadRole::Editor, None)
        .await
        .unwrap();
    let bob = env.ctx("bob");
    let read = env.workspace(thread).read(&bob, "alice.txt", None).await;
    assert_eq!(read.unwrap(), b"x", "閲覧はできる");
    assert!(env.write_as("bob", thread).await.is_err(), "書けない");
    assert!(
        env.workspace(thread)
            .delete(&bob, "alice.txt", None)
            .await
            .is_err(),
        "消せない"
    );
    assert!(!env.store.workspace_writable(&bob, thread).await.unwrap());

    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    assert!(env.store.workspace_writable(&bob, thread).await.unwrap());
    env.write_as("bob", thread).await.unwrap();

    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    assert!(
        env.write_as("bob", thread).await.is_err(),
        "すぐ書けなくなる"
    );
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
}

/// 閲覧・コメントの共有ではフォルダに何も付かない。持ち主が許した相手だけが見られ、戻すと見られなくなる。
#[tokio::test]
async fn viewer_share_grants_nothing_unless_allowed() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    for (who, role) in [
        ("bob", ThreadRole::Viewer),
        ("carol", ThreadRole::Commenter),
    ] {
        env.try_share(thread, who, role, None).await.unwrap();
        assert_eq!(env.access(who, folder).await, WorkspaceAccess::None);
        env.share(thread, who, role, WorkspaceAccess::Viewer).await;
        assert_eq!(env.access(who, folder).await, WorkspaceAccess::Viewer);
        env.share(thread, who, role, WorkspaceAccess::None).await;
        assert_eq!(env.access(who, folder).await, WorkspaceAccess::None);
        assert!(matches!(
            env.try_share(thread, who, role, Some(WorkspaceAccess::Editor))
                .await,
            Err(ChatError::Invalid(_))
        ));
    }
}

/// 共有した後にフォルダができても、相手ごとに許したとおりの権限が付く。許していない相手の実行では作らない。
#[tokio::test]
async fn folder_created_later_follows_each_permission() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    env.share(thread, "carol", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;

    assert!(!env
        .store
        .workspace_writable(&env.ctx("bob"), thread)
        .await
        .unwrap());
    let err = env
        .workspace(thread)
        .list(&env.ctx("bob"), None)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("まだ作業フォルダーがありません"),
        "{err}"
    );
    assert_eq!(env.folder_of(thread).await, None, "フォルダを作らない");

    env.write_as("alice", thread).await.unwrap();
    let folder = env.folder_of(thread).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
    assert_eq!(env.access("carol", folder).await, WorkspaceAccess::Editor);
}

/// 新しく作った作業フォルダの持ち主は、会話の持ち主になる。
#[tokio::test]
async fn new_workspace_belongs_to_the_thread_owner() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    env.write_as("bob", thread).await.unwrap();
    let folder = env.folder_of(thread).await.unwrap();
    assert!(env.can("alice", Relation::Owner, folder).await);
    assert!(!env.can("bob", Relation::Owner, folder).await);
    // 監査に残る。
    let audit: serde_json::Value = sqlx::query_scalar(
        "SELECT metadata FROM audit_log \
         WHERE tenant_id = $1 AND object_id = $2 AND action = 'folder.create' AND chained",
    )
    .bind(&env.tenant)
    .bind(folder.to_string())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(audit["owner"], "alice");
    env.unshare(thread, "bob", ThreadRole::Editor)
        .await
        .unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
}

/// 作成が途中で失敗したら、フォルダを会話に結び付けず、権限も残さない。やり直せば作れる。
#[tokio::test]
async fn failed_creation_leaves_nothing_and_can_retry() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    env.authz.fail("write", Relation::Owner, "folder:");
    assert!(env.write_as("bob", thread).await.is_err());
    assert_eq!(env.folder_of(thread).await, None);
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM node WHERE tenant_id = $1 AND name = $2")
            .bind(&env.tenant)
            .bind(format!("agent-workspace-{thread}"))
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(left, 0);
    env.authz.heal();
    env.write_as("bob", thread).await.unwrap();
}

/// 部署に許した編集は、その部署の人の実行で効く。
#[tokio::test]
async fn role_permission_applies_to_members() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    let bob = env.ctx("bob");
    env.authz
        .write_tuple(&bob.subject(), Relation::Member, &bob.ns().role("sales"))
        .await
        .unwrap();
    env.store
        .share_thread_with_workspace(
            &env.ctx("alice"),
            thread,
            &ShareTarget::Role { id: "sales".into() },
            ThreadRole::Editor,
            Some(WorkspaceAccess::Editor),
            None,
        )
        .await
        .unwrap();
    assert!(env.store.workspace_writable(&bob, thread).await.unwrap());
    assert!(!env
        .store
        .workspace_writable(&env.ctx("carol"), thread)
        .await
        .unwrap());
    env.write_as("bob", thread).await.unwrap();
}

/// 共有を外す・会話を消すのどちらでも、会話の共有で付いた権限と行が残らない。
#[tokio::test]
async fn unshare_and_delete_leave_nothing() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    for delete in [false, true] {
        let thread = env.thread_with(folder).await;
        env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
            .await;
        env.share(thread, "carol", ThreadRole::Editor, WorkspaceAccess::Editor)
            .await;
        if delete {
            env.store
                .delete_thread(&env.ctx("alice"), thread, None)
                .await
                .unwrap();
        } else {
            for who in ["bob", "carol"] {
                env.unshare(thread, who, ThreadRole::Editor).await.unwrap();
            }
        }
        for who in ["bob", "carol"] {
            assert_eq!(env.access(who, folder).await, WorkspaceAccess::None);
        }
        assert_eq!(env.rows(thread).await, 0);
    }
}

/// 先にドライブで付いていた共有は、会話の共有を外しても残る。会話からは下げられないことが一覧で分かる。
#[tokio::test]
async fn drive_share_survives_and_is_reported() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    let alice = env.ctx("alice");
    env.storage
        .share_node(&alice, folder, &user("bob"), ShareRole::Editor, None)
        .await
        .unwrap();
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    let share = &env.shares(thread).await[0];
    assert_eq!(share.workspace_access, WorkspaceAccess::Viewer);
    assert_eq!(share.workspace_wider_access, Some(WorkspaceAccess::Editor));
    // 許可を上げ下げしても、ドライブの分には触らない。
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    env.unshare(thread, "bob", ThreadRole::Editor)
        .await
        .unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Editor);
}

/// 会話で付けた後にドライブでも同じ権限を共有したら、会話の側で下げても外しても、ドライブの分は残る。
#[tokio::test]
async fn later_drive_share_survives_changes_in_the_thread() {
    let Some(env) = Env::new().await else { return };
    let alice = env.ctx("alice");
    for (access, role) in [
        (WorkspaceAccess::Viewer, ShareRole::Viewer),
        (WorkspaceAccess::Editor, ShareRole::Editor),
    ] {
        let folder = env.folder().await;
        let thread = env.thread_with(folder).await;
        env.share(thread, "bob", ThreadRole::Editor, access).await;
        env.storage
            .share_node(&alice, folder, &user("bob"), role, None)
            .await
            .unwrap();
        env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
            .await;
        assert_eq!(env.access("bob", folder).await, access, "下げても残る");
        env.unshare(thread, "bob", ThreadRole::Editor)
            .await
            .unwrap();
        assert_eq!(env.access("bob", folder).await, access, "外しても残る");
        assert_eq!(env.rows(thread).await, 0);
        // ドライブで外せば残らない。
        env.storage
            .unshare_node(&alice, folder, &user("bob"), role, None)
            .await
            .unwrap();
        env.storage
            .unshare_node(&alice, folder, &user("bob"), ShareRole::Viewer, None)
            .await
            .unwrap();
        assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
    }
}

/// ドライブの共有が既に解除されていれば、会話が付けた分は残らない（前に共有した記録だけでは残さない）。
#[tokio::test]
async fn ended_drive_share_does_not_keep_the_permission() {
    let Some(env) = Env::new().await else { return };
    let alice = env.ctx("alice");
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    let subject = alice.ns().user("bob");
    let object = alice.ns().folder(&folder.to_string());
    env.storage
        .share_node(&alice, folder, &user("bob"), ShareRole::Viewer, None)
        .await
        .unwrap();
    // 前の版の会話の解除のように、ドライブに記録を残さずタプルだけが消えた。
    env.authz
        .delete_tuple(&subject, Relation::Viewer, &object)
        .await
        .unwrap();
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    env.unshare(thread, "bob", ThreadRole::Editor)
        .await
        .unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);

    // 会話で付けた後にドライブで付けて外し、会話で付け直した分も残らない。
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    env.storage
        .share_node(&alice, folder, &user("bob"), ShareRole::Viewer, None)
        .await
        .unwrap();
    env.storage
        .unshare_node(&alice, folder, &user("bob"), ShareRole::Viewer, None)
        .await
        .unwrap();
    let other = env.thread_with(folder).await;
    env.share(other, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    env.unshare(other, "bob", ThreadRole::Editor).await.unwrap();
    env.unshare(thread, "bob", ThreadRole::Editor)
        .await
        .unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
}

/// 表が入る前の共有でも、ドライブの共有が続いていると監査で分かれば、会話を外しても残る。
#[tokio::test]
async fn legacy_share_keeps_a_known_drive_share() {
    let Some(env) = Env::new().await else { return };
    let alice = env.ctx("alice");
    let folder = env.folder().await;
    let (a, b) = (env.thread_with(folder).await, env.thread_with(folder).await);
    env.storage
        .share_node(&alice, folder, &user("bob"), ShareRole::Editor, None)
        .await
        .unwrap();
    for thread in [a, b] {
        env.legacy_share(thread, "bob", Some(folder)).await;
        env.unshare(thread, "bob", ThreadRole::Editor)
            .await
            .unwrap();
        // 2 つ目では、いまの版の 1 つ目の解除が監査にある。
        assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Editor);
    }

    // ドライブで共有した後に、前の版の会話の解除がドライブの分も消し、会話で付け直した。続いているとは言えないので残さない。
    let old = env.thread_with(folder).await;
    env.legacy_unshare_audit(old, "bob").await;
    let c = env.thread_with(folder).await;
    env.legacy_share(c, "bob", Some(folder)).await;
    env.unshare(c, "bob", ThreadRole::Editor).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
}

/// 別のフォルダの会話を前の版で外していても、ドライブの共有が続いているとみなす。
#[tokio::test]
async fn legacy_unshare_on_another_folder_is_ignored() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    env.storage
        .share_node(
            &env.ctx("alice"),
            folder,
            &user("bob"),
            ShareRole::Editor,
            None,
        )
        .await
        .unwrap();
    let elsewhere = env.thread_with(env.folder().await).await;
    env.legacy_unshare_audit(elsewhere, "bob").await;
    env.legacy_share(thread, "bob", Some(folder)).await;
    env.unshare(thread, "bob", ThreadRole::Editor)
        .await
        .unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Editor);
}

/// ほかの会話へ引き継いだ権限でも、後から付いたドライブの共有を見分ける。
#[tokio::test]
async fn inherited_claim_still_respects_a_later_drive_share() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let (a, b) = (env.thread_with(folder).await, env.thread_with(folder).await);
    for t in [a, b] {
        env.share(t, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
            .await;
    }
    env.storage
        .share_node(
            &env.ctx("alice"),
            folder,
            &user("bob"),
            ShareRole::Viewer,
            None,
        )
        .await
        .unwrap();
    env.unshare(a, "bob", ThreadRole::Editor).await.unwrap();
    env.unshare(b, "bob", ThreadRole::Editor).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
}

/// 会話の解除とドライブの共有が重なっても、成功したドライブの共有は残る。
#[tokio::test]
async fn drive_share_during_an_unshare_is_kept() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    for _ in 0..8 {
        let thread = env.thread_with(folder).await;
        env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
            .await;
        let (alice, target) = (env.ctx("alice"), user("bob"));
        let (unshared, shared) = tokio::join!(
            env.unshare(thread, "bob", ThreadRole::Editor),
            env.storage
                .share_node(&alice, folder, &target, ShareRole::Viewer, None),
        );
        unshared.unwrap();
        shared.unwrap();
        assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
        env.storage
            .unshare_node(&alice, folder, &target, ShareRole::Viewer, None)
            .await
            .unwrap();
    }
}

/// 同じフォルダを使う 2 つの会話の一方で共有を外しても、もう一方の権限は残る。両方外せば残らない。
#[tokio::test]
async fn threads_on_the_same_folder_do_not_break_each_other() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let (a, b) = (env.thread_with(folder).await, env.thread_with(folder).await);
    for t in [a, b] {
        env.share(t, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
            .await;
    }
    env.unshare(a, "bob", ThreadRole::Editor).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
    env.unshare(b, "bob", ThreadRole::Editor).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
}

/// 表が入る前に付いた編集は自動では消えず、一覧に「編集」と出て、下げることも外すこともできる。
#[tokio::test]
async fn legacy_editor_stays_until_the_owner_lowers_it() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    env.legacy_share(thread, "bob", Some(folder)).await;
    env.legacy_share(thread, "carol", Some(folder)).await;

    env.write_as("bob", thread).await.unwrap();
    env.write_as("alice", thread).await.unwrap();
    // 権限を指定しない共有のやり直しでも下げない。
    env.try_share(thread, "bob", ThreadRole::Editor, None)
        .await
        .unwrap();
    for share in env.shares(thread).await {
        assert_eq!(share.workspace_access, WorkspaceAccess::Editor, "{share:?}");
    }
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
    env.unshare(thread, "carol", ThreadRole::Editor)
        .await
        .unwrap();
    assert_eq!(env.access("carol", folder).await, WorkspaceAccess::None);
}

/// 表が入る前に共有し、フォルダがまだ無かった会話では、できたときに閲覧が付く。
#[tokio::test]
async fn legacy_share_without_a_folder_becomes_read_only() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    env.legacy_share(thread, "bob", None).await;
    assert_eq!(
        env.shares(thread).await[0].workspace_access,
        WorkspaceAccess::Viewer
    );
    env.write_as("alice", thread).await.unwrap();
    let folder = env.folder_of(thread).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
}

/// 途中で失敗しても、権限が多く残る側に倒れない。直ったら、やり直しで終えられる。
#[tokio::test]
async fn failures_never_leave_extra_permission() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;

    // 共有: フォルダに付けられなければ、会話の共有も付かない。
    env.authz.fail("write", Relation::Editor, "folder:");
    let shared = env
        .try_share(
            thread,
            "bob",
            ThreadRole::Editor,
            Some(WorkspaceAccess::Editor),
        )
        .await;
    assert!(shared.is_err());
    env.authz.heal();
    assert!(env.shares(thread).await.is_empty());
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);

    // 下げる: 閲覧を付け直せなくても、編集は外れている。
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    env.authz.fail("write", Relation::Viewer, "folder:");
    let lowered = env
        .try_share(
            thread,
            "bob",
            ThreadRole::Editor,
            Some(WorkspaceAccess::Viewer),
        )
        .await;
    assert!(lowered.is_err());
    env.authz.heal();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
    assert_eq!(
        env.shares(thread).await[0].workspace_access,
        WorkspaceAccess::None,
        "一覧は実際の権限を出す"
    );
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;

    // 外す: フォルダで失敗したら相手は一覧に残り、やり直せる。会話で失敗したら、フォルダは外れている。
    env.authz.fail("delete", Relation::Editor, "folder:");
    assert!(env
        .unshare(thread, "bob", ThreadRole::Editor)
        .await
        .is_err());
    assert_eq!(env.shares(thread).await.len(), 1);
    env.authz.fail("delete", Relation::Editor, "thread:");
    assert!(env
        .unshare(thread, "bob", ThreadRole::Editor)
        .await
        .is_err());
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
    env.authz.heal();
    env.unshare(thread, "bob", ThreadRole::Editor)
        .await
        .unwrap();
    assert!(env.shares(thread).await.is_empty());
}

/// 同時に走る処理は順番に行われる。
#[tokio::test]
async fn changes_to_one_thread_run_in_order() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    let folder = env.folder().await;
    env.store
        .set_workspace_folder_if_absent(thread, &env.tenant, folder)
        .await
        .unwrap();
    env.authz.slow_next_read.store(true, Ordering::SeqCst);
    let alice = env.ctx("alice");
    let sync = env.store.sync_workspace(&alice, thread);
    let unshare = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        env.unshare(thread, "bob", ThreadRole::Editor).await
    };
    let (synced, unshared) = tokio::join!(sync, unshare);
    synced.unwrap();
    unshared.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
}

/// 反映した後にドライブの側で外された権限を、次の AI の実行で付け直さない。
#[tokio::test]
async fn sync_respects_a_later_removal_in_the_drive() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    env.storage
        .unshare_node(
            &env.ctx("alice"),
            folder,
            &user("bob"),
            ShareRole::Viewer,
            None,
        )
        .await
        .unwrap();
    env.write_as("alice", thread).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
    assert_eq!(
        env.shares(thread).await[0].workspace_access,
        WorkspaceAccess::None
    );
}

/// 会話の持ち主が自分で持っていないフォルダの権限は、相手に渡せない。持ち主の権限も自動では付かない。
#[tokio::test]
async fn owner_cannot_hand_out_permission_they_do_not_have() {
    let Some(env) = Env::new().await else { return };
    let folder = env
        .storage
        .create_folder(
            &env.ctx("carol"),
            None,
            &format!("{}", Uuid::new_v4()),
            None,
        )
        .await
        .unwrap()
        .id;
    let thread = env.thread_with(folder).await;
    let denied = env
        .try_share(
            thread,
            "bob",
            ThreadRole::Editor,
            Some(WorkspaceAccess::Editor),
        )
        .await;
    assert!(matches!(denied, Err(ChatError::Invalid(_))), "{denied:?}");
    // 会話だけは共有できる。フォルダには付かず、一覧には「まだ反映していない」と出る。
    env.try_share(thread, "bob", ThreadRole::Editor, None)
        .await
        .unwrap();
    let alice = env.ctx("alice");
    env.store.sync_workspace(&alice, thread).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
    assert_eq!(env.access("alice", folder).await, WorkspaceAccess::None);
    let share = &env.shares(thread).await[0];
    assert_eq!(share.workspace_access, WorkspaceAccess::Viewer);
    assert!(share.workspace_pending, "まだ付いていない許可も隠さない");
    // フォルダを見られる・編集できるだけでは、人に渡せない（ドライブの共有の管理と同じ）。
    for role in [ShareRole::Viewer, ShareRole::Editor] {
        env.storage
            .share_node(&env.ctx("carol"), folder, &user("alice"), role, None)
            .await
            .unwrap();
        env.store.sync_workspace(&alice, thread).await.unwrap();
        assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
        env.try_share(thread, "bob", ThreadRole::Editor, None)
            .await
            .unwrap();
        assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
    }
    // フォルダの持ち主になれば、次の同期で付く。
    env.authz
        .write_tuple(
            &alice.subject(),
            Relation::Owner,
            &alice.ns().folder(&folder.to_string()),
        )
        .await
        .unwrap();
    env.store.sync_workspace(&alice, thread).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
    assert!(!env.shares(thread).await[0].workspace_pending);
}

/// 共有済みの相手の権限の変更が失敗しても、会話の共有とドライブの共有は消えない。
#[tokio::test]
async fn failed_change_keeps_what_was_there_before() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    env.storage
        .share_node(
            &env.ctx("alice"),
            folder,
            &user("bob"),
            ShareRole::Viewer,
            None,
        )
        .await
        .unwrap();
    env.try_share(thread, "bob", ThreadRole::Editor, None)
        .await
        .unwrap();
    env.authz.fail("write", Relation::Editor, "");
    let raised = env
        .try_share(
            thread,
            "bob",
            ThreadRole::Editor,
            Some(WorkspaceAccess::Editor),
        )
        .await;
    assert!(raised.is_err());
    env.authz.heal();
    assert_eq!(env.shares(thread).await.len(), 1);
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
}

/// 会話の削除が途中の相手で失敗しても、外し終えた相手の監査は残る。やり直せば全員外れる。
#[tokio::test]
async fn interrupted_delete_keeps_the_audit_of_revoked_shares() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    // 相手は名前の順に外す。bob（閲覧）は通り、carol（編集）で失敗させる。
    env.try_share(thread, "bob", ThreadRole::Viewer, None)
        .await
        .unwrap();
    env.try_share(thread, "carol", ThreadRole::Editor, None)
        .await
        .unwrap();
    let audits = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_log \
             WHERE tenant_id = $1 AND object_id = $2 AND action = 'thread.unshare'",
        )
        .bind(&env.tenant)
        .bind(thread.to_string())
        .fetch_one(&env.pool)
        .await
        .unwrap()
    };
    env.authz.fail("delete", Relation::Editor, "thread:");
    let alice = env.ctx("alice");
    assert!(env.store.delete_thread(&alice, thread, None).await.is_err());
    assert_eq!(audits().await, 1);
    env.authz.heal();
    env.store.delete_thread(&alice, thread, None).await.unwrap();
    assert_eq!(audits().await, 2);
}

/// 権限の反映に失敗したら、同じ実行の次の操作でやり直す。
#[tokio::test]
async fn failed_sync_is_retried_in_the_same_run() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    let bob = env.ctx("bob");
    let workspace = env.workspace(thread);
    env.authz.fail("write", Relation::Editor, "folder:");
    assert!(workspace.list(&bob, None).await.is_err());
    env.authz.heal();
    workspace
        .write(&bob, "a.txt", b"x".to_vec(), "text/plain", None)
        .await
        .unwrap();
}

/// 会話の編集を外して閲覧だけが残った相手は、フォルダを編集できなくなる。
#[tokio::test]
async fn losing_the_editor_role_caps_the_folder() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    env.try_share(thread, "bob", ThreadRole::Viewer, None)
        .await
        .unwrap();
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    env.unshare(thread, "bob", ThreadRole::Editor)
        .await
        .unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
    env.unshare(thread, "bob", ThreadRole::Viewer)
        .await
        .unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
}

/// 許した相手が作ったファイルも、フォルダの権限だけで使えるかどうかが決まる。閲覧に戻せば編集も削除もできない。
#[tokio::test]
async fn files_in_the_workspace_follow_the_folder_permission() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    let bob = env.ctx("bob");
    env.write_as("bob", thread).await.unwrap();
    env.workspace(thread)
        .append(&bob, "memo.txt", "x", "text/plain", None)
        .await
        .unwrap();
    // 許されている間は、上書きできる。
    env.write_as("bob", thread).await.unwrap();

    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    for name in ["bob.txt", "memo.txt"] {
        let ws = env.workspace(thread);
        assert!(ws.read(&bob, name, None).await.is_ok());
        assert!(ws.delete(&bob, name, None).await.is_err(), "{name}");
        let node = env
            .storage
            .resolve_child_file(&env.ctx("alice"), folder, name, None)
            .await
            .unwrap()
            .unwrap();
        let file = bob.ns().file(&node.to_string());
        for (who, expected) in [("bob", false), ("alice", true)] {
            let owns = env
                .authz
                .check(
                    &env.ctx(who).subject(),
                    Relation::Owner,
                    &file,
                    Consistency::HigherConsistency,
                )
                .await
                .unwrap();
            assert_eq!(owns, expected, "{who} {name}");
        }
        // ドライブから直接でも消せない。
        assert!(env
            .storage
            .soft_delete_file(&bob, node, None)
            .await
            .is_err());
    }
    assert!(env.write_as("bob", thread).await.is_err());
    env.unshare(thread, "bob", ThreadRole::Editor)
        .await
        .unwrap();
    assert!(env
        .workspace(thread)
        .read(&bob, "bob.txt", None)
        .await
        .is_err());
}

/// 表が入る前の会話が 2 つ同じフォルダを使うとき、一方で外してももう一方の編集は残る。両方外せば残らない。
#[tokio::test]
async fn older_threads_on_the_same_folder_do_not_break_each_other() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let (a, b) = (env.thread_with(folder).await, env.thread_with(folder).await);
    for t in [a, b] {
        env.legacy_share(t, "bob", Some(folder)).await;
    }
    env.unshare(a, "bob", ThreadRole::Editor).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Editor);
    env.unshare(b, "bob", ThreadRole::Editor).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
}

/// 古い会話が同じフォルダを使っていても、新しい会話で付けた編集は、閲覧に戻すか共有を外せば取り消せる。
#[tokio::test]
async fn new_permission_is_revocable_next_to_an_older_thread() {
    let Some(env) = Env::new().await else { return };
    // 古い会話に許可の行ができる前（同期していない）と、できた後の両方で確かめる。
    for (unshare, synced) in [(false, false), (true, false), (false, true), (true, true)] {
        let folder = env.folder().await;
        let old = env.thread_with(folder).await;
        env.legacy_share(old, "bob", Some(folder)).await;
        // ドライブの側で、古い会話が付けた編集を外す。
        env.storage
            .unshare_node(
                &env.ctx("alice"),
                folder,
                &user("bob"),
                ShareRole::Editor,
                None,
            )
            .await
            .unwrap();
        let new = env.thread_with(folder).await;
        env.share(new, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
            .await;
        // 新しい会話が付けたタプルを、古い会話のものとして見せない。
        assert_eq!(
            env.shares(old).await[0].workspace_access,
            WorkspaceAccess::Viewer
        );
        if synced {
            env.store
                .sync_workspace(&env.ctx("alice"), old)
                .await
                .unwrap();
        }
        if unshare {
            env.unshare(new, "bob", ThreadRole::Editor).await.unwrap();
        } else {
            env.share(new, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
                .await;
        }
        // 編集は残らない。閲覧は、新しい会話か、同期した古い会話が付けた分だけになる。
        let expected = if unshare && !synced {
            WorkspaceAccess::None
        } else {
            WorkspaceAccess::Viewer
        };
        assert_eq!(
            env.access("bob", folder).await,
            expected,
            "{unshare} {synced}"
        );
    }
}

/// 古い会話の権限を画面で確定し直した後に外しても、同じフォルダを使う別の古い会話の編集は残る。
#[tokio::test]
async fn adopted_older_share_still_respects_other_older_threads() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let (a, b) = (env.thread_with(folder).await, env.thread_with(folder).await);
    for t in [a, b] {
        env.legacy_share(t, "bob", Some(folder)).await;
    }
    env.share(a, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    env.unshare(a, "bob", ThreadRole::Editor).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Editor);
    env.unshare(b, "bob", ThreadRole::Editor).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
}

/// ドライブの側で失効した古い許可の行は、後から付けた権限を引き継がず、記録も書き換えない。外す順に依らない。
#[tokio::test]
async fn lapsed_permission_is_not_revived_by_another_thread() {
    let Some(env) = Env::new().await else { return };
    for old_first in [false, true] {
        let folder = env.folder().await;
        let (old, silent) = (env.thread_with(folder).await, env.thread_with(folder).await);
        for t in [old, silent] {
            env.legacy_share(t, "bob", Some(folder)).await;
        }
        // 古い会話の権限を画面で確定して、推定の行を残す（`silent` は行の無いまま）。
        env.share(old, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
            .await;
        env.storage
            .unshare_node(
                &env.ctx("alice"),
                folder,
                &user("bob"),
                ShareRole::Editor,
                None,
            )
            .await
            .unwrap();
        let new = env.thread_with(folder).await;
        env.share(new, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
            .await;
        if old_first {
            env.unshare(old, "bob", ThreadRole::Editor).await.unwrap();
            assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Editor);
        }
        env.unshare(new, "bob", ThreadRole::Editor).await.unwrap();
        assert_eq!(
            env.access("bob", folder).await,
            WorkspaceAccess::None,
            "{old_first}"
        );
    }
}

/// ファイルの持ち主を決められない・書けないときは、ファイルを作らない。作った人の持ち物として残らない。
#[tokio::test]
async fn file_is_not_created_when_its_owner_cannot_be_set() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    let bob = env.ctx("bob");
    let files = || async {
        env.storage
            .resolve_child_file(&env.ctx("alice"), folder, "a.txt", None)
            .await
            .unwrap()
    };
    let workspace = env.workspace(thread);
    workspace.list(&bob, None).await.unwrap();
    env.authz.fail("write", Relation::Owner, "file:");
    let write = || workspace.write(&bob, "a.txt", b"x".to_vec(), "text/plain", None);
    assert!(write().await.is_err());
    assert_eq!(files().await, None);
    env.authz.heal();
    // 実行の途中で会話が消えて、フォルダの編集だけがドライブに残っている場合。
    env.store
        .delete_thread(&env.ctx("alice"), thread, None)
        .await
        .unwrap();
    env.storage
        .share_node(
            &env.ctx("alice"),
            folder,
            &user("bob"),
            ShareRole::Editor,
            None,
        )
        .await
        .unwrap();
    assert!(write().await.is_err());
    assert_eq!(files().await, None);
}

/// 会話の削除が途中で失敗して編集の共有だけが外れた相手に、後からフォルダの編集が付かない。
#[tokio::test]
async fn interrupted_delete_does_not_revive_the_editor_permission() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    env.try_share(thread, "bob", ThreadRole::Viewer, None)
        .await
        .unwrap();
    let alice = env.ctx("alice");
    env.authz.fail("delete", Relation::Viewer, "thread:");
    assert!(env.store.delete_thread(&alice, thread, None).await.is_err());
    env.authz.heal();
    // 失敗の順に依らず確かめるため、編集の共有が残っていれば外す（許可の行は残る）。
    env.authz
        .delete_tuple(
            &env.ctx("bob").subject(),
            Relation::Editor,
            &alice.ns().thread(&thread.to_string()),
        )
        .await
        .unwrap();
    assert_eq!(env.rows(thread).await, 1);
    assert!(!env
        .store
        .workspace_writable(&env.ctx("bob"), thread)
        .await
        .unwrap());
    env.write_as("alice", thread).await.unwrap();
    let folder = env.folder_of(thread).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
}

/// OpenFGA のキャッシュに古い許可が残っていても、閲覧に戻した直後から、ドライブの更新・作成・移動・削除は通らない。
#[tokio::test]
async fn drive_writes_ignore_a_stale_permission() {
    let Some(env) = Env::new().await else { return };
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    env.write_as("alice", thread).await.unwrap();
    let (alice, bob) = (env.ctx("alice"), env.ctx("bob"));
    let node = env
        .storage
        .resolve_child_file(&alice, folder, "alice.txt", None)
        .await
        .unwrap()
        .unwrap();
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    env.storage
        .write_file_at(&bob, folder, "alice.txt", b"y", "text/plain", None)
        .await
        .unwrap();
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;

    env.authz.stale_cache.store(true, Ordering::SeqCst);
    let s = &env.storage;
    let denied = |what: &str, forbidden: bool| assert!(forbidden, "{what} が断られること");
    denied(
        "上書き",
        matches!(
            s.write_file_at(&bob, folder, "alice.txt", b"z", "text/plain", None)
                .await,
            Err(StorageError::Forbidden)
        ),
    );
    denied(
        "作成",
        matches!(
            s.write_file_internal(&bob, Some(folder), "new.txt", b"z", "text/plain", None)
                .await,
            Err(StorageError::Forbidden)
        ),
    );
    denied(
        "フォルダ作成",
        matches!(
            s.create_folder(&bob, Some(folder), "sub", None).await,
            Err(StorageError::Forbidden)
        ),
    );
    denied(
        "名前の変更",
        matches!(
            s.rename_file(&bob, node, "b.txt", None).await,
            Err(StorageError::Forbidden)
        ),
    );
    denied(
        "移動",
        matches!(
            s.move_file(&bob, node, None, None).await,
            Err(StorageError::Forbidden)
        ),
    );
    denied(
        "フォルダの削除",
        matches!(
            s.soft_delete_folder(&bob, folder, None).await,
            Err(StorageError::Forbidden)
        ),
    );
    denied(
        "削除",
        matches!(
            s.soft_delete_file(&bob, node, None).await,
            Err(StorageError::Forbidden)
        ),
    );
}

/// 途中で失敗した削除の後、会話には閲覧だけが残り、許可の行は編集のまま・フォルダには反映済みになった状態。
async fn half_deleted(env: &Env) -> (Uuid, Uuid) {
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    half_delete(env, thread).await;
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
    (folder, thread)
}

async fn half_delete(env: &Env, thread: Uuid) {
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    env.try_share(thread, "bob", ThreadRole::Viewer, None)
        .await
        .unwrap();
    let alice = env.ctx("alice");
    env.authz.fail("delete", Relation::Viewer, "thread:");
    assert!(env.store.delete_thread(&alice, thread, None).await.is_err());
    env.authz.heal();
    env.authz
        .delete_tuple(
            &env.ctx("bob").subject(),
            Relation::Editor,
            &alice.ns().thread(&thread.to_string()),
        )
        .await
        .unwrap();
    assert_eq!(env.rows(thread).await, 1);
}

/// 残った古い許可は、権限を指定しない共有のやり直しでも、同期でも、会話の役割を超えて付かない。
#[tokio::test]
async fn stale_permission_is_capped_by_the_current_role() {
    let Some(env) = Env::new().await else { return };
    let (folder, thread) = half_deleted(&env).await;
    env.try_share(thread, "bob", ThreadRole::Viewer, None)
        .await
        .unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);

    let (folder, thread) = half_deleted(&env).await;
    // フォルダの編集がまだ付いたままでも、同期が役割に合わせて下げる。
    let alice = env.ctx("alice");
    env.authz
        .write_tuple(
            &alice.ns().user("bob"),
            Relation::Editor,
            &alice.ns().folder(&folder.to_string()),
        )
        .await
        .unwrap();
    env.store.sync_workspace(&alice, thread).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);

    // 会話の共有が 1 つも残っていなければ、行ごと片付ける。
    env.authz
        .delete_tuple(
            &alice.ns().user("bob"),
            Relation::Viewer,
            &alice.ns().thread(&thread.to_string()),
        )
        .await
        .unwrap();
    env.store.sync_workspace(&alice, thread).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::None);
    assert_eq!(env.rows(thread).await, 0);
}

/// 同じフォルダを使う 2 つの会話の一方で削除が途中まで進んでも、もう一方を外せばフォルダの権限は残らない。
#[tokio::test]
async fn stale_row_does_not_inherit_the_permission() {
    let Some(env) = Env::new().await else { return };
    for (stale_first, legacy) in [(true, false), (false, false), (true, true)] {
        let folder = env.folder().await;
        let (stale, thread) = (env.thread_with(folder).await, env.thread_with(folder).await);
        // 先に共有した会話が、タプルを付けたと覚える。
        for t in if stale_first {
            [stale, thread]
        } else {
            [thread, stale]
        } {
            if t == thread && legacy {
                env.legacy_share(t, "bob", Some(folder)).await;
            } else {
                env.share(t, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
                    .await;
            }
        }
        half_delete(&env, stale).await;
        if legacy {
            // 削除の途中でフォルダの分は外れている。古い会話の editor が残っている状態に戻す。
            env.legacy_share(thread, "bob", Some(folder)).await;
        }
        assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Editor);
        env.unshare(thread, "bob", ThreadRole::Editor)
            .await
            .unwrap();
        assert_eq!(
            env.access("bob", folder).await,
            WorkspaceAccess::None,
            "{stale_first} {legacy}"
        );
    }
}

/// 会話の持ち主がフォルダを編集できなくても、相手が作ったファイルは相手のものにならない。
#[tokio::test]
async fn files_belong_to_the_folder_owner_when_the_thread_owner_cannot_edit() {
    let Some(env) = Env::new().await else { return };
    let (carol, bob) = (env.ctx("carol"), env.ctx("bob"));
    let folder = env
        .storage
        .create_folder(&carol, None, &format!("{}", Uuid::new_v4()), None)
        .await
        .unwrap()
        .id;
    let thread = env.thread_with(folder).await;
    env.try_share(thread, "bob", ThreadRole::Editor, None)
        .await
        .unwrap();
    assert!(!env
        .store
        .workspace_shareable(&env.ctx("alice"), thread)
        .await
        .unwrap());
    env.storage
        .share_node(&carol, folder, &user("bob"), ShareRole::Editor, None)
        .await
        .unwrap();
    env.write_as("bob", thread).await.unwrap();
    let node = env
        .storage
        .resolve_child_file(&carol, folder, "bob.txt", None)
        .await
        .unwrap()
        .unwrap();
    env.storage
        .unshare_node(&carol, folder, &user("bob"), ShareRole::Editor, None)
        .await
        .unwrap();
    let object = bob.ns().file(&node.to_string());
    for (who, expected) in [(&bob, false), (&carol, true)] {
        let editable = env
            .authz
            .check(
                &who.subject(),
                Relation::Editor,
                &object,
                Consistency::HigherConsistency,
            )
            .await
            .unwrap();
        assert_eq!(editable, expected);
    }
}

/// 表が入る前の共有を、権限を指定せずにやり直しても、後から閲覧が付く。
#[tokio::test]
async fn resharing_an_older_share_keeps_the_default() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    env.legacy_share(thread, "bob", None).await;
    env.try_share(thread, "bob", ThreadRole::Editor, None)
        .await
        .unwrap();
    assert_eq!(
        env.shares(thread).await[0].workspace_access,
        WorkspaceAccess::Viewer
    );
    env.write_as("alice", thread).await.unwrap();
    let folder = env.folder_of(thread).await.unwrap();
    assert_eq!(env.access("bob", folder).await, WorkspaceAccess::Viewer);
}

/// 部署と親フォルダから継いだ編集の権限も、一覧に「会話からは下げられない広い権限」として出る。
#[tokio::test]
async fn inherited_permission_is_reported() {
    let Some(env) = Env::new().await else { return };
    let (alice, bob) = (env.ctx("alice"), env.ctx("bob"));
    let parent = env.folder().await;
    let folder = env
        .storage
        .create_folder(&alice, Some(parent), "作業", None)
        .await
        .unwrap()
        .id;
    env.authz
        .write_tuple(&bob.subject(), Relation::Member, &bob.ns().role("sales"))
        .await
        .unwrap();
    env.storage
        .share_node(
            &alice,
            parent,
            &ShareTarget::Role { id: "sales".into() },
            ShareRole::Editor,
            None,
        )
        .await
        .unwrap();
    let thread = env.thread_with(folder).await;
    env.try_share(thread, "bob", ThreadRole::Editor, None)
        .await
        .unwrap();
    let share = &env.shares(thread).await[0];
    assert_eq!(share.workspace_access, WorkspaceAccess::Viewer);
    assert_eq!(share.workspace_wider_access, Some(WorkspaceAccess::Editor));
}

/// 会話と違うテナントの許可の行を、DB が受け付けない。
#[tokio::test]
async fn permission_rows_must_match_the_tenant_of_the_thread() {
    let Some(env) = Env::new().await else { return };
    let thread = env.thread().await;
    let inserted = sqlx::query(
        "INSERT INTO thread_workspace_share (tenant_id, thread_id, target_type, target_id, access) \
         VALUES ($1, $2, 'user', 'bob', 'viewer')",
    )
    .bind(format!("t-{}", Uuid::new_v4()))
    .bind(thread)
    .execute(&env.pool)
    .await;
    let code = inserted
        .unwrap_err()
        .as_database_error()
        .and_then(|e| e.code().map(|c| c.to_string()));
    assert_eq!(code.as_deref(), Some("23503"));
}

/// スタブの LLM で自律の実行を動かすワーカー（`fswrite:` で始まる発話に、道具があれば fs_write を呼ぶ）。
fn spawn_worker(env: &Env) {
    let gateway = LlmGateway::build(
        env.pool.clone(),
        reqwest::Client::new(),
        GatewayConfig {
            provider: ProviderConfig {
                kind: ProviderKind::Stub,
                ..Default::default()
            },
            catalog: ModelCatalog {
                default_model: "m".into(),
                models: vec![ModelEntry {
                    id: "m".into(),
                    ..Default::default()
                }],
            },
            ..Default::default()
        },
    )
    .unwrap();
    ChatWorker::new(
        env.pool.clone(),
        env.store.clone(),
        chat::WorkerDeps {
            gateway,
            search: None,
            sandbox: None,
            artifacts: None,
            web_search: None,
            parser: None,
            storage: Some(env.storage.clone()),
            workflow_resolver: None,
            skill_artifacts: None,
            skill_catalog: None,
            workflow_store: None,
            workflow_catalog: None,
            collab: None,
            tabular: None,
            office: None,
            office_live: None,
            office_creator: None,
            office_engine: None,
        },
        WorkerConfig {
            model: Some("m".into()),
            lease_secs: 120,
            max_steps: 4,
            ..Default::default()
        },
    )
    .spawn(1);
}

/// 自律の実行を 1 回動かし、呼ばれた道具の名前と、承認を求めたかを返す。
async fn run_fswrite(env: &Env, who: &str, thread: Uuid) -> (Vec<String>, bool) {
    let c = env.ctx(who);
    let posted = env
        .store
        .post_message(&c, thread, "fswrite: hi", &[], None, None, true, &[], None)
        .await
        .unwrap();
    let mut events = env.store.event_stream(c.tenant_id(), posted.run_id, 0);
    let mut tools = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(30), events.next())
            .await
            .expect("イベント待ちタイムアウト")
            .expect("終わる前に配信が切れた");
        match event.event {
            StreamEventKind::ToolCall { name, .. } => tools.push(name),
            StreamEventKind::ApprovalRequested { .. } => return (tools, true),
            StreamEventKind::Done { .. } => return (tools, false),
            StreamEventKind::Error { message } => panic!("生成失敗: {message}"),
            _ => {}
        }
    }
}

/// 見える場所のフォルダを使う会話で、閲覧だけの相手の実行には書き込みの道具が出ず、承認も求めない。許した相手には出る。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_only_run_never_asks_for_write_approval() {
    // ほかのテストのワーカーと実行を取り合わないよう、専用の DB で動かす。
    let Some(db) = isolated_db::IsolatedDb::create("ws_share").await else {
        return;
    };
    let Some(env) = Env::on(db.url()).await else {
        return;
    };
    spawn_worker(&env);
    let folder = env.folder().await;
    let thread = env.thread_with(folder).await;
    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Viewer)
        .await;
    let (tools, approval) = run_fswrite(&env, "bob", thread).await;
    assert!(!approval && tools.is_empty(), "{tools:?}");

    env.share(thread, "bob", ThreadRole::Editor, WorkspaceAccess::Editor)
        .await;
    let (_, approval) = run_fswrite(&env, "bob", thread).await;
    assert!(approval, "許した相手には、これまでどおり承認を求める");
}
