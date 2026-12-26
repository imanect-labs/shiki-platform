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

use std::sync::atomic::{AtomicBool, Ordering};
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

/// 写しの書き込みに失敗したら、作業フォルダと会話のタプルを、実際に変えた分だけ戻す。
#[tokio::test]
async fn failed_mirror_undoes_only_real_changes() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "kept", ThreadRole::Editor).await;
    let folder = alice.ns().folder(&room.folder.to_string());
    let thread = alice.ns().thread(&room.thread.to_string());

    // このフォルダの行の追加・削除だけを失敗させる。
    let name = format!("ws_refuse_{}", Uuid::new_v4().simple());
    let node = room.folder;
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN RAISE EXCEPTION 'refused by test'; END $$; \
         CREATE TRIGGER {name}_i BEFORE INSERT ON node_direct_share FOR EACH ROW \
           WHEN (NEW.node_id::text = '{node}') EXECUTE FUNCTION {name}(); \
         CREATE TRIGGER {name}_d BEFORE DELETE ON node_direct_share FOR EACH ROW \
           WHEN (OLD.node_id::text = '{node}') EXECUTE FUNCTION {name}();"
    ))
    .execute(&env.pool)
    .await
    .unwrap();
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
    sqlx::raw_sql(&format!("DROP FUNCTION {name}() CASCADE"))
        .execute(&env.pool)
        .await
        .unwrap();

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
    /// `folder` のタプルを読めなくする。
    unreadable: AtomicBool,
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
            unreadable: AtomicBool::new(false),
        })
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
        self.inner.check(s, r, o, c).await
    }
    async fn write_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        let changed = self.inner.write_tuple(s, r, o).await?;
        self.after(o, changed).await
    }
    async fn delete_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        let changed = self.inner.delete_tuple(s, r, o).await?;
        self.after(o, changed).await
    }
    async fn read_tuples(
        &self,
        o: &FgaObject,
        r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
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

    let authz = Hooked::new(&env, &room, || async { Err(lost_reply()) }.boxed());
    authz.unreadable.store(true, Ordering::SeqCst);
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
