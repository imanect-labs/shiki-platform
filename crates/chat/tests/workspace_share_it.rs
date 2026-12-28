//! 会話の共有で付いた作業フォルダの権限が、ドライブの一覧の「共有」に出ることの結合テスト。
//! 実 Postgres と OpenFGA が必要。
//!
//! `STORAGE_TEST_DATABASE_URL` と `OPENFGA_TEST_URL` が設定されている時のみ実行する（未設定ならスキップ・
//! `SHIKI_REQUIRE_IT=1` なら失敗）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic,
    clippy::cognitive_complexity
)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject, TenantId,
};
use chat::{ChatStore, ThreadRole};
use futures::{future::BoxFuture, FutureExt};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::object_store::S3Config;
use storage::{ObjectStore, S3ObjectStore, ShareRole, ShareState, ShareTarget, StorageService};
use tracing_subscriber::layer::SubscriberExt;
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
                store_name: format!("shiki-ws-share-it-{}", Uuid::new_v4().simple()),
            },
            &authz::model::default_model(),
        )
        .await
        .expect("OpenFGA へ接続できること"),
    );
    let service = storage_over(&pool, fga.clone());
    Some(Env { service, pool, fga })
}

/// `authz` を使うストレージ。フォルダしか作らないので、オブジェクトストアへは繋がない。
fn storage_over(pool: &PgPool, authz: Arc<dyn AuthzClient>) -> StorageService {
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
    StorageService::new(
        pool.clone(),
        store,
        authz,
        Duration::from_secs(300),
        Duration::from_secs(900),
        1024 * 1024,
    )
}

fn storage_with(env: &Env, authz: Arc<dyn AuthzClient>) -> StorageService {
    storage_over(&env.pool, authz)
}

fn make_ctx(tenant: &str, org: &str, uid: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: uid.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: None,
        },
        org.into(),
        TenantId::parse(tenant).unwrap(),
    )
}

/// 新しい org のメンバー（最上位にフォルダを作れる）。
async fn new_member(env: &Env, uid: &str) -> AuthContext {
    let org = format!("org{}", Uuid::new_v4().simple());
    let ctx = make_ctx("default", &org, uid);
    env.fga
        .write_tuple(
            &ctx.subject(),
            Relation::Member,
            &ctx.ns().organization(&org),
        )
        .await
        .unwrap();
    ctx
}

fn user(id: &str) -> ShareTarget {
    ShareTarget::User { id: id.into() }
}

/// 会話と、`folder_owner` が作った作業フォルダ。
struct Room {
    chat: ChatStore,
    thread: Uuid,
    folder: Uuid,
}

/// `link` なら作業フォルダを会話へ紐づける。
async fn room(env: &Env, owner: &AuthContext, folder_owner: &AuthContext, link: bool) -> Room {
    let chat = ChatStore::connect(env.pool.clone(), env.fga.clone(), None)
        .await
        .unwrap();
    let thread = chat
        .create_thread(owner, "共有", false, None, None)
        .await
        .unwrap()
        .id;
    let folder = env
        .service
        .create_folder(folder_owner, None, &format!("work-{thread}"), None)
        .await
        .unwrap()
        .id;
    let room = Room {
        chat,
        thread,
        folder,
    };
    if link {
        room.link(owner).await;
    }
    room
}

impl Room {
    async fn link(&self, ctx: &AuthContext) {
        self.chat
            .set_workspace_folder_if_absent(self.thread, ctx.tenant_id(), self.folder)
            .await
            .unwrap();
    }

    async fn share(&self, ctx: &AuthContext, id: &str, role: ThreadRole) {
        self.chat
            .share_thread(ctx, self.thread, &user(id), role, None)
            .await
            .unwrap();
    }

    async fn unshare(&self, ctx: &AuthContext, id: &str) {
        self.chat
            .unshare_thread(ctx, self.thread, &user(id), ThreadRole::Editor, None)
            .await
            .unwrap();
    }
}

/// 写しの行（subject, relation）。
async fn rows(env: &Env, ctx: &AuthContext, node: Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT subject, relation FROM node_direct_share \
         WHERE tenant_id = $1 AND org = $2 AND node_id = $3 ORDER BY subject, relation",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(node)
    .fetch_all(&env.pool)
    .await
    .unwrap()
}

fn row(subject: &str, relation: &str) -> (String, String) {
    (subject.into(), relation.into())
}

/// `id` に `obj` の editor が直接付いているか（正本の OpenFGA）。
async fn is_editor(env: &Env, ctx: &AuthContext, obj: &authz::FgaObject, id: &str) -> bool {
    let subject = ctx.ns().user(id).to_string();
    env.fga
        .read_tuples(obj, None)
        .await
        .unwrap()
        .iter()
        .any(|t| t.user == subject && t.relation == "editor")
}

async fn state(env: &Env, ctx: &AuthContext, node: Uuid) -> ShareState {
    env.service.share_states(ctx, &[node]).await.unwrap()[&node]
}

/// 会話を編集で共有すると作業フォルダが direct になり、外すと行が消えて none に戻る。閲覧の共有は出ない。
#[tokio::test]
async fn thread_share_shows_on_workspace_folder() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;

    room.share(&alice, "carol", ThreadRole::Viewer).await;
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::None);
    room.share(&alice, "bob", ThreadRole::Editor).await;
    assert_eq!(
        rows(&env, &alice, room.folder).await,
        [row("user:bob", "editor")]
    );
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::Direct);

    room.unshare(&alice, "bob").await;
    assert_eq!(rows(&env, &alice, room.folder).await, []);
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::None);
}

/// ドライブでも同じ相手・同じ権限で共有していたフォルダで会話の共有を外すと、タプルと一緒に写しの行も消える。
/// 別の権限の共有は残る。
#[tokio::test]
async fn unshare_removes_the_row_drive_also_wrote() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let folder = alice.ns().folder(&room.folder.to_string());
    let drive = async |role| {
        env.service
            .share_node(&alice, room.folder, &user("bob"), role, None)
            .await
            .unwrap();
    };
    drive(ShareRole::Editor).await;
    room.share(&alice, "bob", ThreadRole::Editor).await;
    room.unshare(&alice, "bob").await;
    assert!(!is_editor(&env, &alice, &folder, "bob").await);
    assert_eq!(rows(&env, &alice, room.folder).await, []);
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::None);

    drive(ShareRole::Viewer).await;
    room.share(&alice, "bob", ThreadRole::Editor).await;
    room.unshare(&alice, "bob").await;
    assert_eq!(
        rows(&env, &alice, room.folder).await,
        [row("user:bob", "viewer")]
    );
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::Direct);
}

/// 作業フォルダができたときの自動の付与: 持ち主本人だけなら「共有」にならず、編集の相手がいれば direct。
/// 会話を削除すると、相手の行は消える。
#[tokio::test]
async fn member_backfill_counts_only_others() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let solo = room(&env, &alice, &alice, true).await;
    solo.chat
        .grant_workspace_to_members(&alice, solo.thread)
        .await
        .unwrap();
    let folder = alice.ns().folder(&solo.folder.to_string());
    assert!(is_editor(&env, &alice, &folder, "alice").await);
    assert_eq!(rows(&env, &alice, solo.folder).await, []);
    assert_eq!(state(&env, &alice, solo.folder).await, ShareState::None);

    // フォルダを紐づける前に共有した相手にも、紐づけた後の付与で行ができる。
    let early = room(&env, &alice, &alice, false).await;
    early.share(&alice, "bob", ThreadRole::Editor).await;
    assert_eq!(state(&env, &alice, early.folder).await, ShareState::None);
    early.link(&alice).await;
    early
        .chat
        .grant_workspace_to_members(&alice, early.thread)
        .await
        .unwrap();
    assert_eq!(state(&env, &alice, early.folder).await, ShareState::Direct);
    early
        .chat
        .delete_thread(&alice, early.thread, None)
        .await
        .unwrap();
    assert_eq!(state(&env, &alice, early.folder).await, ShareState::None);
}

/// 会話の持ち主が作業フォルダの持ち主でなければ、自動の付与も「自分以外への共有」になる。
#[tokio::test]
async fn thread_owner_counts_on_someone_elses_folder() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let bob = make_ctx("default", alice.org(), "bob");
    env.fga
        .write_tuple(
            &bob.subject(),
            Relation::Member,
            &bob.ns().organization(bob.org()),
        )
        .await
        .unwrap();
    let room = room(&env, &alice, &bob, true).await;
    room.chat
        .grant_workspace_to_members(&alice, room.thread)
        .await
        .unwrap();
    assert_eq!(state(&env, &bob, room.folder).await, ShareState::Direct);
}

/// このフォルダの写しの行の追加・削除だけを失敗させる。片付ける SQL を返す。
async fn refuse_rows(pool: &PgPool, node: Uuid) -> String {
    let name = format!("ws_refuse_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN RAISE EXCEPTION 'refused by test'; END $$; \
         CREATE TRIGGER {name}_i BEFORE INSERT ON node_direct_share FOR EACH ROW \
           WHEN (NEW.node_id::text = '{node}') EXECUTE FUNCTION {name}(); \
         CREATE TRIGGER {name}_d BEFORE DELETE ON node_direct_share FOR EACH ROW \
           WHEN (OLD.node_id::text = '{node}') EXECUTE FUNCTION {name}();"
    ))
    .execute(pool)
    .await
    .unwrap();
    format!("DROP FUNCTION {name}() CASCADE")
}

/// 写しの書き込みに失敗したら、作業フォルダと会話のタプルを、実際に変えた分だけ戻す。
#[tokio::test]
async fn failed_mirror_undoes_only_real_changes() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "kept", ThreadRole::Editor).await;
    let folder = alice.ns().folder(&room.folder.to_string());
    let thread = alice.ns().thread(&room.thread.to_string());

    let refusal = refuse_rows(&env.pool, room.folder).await;
    let share = async |id| {
        room.chat
            .share_thread(&alice, room.thread, &user(id), ThreadRole::Editor, None)
            .await
    };
    let results = [
        share("fresh").await,
        share("kept").await,
        room.chat
            .unshare_thread(&alice, room.thread, &user("kept"), ThreadRole::Editor, None)
            .await,
    ];
    // 後片付けを先にする（検証で落ちてもトリガーを残さない）。
    sqlx::raw_sql(&refusal).execute(&env.pool).await.unwrap();

    for r in results {
        assert_eq!(r.unwrap_err().to_string(), "internal error: share: db");
    }
    for obj in [&folder, &thread] {
        assert!(
            is_editor(&env, &alice, obj, "kept").await,
            "もとの共有は残る"
        );
        assert!(
            !is_editor(&env, &alice, obj, "fresh").await,
            "失敗した付与は残らない"
        );
    }
    assert_eq!(
        rows(&env, &alice, room.folder).await,
        [row("user:kept", "editor")]
    );

    // 失敗の後もロックは残らず、次の付け外しが通る。
    room.unshare(&alice, "kept").await;
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::None);
}

type Hook = Box<dyn FnOnce() -> BoxFuture<'static, Result<(), AuthzError>> + Send>;

/// 本物の OpenFGA に渡しつつ、`folder` のタプルを変えた直後に 1 回だけ `hook` を走らせる。
struct Hooked {
    inner: Arc<dyn AuthzClient>,
    folder: Uuid,
    hook: Mutex<Option<Hook>>,
    /// 真の間、`folder` のタプルを読めなくする。
    unreadable: Arc<AtomicBool>,
    /// `folder` のタプルを外すときから、呼び出しをすべて失敗させる。
    outage: Option<Outage>,
    down: AtomicBool,
    /// 真なら、`folder` のタプルの次の書き込みを効かせずに失敗させる（後から遅れて効く要求の、手前の時点）。
    late: AtomicBool,
}

/// OpenFGA が応えなくなる時点。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Outage {
    /// フォルダのタプルを外す前。
    BeforeFolderRevoke,
    /// フォルダのタプルを外した後。
    AfterFolderRevoke,
}

fn lost_reply() -> AuthzError {
    AuthzError::Unexpected {
        status: 503,
        body: "lost".into(),
    }
}

impl Hooked {
    fn new(
        env: &Env,
        room: &Room,
        hook: impl FnOnce() -> BoxFuture<'static, Result<(), AuthzError>> + Send + 'static,
    ) -> Arc<Self> {
        Arc::new(Hooked {
            inner: env.fga.clone(),
            folder: room.folder,
            hook: Mutex::new(Some(Box::new(hook))),
            unreadable: Arc::default(),
            outage: None,
            down: AtomicBool::new(false),
            late: AtomicBool::new(false),
        })
    }

    /// `id`（会話かフォルダ）のタプルを変えた直後に `hook` を走らせる。
    fn on(
        env: &Env,
        id: Uuid,
        hook: impl FnOnce() -> BoxFuture<'static, Result<(), AuthzError>> + Send + 'static,
    ) -> Arc<Self> {
        Arc::new(Hooked {
            inner: env.fga.clone(),
            folder: id,
            hook: Mutex::new(Some(Box::new(hook))),
            unreadable: Arc::default(),
            outage: None,
            down: AtomicBool::new(false),
            late: AtomicBool::new(false),
        })
    }

    /// `id` のタプルを変えた応答を失わせ、その後は `id` のタプルを読めなくする。
    fn lose_and_blind(env: &Env, id: Uuid) -> Arc<Self> {
        let unreadable = Arc::new(AtomicBool::new(false));
        let blind = unreadable.clone();
        Arc::new(Hooked {
            inner: env.fga.clone(),
            folder: id,
            hook: Mutex::new(Some(Box::new(move || {
                async move {
                    blind.store(true, Ordering::SeqCst);
                    Err(lost_reply())
                }
                .boxed()
            }))),
            unreadable,
            outage: None,
            down: AtomicBool::new(false),
            late: AtomicBool::new(false),
        })
    }

    fn with_outage(env: &Env, room: &Room, outage: Outage) -> Arc<Self> {
        Arc::new(Hooked {
            inner: env.fga.clone(),
            folder: room.folder,
            hook: Mutex::new(None),
            unreadable: Arc::default(),
            outage: Some(outage),
            down: AtomicBool::new(false),
            late: AtomicBool::new(false),
        })
    }

    fn up(&self) -> Result<(), AuthzError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(lost_reply());
        }
        Ok(())
    }

    fn reach(&self, o: &FgaObject, at: Outage) {
        if self.is_folder(o) && self.outage == Some(at) {
            self.down.store(true, Ordering::SeqCst);
        }
    }

    fn is_folder(&self, o: &FgaObject) -> bool {
        o.as_str().contains(&self.folder.to_string())
    }

    async fn after(&self, o: &FgaObject, changed: bool) -> Result<bool, AuthzError> {
        if self.is_folder(o) {
            let hook = self.hook.lock().unwrap().take();
            if let Some(hook) = hook {
                hook().await?;
            }
        }
        Ok(changed)
    }
}

#[async_trait]
impl AuthzClient for Hooked {
    async fn check(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
        c: Consistency,
    ) -> Result<bool, AuthzError> {
        self.up()?;
        self.inner.check(s, r, o, c).await
    }
    async fn write_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.up()?;
        if self.is_folder(o) && self.late.swap(false, Ordering::SeqCst) {
            return Err(lost_reply());
        }
        let changed = self.inner.write_tuple(s, r, o).await?;
        self.after(o, changed).await
    }
    async fn delete_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.reach(o, Outage::BeforeFolderRevoke);
        self.up()?;
        if self.is_folder(o) && self.late.swap(false, Ordering::SeqCst) {
            return Err(lost_reply());
        }
        let changed = self.inner.delete_tuple(s, r, o).await?;
        self.reach(o, Outage::AfterFolderRevoke);
        self.after(o, changed).await
    }
    async fn read_tuples(
        &self,
        o: &FgaObject,
        r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        self.up()?;
        if self.is_folder(o) && self.unreadable.load(Ordering::SeqCst) {
            return Err(lost_reply());
        }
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

async fn chat_with(env: &Env, authz: Arc<Hooked>) -> ChatStore {
    ChatStore::connect(env.pool.clone(), authz, None)
        .await
        .unwrap()
}

/// `id` の共有のロックを持つ（`granted`）か待っている接続。
async fn lock_pids(pool: &PgPool, id: Uuid, granted: bool) -> Vec<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_locks, (SELECT hashtextextended('node_share:' || $1, 0) AS k) key \
         WHERE locktype = 'advisory' AND granted = $2 AND objsubid = 1 \
           AND ((classid::bigint << 32) | objid::bigint) = k \
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .bind(id.to_string())
    .bind(granted)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// `id` の共有のロックを持つ接続を切り、ロックが消えるまで待つ。
async fn cut_lock(pool: &PgPool, id: Uuid) {
    let pids = lock_pids(pool, id, true).await;
    assert_eq!(pids.len(), 1, "ロックを持つ接続があること");
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pids[0])
        .execute(pool)
        .await
        .unwrap();
    for _ in 0..200 {
        if lock_pids(pool, id, true).await.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("ロックが消えませんでした");
}

/// 応答だけ失われた付け外しは、OpenFGA を読み直して結果どおりに確定する。
#[tokio::test]
async fn lost_reply_is_settled_by_reading_back() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let folder = alice.ns().folder(&room.folder.to_string());
    let lose = || Hooked::new(&env, &room, || async { Err(lost_reply()) }.boxed());

    chat_with(&env, lose())
        .await
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap();
    assert!(is_editor(&env, &alice, &folder, "bob").await);
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::Direct);

    chat_with(&env, lose())
        .await
        .unshare_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap();
    assert!(!is_editor(&env, &alice, &folder, "bob").await);
    assert_eq!(rows(&env, &alice, room.folder).await, []);
}

/// 読み直しもできない付与は、付いたものとして一覧と会話の共有相手に出す。会話の削除で両方外れる。
#[tokio::test]
async fn unreadable_grant_is_shown_and_stays_revocable() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let folder = alice.ns().folder(&room.folder.to_string());
    let thread = alice.ns().thread(&room.thread.to_string());

    let authz = Hooked::lose_and_blind(&env, room.folder);
    let failed = chat_with(&env, authz)
        .await
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await;
    assert_eq!(
        failed.unwrap_err().to_string(),
        "internal error: share: authz"
    );
    assert!(is_editor(&env, &alice, &folder, "bob").await);
    assert!(is_editor(&env, &alice, &thread, "bob").await);
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::Direct);

    room.chat
        .delete_thread(&alice, room.thread, None)
        .await
        .unwrap();
    assert!(!is_editor(&env, &alice, &folder, "bob").await);
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::None);
}

/// ロックを持つ接続が切れても、ほかの付け外しが無ければ、会話・フォルダ・写しは変える前に戻る。
#[tokio::test]
async fn lost_lock_restores_the_previous_state() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let folder = alice.ns().folder(&room.folder.to_string());
    let thread = alice.ns().thread(&room.thread.to_string());
    let cut = || {
        let (pool, id) = (env.pool.clone(), room.folder);
        Hooked::new(&env, &room, move || {
            async move {
                cut_lock(&pool, id).await;
                Ok(())
            }
            .boxed()
        })
    };

    chat_with(&env, cut())
        .await
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    for obj in [&folder, &thread] {
        assert!(!is_editor(&env, &alice, obj, "bob").await);
    }
    assert_eq!(rows(&env, &alice, room.folder).await, []);

    room.share(&alice, "bob", ThreadRole::Editor).await;
    chat_with(&env, cut())
        .await
        .unshare_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    for obj in [&folder, &thread] {
        assert!(is_editor(&env, &alice, obj, "bob").await);
    }
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::Direct);
}

/// ドライブの解除の接続が切れた間に会話の解除が成功したら、ドライブの補償は権限を戻さない。
#[tokio::test]
async fn drive_undo_respects_a_later_thread_unshare() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = Arc::new(room(&env, &alice, &alice, true).await);
    room.share(&alice, "bob", ThreadRole::Editor).await;
    let folder = alice.ns().folder(&room.folder.to_string());

    let authz = {
        let (pool, ctx, inner) = (env.pool.clone(), alice.clone(), room.clone());
        Hooked::new(&env, &room, move || {
            async move {
                cut_lock(&pool, inner.folder).await;
                inner.unshare(&ctx, "bob").await;
                Ok(())
            }
            .boxed()
        })
    };
    storage_with(&env, authz)
        .unshare_node(&alice, room.folder, &user("bob"), ShareRole::Editor, None)
        .await
        .unwrap_err();
    assert!(!is_editor(&env, &alice, &folder, "bob").await);
    assert_eq!(rows(&env, &alice, room.folder).await, []);
}

/// 会話の共有の接続が切れた間にドライブの共有が成功したら、会話の補償はフォルダの権限を外さない。
#[tokio::test]
async fn thread_undo_respects_a_later_drive_share() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let folder = alice.ns().folder(&room.folder.to_string());
    let thread = alice.ns().thread(&room.thread.to_string());

    let authz = {
        let (pool, ctx, id) = (env.pool.clone(), alice.clone(), room.folder);
        let drive = storage_with(&env, env.fga.clone());
        Hooked::new(&env, &room, move || {
            async move {
                cut_lock(&pool, id).await;
                drive
                    .share_node(&ctx, id, &user("bob"), ShareRole::Editor, None)
                    .await
                    .unwrap();
                Ok(())
            }
            .boxed()
        })
    };
    chat_with(&env, authz)
        .await
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    assert!(is_editor(&env, &alice, &folder, "bob").await);
    assert!(!is_editor(&env, &alice, &thread, "bob").await);
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::Direct);
}

/// 会話の削除の途中（フォルダの権限を外した直後）に始まった自動の付与は、削除の終わりを待ち、何も付けない。
#[tokio::test]
async fn backfill_during_delete_grants_nothing() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "bob", ThreadRole::Editor).await;
    let folder = alice.ns().folder(&room.folder.to_string());

    let (started, backfill) = tokio::sync::oneshot::channel();
    let authz = {
        let (pool, ctx, chat, thread) = (
            env.pool.clone(),
            alice.clone(),
            room.chat.clone(),
            room.thread,
        );
        Hooked::new(&env, &room, move || {
            async move {
                let task =
                    tokio::spawn(
                        async move { chat.grant_workspace_to_members(&ctx, thread).await },
                    );
                for _ in 0..500 {
                    if !lock_pids(&pool, thread, false).await.is_empty() {
                        break;
                    }
                    assert!(!task.is_finished(), "自動の付与が削除を待つこと");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                started.send(task).unwrap();
                Ok(())
            }
            .boxed()
        })
    };
    chat_with(&env, authz)
        .await
        .delete_thread(&alice, room.thread, None)
        .await
        .unwrap();
    backfill.await.unwrap().await.unwrap().unwrap();
    for id in ["alice", "bob"] {
        assert!(!is_editor(&env, &alice, &folder, id).await, "{id}");
    }
    assert_eq!(rows(&env, &alice, room.folder).await, []);

    // 消した会話はもう共有できない。
    room.chat
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    assert!(!is_editor(&env, &alice, &folder, "bob").await);
}

/// 繰り返し走る自動の付与は、何も変えなければ監査を増やさない。
#[tokio::test]
async fn repeated_backfill_adds_no_audit() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    for _ in 0..3 {
        room.chat
            .grant_workspace_to_members(&alice, room.thread)
            .await
            .unwrap();
    }
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log \
         WHERE tenant_id = $1 AND org = $2 AND object_id = $3 AND action = 'node.share'",
    )
    .bind(alice.tenant_id())
    .bind(alice.org())
    .bind(room.folder.to_string())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(audits, 1);
}

/// 作業フォルダの解除から OpenFGA が応えなくなったら、解除・削除は失敗し、相手は会話の共有相手に残る。
/// OpenFGA が戻ってからやり直すと、会話・フォルダのタプルも写しも残らない。
async fn outage_during_revoke_stays_retryable(delete: bool) {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    for outage in [Outage::BeforeFolderRevoke, Outage::AfterFolderRevoke] {
        let room = room(&env, &alice, &alice, true).await;
        room.share(&alice, "bob", ThreadRole::Editor).await;
        let folder = alice.ns().folder(&room.folder.to_string());
        let thread = alice.ns().thread(&room.thread.to_string());
        let revoke = async |chat: &ChatStore| {
            if delete {
                chat.delete_thread(&alice, room.thread, None).await
            } else {
                chat.unshare_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
                    .await
            }
        };

        let broken = chat_with(&env, Hooked::with_outage(&env, &room, outage)).await;
        revoke(&broken).await.unwrap_err();
        assert!(
            is_editor(&env, &alice, &thread, "bob").await,
            "{outage:?}: 会話の共有相手に残る"
        );

        revoke(&room.chat).await.unwrap();
        for obj in [&folder, &thread] {
            assert!(!is_editor(&env, &alice, obj, "bob").await, "{outage:?}");
        }
        assert_eq!(rows(&env, &alice, room.folder).await, [], "{outage:?}");
    }
}

#[tokio::test]
async fn outage_during_delete_stays_retryable() {
    outage_during_revoke_stays_retryable(true).await;
}

#[tokio::test]
async fn outage_during_unshare_stays_retryable() {
    outage_during_revoke_stays_retryable(false).await;
}

/// 会話の解除の応答だけが失われ、その後の確定にも失敗したら、会話・フォルダ・写しがそろって元に戻る。
#[tokio::test]
async fn lost_thread_revoke_reply_then_failed_commit_restores_both() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "bob", ThreadRole::Editor).await;

    let authz = Hooked::on(&env, room.thread, || async { Err(lost_reply()) }.boxed());
    let refusal = refuse_rows(&env.pool, room.folder).await;
    let failed = chat_with(&env, authz)
        .await
        .unshare_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await;
    sqlx::raw_sql(&refusal).execute(&env.pool).await.unwrap();
    failed.unwrap_err();
    room.assert_access(&env, &alice, "bob", true).await;

    room.unshare(&alice, "bob").await;
    room.assert_access(&env, &alice, "bob", false).await;
}

impl Room {
    /// 会話・フォルダのタプルと、フォルダの写しがそろって `expected`（権限の有無）になっている。
    async fn assert_access(&self, env: &Env, ctx: &AuthContext, id: &str, expected: bool) {
        for obj in [
            ctx.ns().folder(&self.folder.to_string()),
            ctx.ns().thread(&self.thread.to_string()),
        ] {
            assert_eq!(is_editor(env, ctx, &obj, id).await, expected, "{obj:?}");
        }
        let shown = rows(env, ctx, self.folder).await;
        assert_eq!(
            shown.contains(&row(&format!("user:{id}"), "editor")),
            expected
        );
    }
}

/// 会話の解除が反映された後、応答も読み直しも失われたら、解除・削除は失敗するが、フォルダの権限は復活しない。
#[tokio::test]
async fn unreadable_thread_revoke_does_not_revive_the_folder() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    for delete in [false, true] {
        let room = room(&env, &alice, &alice, true).await;
        room.share(&alice, "bob", ThreadRole::Editor).await;
        let chat = chat_with(&env, Hooked::lose_and_blind(&env, room.thread)).await;
        if delete {
            chat.delete_thread(&alice, room.thread, None).await
        } else {
            chat.unshare_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
                .await
        }
        .unwrap_err();
        room.assert_access(&env, &alice, "bob", false).await;
        assert_eq!(state(&env, &alice, room.folder).await, ShareState::None);
        room.chat
            .delete_thread(&alice, room.thread, None)
            .await
            .unwrap();
    }
}

/// もう共有している相手への付け直しで、応答が失われて確定にも失敗しても、もとの共有は残る（会話・フォルダ・ドライブ）。
#[tokio::test]
async fn lost_regrant_reply_then_failed_commit_keeps_the_share() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "bob", ThreadRole::Editor).await;
    for (id, drive) in [
        (room.thread, false),
        (room.folder, false),
        (room.folder, true),
    ] {
        let authz = Hooked::on(&env, id, || async { Err(lost_reply()) }.boxed());
        let refusal = refuse_rows(&env.pool, room.folder).await;
        let failed = if drive {
            storage_with(&env, authz)
                .share_node(&alice, room.folder, &user("bob"), ShareRole::Editor, None)
                .await
                .is_err()
        } else {
            chat_with(&env, authz)
                .await
                .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
                .await
                .is_err()
        };
        sqlx::raw_sql(&refusal).execute(&env.pool).await.unwrap();
        assert!(failed);
        room.assert_access(&env, &alice, "bob", true).await;
    }
}

/// 会話とフォルダのタプルを外した直後に接続が切れ、その間に会話が削除されたら、補償は権限を戻さない。
#[tokio::test]
async fn unshare_undo_respects_a_later_delete() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = Arc::new(room(&env, &alice, &alice, true).await);
    room.share(&alice, "bob", ThreadRole::Editor).await;
    let authz = {
        let (pool, ctx, inner) = (env.pool.clone(), alice.clone(), room.clone());
        Hooked::on(&env, room.thread, move || {
            async move {
                cut_lock(&pool, inner.thread).await;
                inner
                    .chat
                    .delete_thread(&ctx, inner.thread, None)
                    .await
                    .unwrap();
                Ok(())
            }
            .boxed()
        })
    };
    chat_with(&env, authz)
        .await
        .unshare_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    room.assert_access(&env, &alice, "bob", false).await;
}

/// 接続が切れた間に付与が成功し、その後ロックを取り直せなくても、補償は成功した付与を消さない。
#[tokio::test]
async fn undo_without_lock_keeps_a_later_grant() {
    let Some(env) = setup().await else { return };
    for revoke in [false, true] {
        let tenant = format!("ws{}", Uuid::new_v4().simple());
        let alice = make_ctx(&tenant, "acme", "alice");
        env.fga
            .write_tuple(
                &alice.subject(),
                Relation::Member,
                &alice.ns().organization("acme"),
            )
            .await
            .unwrap();
        let room = Arc::new(room(&env, &alice, &alice, true).await);
        if revoke {
            room.share(&alice, "bob", ThreadRole::Editor).await;
        }
        // 撤去と同じロックを持っている間、付け外しのロックは取れない。
        let mut purge = env.pool.acquire().await.unwrap().detach();
        let (send, held) = tokio::sync::oneshot::channel();
        let last = if revoke { room.thread } else { room.folder };
        let authz = {
            let (pool, ctx, inner) = (env.pool.clone(), alice.clone(), room.clone());
            Hooked::on(&env, last, move || {
                async move {
                    cut_lock(&pool, inner.thread).await;
                    inner.share(&ctx, "bob", ThreadRole::Editor).await;
                    sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 118488))")
                        .bind(ctx.tenant_id())
                        .execute(&mut purge)
                        .await
                        .unwrap();
                    let _ = send.send(purge);
                    Ok(())
                }
                .boxed()
            })
        };
        let chat = chat_with(&env, authz).await;
        let bob = user("bob");
        if revoke {
            chat.unshare_thread(&alice, room.thread, &bob, ThreadRole::Editor, None)
                .await
        } else {
            chat.share_thread(&alice, room.thread, &bob, ThreadRole::Editor, None)
                .await
        }
        .unwrap_err();
        drop(held.await.unwrap());
        room.assert_access(&env, &alice, "bob", true).await;
    }
}

/// 会話の持ち主の組織が変わっても、写しとノードの監査は、作業フォルダの組織に書く。
#[tokio::test]
async fn owner_in_another_org_updates_the_folder_org() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let moved = make_ctx(
        "default",
        &format!("org{}", Uuid::new_v4().simple()),
        "alice",
    );

    room.share(&moved, "bob", ThreadRole::Editor).await;
    room.assert_access(&env, &alice, "bob", true).await;
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::Direct);
    room.unshare(&moved, "bob").await;
    room.assert_access(&env, &alice, "bob", false).await;
    assert_eq!(state(&env, &alice, room.folder).await, ShareState::None);

    let audits: Vec<(String, String)> = sqlx::query_as(
        "SELECT org, action FROM audit_log \
         WHERE tenant_id = $1 AND object_id = $2 AND action LIKE 'node.%share' ORDER BY id",
    )
    .bind(alice.tenant_id())
    .bind(room.folder.to_string())
    .fetch_all(&env.pool)
    .await
    .unwrap();
    let org = alice.org();
    assert_eq!(audits, [row(org, "node.share"), row(org, "node.unshare")]);
}

/// 共有のロックを待つリクエストは、共用のプールを占有しない。待っても取れなければ、やり直せる誤りを返す。
#[tokio::test]
async fn lock_waiters_leave_the_pool_free() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let mut holder = env.pool.acquire().await.unwrap().detach();
    sqlx::query("SELECT pg_advisory_lock(hashtextextended('node_share:' || $1, 0))")
        .bind(room.thread.to_string())
        .execute(&mut holder)
        .await
        .unwrap();

    // 待つ数はプール（5 本）より多い。
    let waiters: Vec<_> = (0..12)
        .map(|i| {
            let (chat, ctx, thread) = (room.chat.clone(), alice.clone(), room.thread);
            tokio::spawn(async move {
                chat.share_thread(
                    &ctx,
                    thread,
                    &user(&format!("u{i}")),
                    ThreadRole::Viewer,
                    None,
                )
                .await
            })
        })
        .collect();
    for _ in 0..20 {
        tokio::time::timeout(
            Duration::from_secs(2),
            sqlx::query("SELECT 1").execute(&env.pool),
        )
        .await
        .expect("ほかの処理が接続を取れる")
        .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for waiter in waiters {
        let refused = waiter.await.unwrap().unwrap_err();
        assert!(
            matches!(refused, chat::ChatError::Unavailable(_)),
            "{refused}"
        );
    }
    // ドライブの共有も同じ（Office エディタの `locked` とは別の誤り）。
    sqlx::query("SELECT pg_advisory_lock(hashtextextended('node_share:' || $1, 0))")
        .bind(room.folder.to_string())
        .execute(&mut holder)
        .await
        .unwrap();
    let refused = env
        .service
        .share_node(&alice, room.folder, &user("bob"), ShareRole::Viewer, None)
        .await;
    assert!(
        matches!(refused, Err(storage::StorageError::Busy)),
        "{refused:?}"
    );
    drop(holder);
    room.share(&alice, "bob", ThreadRole::Editor).await;
    room.assert_access(&env, &alice, "bob", true).await;
}

/// 会話の解除の結果が分からないまま確定にも失敗し、行と監査だけが古いまま残っても、会話の削除をやり直すと片付く。
#[tokio::test]
async fn delete_repairs_a_row_left_by_a_failed_revoke() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    for delete in [false, true] {
        let room = room(&env, &alice, &alice, true).await;
        room.share(&alice, "bob", ThreadRole::Editor).await;
        let chat = chat_with(&env, Hooked::lose_and_blind(&env, room.thread)).await;
        let refusal = refuse_rows(&env.pool, room.folder).await;
        let failed = if delete {
            chat.delete_thread(&alice, room.thread, None).await
        } else {
            chat.unshare_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
                .await
        };
        sqlx::raw_sql(&refusal).execute(&env.pool).await.unwrap();
        failed.unwrap_err();
        // 権限は消えたのに、行だけが残っている。
        for obj in [
            alice.ns().folder(&room.folder.to_string()),
            alice.ns().thread(&room.thread.to_string()),
        ] {
            assert!(!is_editor(&env, &alice, &obj, "bob").await);
        }
        assert_eq!(state(&env, &alice, room.folder).await, ShareState::Direct);

        room.chat
            .delete_thread(&alice, room.thread, None)
            .await
            .unwrap();
        assert_eq!(rows(&env, &alice, room.folder).await, []);
        let last: String = sqlx::query_scalar(
            "SELECT action FROM audit_log \
             WHERE tenant_id = $1 AND org = $2 AND object_id = $3 ORDER BY id DESC LIMIT 1",
        )
        .bind(alice.tenant_id())
        .bind(alice.org())
        .bind(room.folder.to_string())
        .fetch_one(&env.pool)
        .await
        .unwrap();
        assert_eq!(last, "node.unshare");
    }
}

/// 待つ上限には、プールの接続を待つ時間も入る。
#[tokio::test]
async fn waiting_for_a_connection_counts_toward_the_limit() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*env.pool.connect_options()).clone())
        .await
        .unwrap();
    let held = pool.acquire().await.unwrap();
    let started = tokio::time::Instant::now();
    let release = async {
        tokio::time::sleep(Duration::from_millis(11_000)).await;
        drop(held);
    };
    let begin = async {
        let session =
            storage::ShareSession::begin(&pool, &env.fga, &alice, vec![Uuid::new_v4()]).await;
        (session.map(|_| ()), started.elapsed())
    };
    let ((refused, waited), ()) = tokio::join!(begin, release);
    assert!(
        matches!(refused, Err(storage::StorageError::Busy)),
        "{refused:?}"
    );
    assert!(waited < Duration::from_millis(10_900), "{waited:?}");
}

/// `node` を引いた文の数。
struct NodeReads(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for NodeReads {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        struct Summary(bool);
        impl tracing::field::Visit for Summary {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "summary" {
                    self.0 |= format!("{value:?}").contains("FROM node ");
                }
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "summary" {
                    self.0 |= value.contains("FROM node ");
                }
            }
        }
        if event.metadata().target() == "sqlx::query" {
            let mut summary = Summary(false);
            event.record(&mut summary);
            if summary.0 {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

/// 作業フォルダの組織と作成者は、相手が何人でも 1 回ずつしか引かない。
#[tokio::test]
async fn folder_is_read_once_for_all_members() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    for i in 0..5 {
        room.share(&alice, &format!("u{i}"), ThreadRole::Editor)
            .await;
    }
    let _ = tracing::subscriber::set_global_default(tracing_subscriber::registry());
    let reads = Arc::new(AtomicUsize::new(0));
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(NodeReads(reads.clone())),
    );
    room.chat
        .grant_workspace_to_members(&alice, room.thread)
        .await
        .unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

/// 会話の共有の接続が切れた間に、自動の付与がその（確定していない）共有を見てフォルダに付けても、補償は両方を外す。
/// 切れるのが会話を変えた後でも、フォルダを変えた後でも同じ。
#[tokio::test]
async fn undone_thread_share_takes_back_the_auto_grant() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    for after_folder in [false, true] {
        let room = Arc::new(room(&env, &alice, &alice, true).await);
        let on = if after_folder {
            room.folder
        } else {
            room.thread
        };
        let authz = {
            let (pool, ctx, inner) = (env.pool.clone(), alice.clone(), room.clone());
            Hooked::on(&env, on, move || {
                async move {
                    cut_lock(&pool, inner.thread).await;
                    inner
                        .chat
                        .grant_workspace_to_members(&ctx, inner.thread)
                        .await
                        .unwrap();
                    Ok(())
                }
                .boxed()
            })
        };
        chat_with(&env, authz)
            .await
            .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
            .await
            .unwrap_err();
        room.assert_access(&env, &alice, "bob", false).await;
        let actions: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM audit_log \
             WHERE tenant_id = $1 AND org = $2 AND object_id = $3 \
               AND metadata -> 'target' ->> 'id' = 'bob' ORDER BY id",
        )
        .bind(alice.tenant_id())
        .bind(alice.org())
        .bind(room.folder.to_string())
        .fetch_all(&env.pool)
        .await
        .unwrap();
        assert_eq!(actions, ["node.share", "node.unshare"], "{after_folder}");
    }
}

/// もとから会話の編集者だった相手への自動の付与は、同じ相手への共有の補償でも外さない。
#[tokio::test]
async fn undo_keeps_the_auto_grant_of_an_existing_editor() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = Arc::new(room(&env, &alice, &alice, false).await);
    room.share(&alice, "bob", ThreadRole::Editor).await;
    room.link(&alice).await;
    let authz = {
        let (pool, ctx, inner) = (env.pool.clone(), alice.clone(), room.clone());
        Hooked::on(&env, room.folder, move || {
            async move {
                cut_lock(&pool, inner.thread).await;
                inner
                    .chat
                    .grant_workspace_to_members(&ctx, inner.thread)
                    .await
                    .unwrap();
                Ok(())
            }
            .boxed()
        })
    };
    chat_with(&env, authz)
        .await
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    room.assert_access(&env, &alice, "bob", true).await;
}

/// 会話の解除が時間切れになり、読み直した後で遅れて効いても、フォルダの権限だけが残らない。
#[tokio::test]
async fn late_thread_revoke_leaves_no_folder_access() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    for delete in [false, true] {
        let room = room(&env, &alice, &alice, true).await;
        room.share(&alice, "bob", ThreadRole::Editor).await;
        let authz = Hooked::on(&env, room.thread, || async { Ok(()) }.boxed());
        authz.late.store(true, Ordering::SeqCst);
        let chat = chat_with(&env, authz).await;
        if delete {
            chat.delete_thread(&alice, room.thread, None).await
        } else {
            chat.unshare_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
                .await
        }
        .unwrap_err();
        let thread = alice.ns().thread(&room.thread.to_string());
        assert!(
            is_editor(&env, &alice, &thread, "bob").await,
            "まだ効いていない"
        );
        env.fga
            .delete_tuple(&alice.ns().user("bob"), Relation::Editor, &thread)
            .await
            .unwrap();
        room.assert_access(&env, &alice, "bob", false).await;
    }
}

/// もう付いている相手への自動の付与は、OpenFGA に書かない。
#[tokio::test]
async fn repeated_backfill_writes_no_tuples() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "bob", ThreadRole::Editor).await;
    let grant = async |chat: &ChatStore| {
        chat.grant_workspace_to_members(&alice, room.thread)
            .await
            .unwrap();
    };
    grant(&room.chat).await;
    let authz = Hooked::on(&env, room.folder, || async { Ok(()) }.boxed());
    grant(&chat_with(&env, authz.clone()).await).await;
    assert!(authz.hook.lock().unwrap().is_some(), "書き込みが無い");
}

/// 相手の多い会話の削除は、分けて確定し、全員を外す。
#[tokio::test]
async fn delete_revokes_many_shares_in_batches() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let thread = alice.ns().thread(&room.thread.to_string());
    for i in 0..60 {
        env.fga
            .write_tuple(
                &alice.ns().user(&format!("u{i}")),
                Relation::Viewer,
                &thread,
            )
            .await
            .unwrap();
    }
    room.chat
        .delete_thread(&alice, room.thread, None)
        .await
        .unwrap();
    let left = env.fga.read_tuples(&thread, None).await.unwrap();
    assert!(left.iter().all(|t| t.relation == "owner"), "{left:?}");
    let (audits, commits): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(DISTINCT xmin::text) FROM audit_log \
         WHERE tenant_id = $1 AND org = $2 AND object_id = $3 AND action = 'thread.unshare'",
    )
    .bind(alice.tenant_id())
    .bind(alice.org())
    .bind(room.thread.to_string())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!((audits, commits), (60, 2));
}

/// 相手の多い自動の付与も、分けて確定する。
#[tokio::test]
async fn auto_grant_commits_in_batches() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let thread = alice.ns().thread(&room.thread.to_string());
    for i in 0..60 {
        env.fga
            .write_tuple(
                &alice.ns().user(&format!("u{i}")),
                Relation::Editor,
                &thread,
            )
            .await
            .unwrap();
    }
    room.chat
        .grant_workspace_to_members(&alice, room.thread)
        .await
        .unwrap();
    let (rows, commits): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(DISTINCT xmin::text) FROM node_direct_share \
         WHERE tenant_id = $1 AND org = $2 AND node_id = $3",
    )
    .bind(alice.tenant_id())
    .bind(alice.org())
    .bind(room.folder)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!((rows, commits), (60, 2));
}

/// 作業フォルダの無い会話を共有した接続が切れた間に、フォルダができて自動の付与が走っても、補償は両方を外す。
#[tokio::test]
async fn undone_thread_share_finds_a_folder_created_meanwhile() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = Arc::new(room(&env, &alice, &alice, false).await);
    let authz = {
        let (pool, ctx, inner) = (env.pool.clone(), alice.clone(), room.clone());
        Hooked::on(&env, room.thread, move || {
            async move {
                cut_lock(&pool, inner.thread).await;
                inner.link(&ctx).await;
                inner
                    .chat
                    .grant_workspace_to_members(&ctx, inner.thread)
                    .await
                    .unwrap();
                Ok(())
            }
            .boxed()
        })
    };
    chat_with(&env, authz)
        .await
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    room.assert_access(&env, &alice, "bob", false).await;
}

/// フォルダへの付与が時間切れになり、後から遅れて効いても、相手は会話の共有相手に出ていて、外せる。
#[tokio::test]
async fn late_folder_grant_stays_visible_in_the_thread() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let authz = Hooked::on(&env, room.folder, || async { Ok(()) }.boxed());
    authz.late.store(true, Ordering::SeqCst);
    chat_with(&env, authz)
        .await
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    let folder = alice.ns().folder(&room.folder.to_string());
    assert!(
        !is_editor(&env, &alice, &folder, "bob").await,
        "まだ効いていない"
    );
    env.fga
        .write_tuple(&alice.ns().user("bob"), Relation::Editor, &folder)
        .await
        .unwrap();
    room.assert_access(&env, &alice, "bob", true).await;
    room.unshare(&alice, "bob").await;
    room.assert_access(&env, &alice, "bob", false).await;
}

/// 会話の解除が遅れて効く間に自動の付与が走り、フォルダの権限だけが残っても、会話の削除が見つけて外す。
/// ドライブで別に共有した相手と、会話の持ち主は残す。
#[tokio::test]
async fn delete_revokes_an_orphaned_folder_grant() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "bob", ThreadRole::Editor).await;
    env.service
        .share_node(&alice, room.folder, &user("carol"), ShareRole::Editor, None)
        .await
        .unwrap();
    let authz = Hooked::on(&env, room.thread, || async { Ok(()) }.boxed());
    authz.late.store(true, Ordering::SeqCst);
    chat_with(&env, authz)
        .await
        .unshare_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    room.chat
        .grant_workspace_to_members(&alice, room.thread)
        .await
        .unwrap();
    let ns = alice.ns();
    env.fga
        .delete_tuple(
            &ns.user("bob"),
            Relation::Editor,
            &ns.thread(&room.thread.to_string()),
        )
        .await
        .unwrap();
    let folder = ns.folder(&room.folder.to_string());
    assert!(
        is_editor(&env, &alice, &folder, "bob").await,
        "権限だけが残っている"
    );

    room.chat
        .delete_thread(&alice, room.thread, None)
        .await
        .unwrap();
    room.assert_access(&env, &alice, "bob", false).await;
    for id in ["alice", "carol"] {
        assert!(is_editor(&env, &alice, &folder, id).await, "{id}");
    }
}

/// 自動の付与が間に入った後、DB へ二度と繋がらなくても、会話の共有相手に出ない相手の権限を残さない（付与・解除）。
#[tokio::test]
async fn undo_without_database_leaves_no_folder_access() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    for revoke in [false, true] {
        let room = Arc::new(room(&env, &alice, &alice, true).await);
        if revoke {
            room.share(&alice, "bob", ThreadRole::Editor).await;
        }
        let pool = PgPoolOptions::new()
            .max_connections(3)
            .connect_with((*env.pool.connect_options()).clone())
            .await
            .unwrap();
        // 付与なら会話を、解除ならフォルダを変えた直後（どちらも、もう片方を変える前）。
        let first = if revoke { room.folder } else { room.thread };
        let authz = {
            let (watch, own) = (env.pool.clone(), pool.clone());
            let (ctx, inner) = (alice.clone(), room.clone());
            Hooked::on(&env, first, move || {
                async move {
                    cut_lock(&watch, inner.thread).await;
                    inner
                        .chat
                        .grant_workspace_to_members(&ctx, inner.thread)
                        .await
                        .unwrap();
                    tokio::spawn(async move { own.close().await });
                    tokio::task::yield_now().await;
                    Ok(())
                }
                .boxed()
            })
        };
        let chat = ChatStore::connect(pool, authz, None).await.unwrap();
        let bob = user("bob");
        if revoke {
            chat.unshare_thread(&alice, room.thread, &bob, ThreadRole::Editor, None)
                .await
        } else {
            chat.share_thread(&alice, room.thread, &bob, ThreadRole::Editor, None)
                .await
        }
        .unwrap_err();
        for obj in [
            alice.ns().folder(&room.folder.to_string()),
            alice.ns().thread(&room.thread.to_string()),
        ] {
            assert!(
                !is_editor(&env, &alice, &obj, "bob").await,
                "revoke={revoke}"
            );
        }
    }
}

/// 解除の途中で接続が切れて自動の付与が入り、会話の解除の応答も読み直しも失われても、フォルダの権限だけが残らない。
#[tokio::test]
async fn uncertain_revoke_after_an_auto_grant_leaves_no_folder_access() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = Arc::new(room(&env, &alice, &alice, true).await);
    room.share(&alice, "bob", ThreadRole::Editor).await;
    let blind = Hooked::lose_and_blind(&env, room.thread);
    let hook: Hook = {
        let (pool, ctx, inner) = (env.pool.clone(), alice.clone(), room.clone());
        Box::new(move || {
            async move {
                cut_lock(&pool, inner.thread).await;
                inner
                    .chat
                    .grant_workspace_to_members(&ctx, inner.thread)
                    .await
                    .unwrap();
                Ok(())
            }
            .boxed()
        })
    };
    let authz = Arc::new(Hooked {
        inner: blind,
        folder: room.folder,
        hook: Mutex::new(Some(hook)),
        unreadable: Arc::default(),
        outage: None,
        down: AtomicBool::new(false),
        late: AtomicBool::new(false),
    });
    chat_with(&env, authz)
        .await
        .unshare_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    room.assert_access(&env, &alice, "bob", false).await;
}

/// 同じフォルダを使う別の会話からの自動の付与は、補償で取り消さない。
#[tokio::test]
async fn undo_keeps_the_auto_grant_of_another_thread() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = Arc::new(room(&env, &alice, &alice, true).await);
    let other = Room {
        chat: room.chat.clone(),
        thread: room
            .chat
            .create_thread(&alice, "別の会話", false, None, None)
            .await
            .unwrap()
            .id,
        folder: room.folder,
    };
    other.share(&alice, "bob", ThreadRole::Editor).await;
    other.link(&alice).await;
    let authz = {
        let (pool, ctx, first) = (env.pool.clone(), alice.clone(), room.clone());
        Hooked::on(&env, room.thread, move || {
            async move {
                cut_lock(&pool, first.thread).await;
                other
                    .chat
                    .grant_workspace_to_members(&ctx, other.thread)
                    .await
                    .unwrap();
                Ok(())
            }
            .boxed()
        })
    };
    chat_with(&env, authz)
        .await
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    let ns = alice.ns();
    let thread = ns.thread(&room.thread.to_string());
    let folder = ns.folder(&room.folder.to_string());
    assert!(!is_editor(&env, &alice, &thread, "bob").await);
    assert!(is_editor(&env, &alice, &folder, "bob").await);
}

/// 時間切れになったフォルダへの付与が、解除の後で遅れて効いても、会話の削除が見つけて外す。
#[tokio::test]
async fn delete_revokes_a_grant_that_landed_after_unshare() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "bob", ThreadRole::Editor).await;
    room.unshare(&alice, "bob").await;
    let folder = alice.ns().folder(&room.folder.to_string());
    env.fga
        .write_tuple(&alice.ns().user("bob"), Relation::Editor, &folder)
        .await
        .unwrap();
    room.chat
        .delete_thread(&alice, room.thread, None)
        .await
        .unwrap();
    room.assert_access(&env, &alice, "bob", false).await;
}

/// 切断中にできたフォルダへの自動の付与は、ロックを取り直せないときの後始末でも外す。
#[tokio::test]
async fn unlocked_undo_finds_a_folder_created_meanwhile() {
    let Some(env) = setup().await else { return };
    let tenant = format!("ws{}", Uuid::new_v4().simple());
    let alice = make_ctx(&tenant, "acme", "alice");
    env.fga
        .write_tuple(
            &alice.subject(),
            Relation::Member,
            &alice.ns().organization("acme"),
        )
        .await
        .unwrap();
    let room = Arc::new(room(&env, &alice, &alice, false).await);
    let mut purge = env.pool.acquire().await.unwrap().detach();
    let (send, held) = tokio::sync::oneshot::channel();
    let authz = {
        let (pool, ctx, inner) = (env.pool.clone(), alice.clone(), room.clone());
        Hooked::on(&env, room.thread, move || {
            async move {
                cut_lock(&pool, inner.thread).await;
                inner.link(&ctx).await;
                inner
                    .chat
                    .grant_workspace_to_members(&ctx, inner.thread)
                    .await
                    .unwrap();
                // 撤去と同じロックを持っている間、付け外しのロックは取れない。
                sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 118488))")
                    .bind(ctx.tenant_id())
                    .execute(&mut purge)
                    .await
                    .unwrap();
                let _ = send.send(purge);
                Ok(())
            }
            .boxed()
        })
    };
    chat_with(&env, authz)
        .await
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await
        .unwrap_err();
    drop(held.await.unwrap());
    for obj in [
        alice.ns().folder(&room.folder.to_string()),
        alice.ns().thread(&room.thread.to_string()),
    ] {
        assert!(!is_editor(&env, &alice, &obj, "bob").await);
    }
}
