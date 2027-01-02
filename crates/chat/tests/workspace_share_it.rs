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

use std::sync::Arc;
use std::time::Duration;

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, Relation, TenantId};
use chat::{ChatStore, ThreadRole};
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

/// 新しいテナントと org のメンバー（最上位にフォルダを作れる）。共有の相手（名簿は 1 テナント 1 人 1 組織）も載せる。
async fn new_member(env: &Env, uid: &str) -> AuthContext {
    let org = format!("org{}", Uuid::new_v4().simple());
    let ctx = make_ctx(&org, &org, uid);
    env.fga
        .write_tuple(
            &ctx.subject(),
            Relation::Member,
            &ctx.ns().organization(&org),
        )
        .await
        .unwrap();
    for id in ["bob", "carol", "gone", "in", "out", "drive"] {
        shiki_testenv::directory::add_user(&env.pool, &org, &org, id).await;
    }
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
    let bob = make_ctx(alice.tenant_id(), alice.org(), "bob");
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

/// 写しを合わせられなくても、会話の共有と解除は成功する（写しは表示だけに使う）。次に合わせるときに、逃した分も直る。
#[tokio::test]
async fn failed_sync_does_not_fail_the_share() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "gone", ThreadRole::Editor).await;
    let folder = alice.ns().folder(&room.folder.to_string());

    let refusal = refuse_rows(&env.pool, room.folder).await;
    let share = room
        .chat
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await;
    let unshare = room
        .chat
        .unshare_thread(&alice, room.thread, &user("gone"), ThreadRole::Editor, None)
        .await;
    // 後片付けを先にする（検証で落ちてもトリガーを残さない）。
    sqlx::raw_sql(&refusal).execute(&env.pool).await.unwrap();

    share.unwrap();
    unshare.unwrap();
    assert!(is_editor(&env, &alice, &folder, "bob").await);
    assert!(!is_editor(&env, &alice, &folder, "gone").await);
    assert_eq!(
        rows(&env, &alice, room.folder).await,
        [row("user:gone", "editor")]
    );

    room.share(&alice, "carol", ThreadRole::Editor).await;
    assert_eq!(
        rows(&env, &alice, room.folder).await,
        [row("user:bob", "editor"), row("user:carol", "editor")]
    );
}

/// 会話の監査を書けずに付与を取り消したら、写しにも行は残らない。
#[tokio::test]
async fn failed_share_leaves_no_row() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    let name = format!("ws_audit_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN RAISE EXCEPTION 'refused by test'; END $$; \
         CREATE TRIGGER {name} BEFORE INSERT ON audit_log FOR EACH ROW \
           WHEN (NEW.object_id = '{}' AND NEW.action = 'thread.share') EXECUTE FUNCTION {name}();",
        room.thread
    ))
    .execute(&env.pool)
    .await
    .unwrap();
    let share = room
        .chat
        .share_thread(&alice, room.thread, &user("bob"), ThreadRole::Editor, None)
        .await;
    sqlx::raw_sql(&format!("DROP FUNCTION {name}() CASCADE"))
        .execute(&env.pool)
        .await
        .unwrap();
    share.unwrap_err();
    let folder = alice.ns().folder(&room.folder.to_string());
    assert!(!is_editor(&env, &alice, &folder, "bob").await);
    assert_eq!(rows(&env, &alice, room.folder).await, []);
}

/// 同時の共有・解除・ドライブの共有が重なっても、終わった後の写しは OpenFGA のタプルと同じになる。
#[tokio::test]
async fn concurrent_changes_settle_on_the_tuples() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "out", ThreadRole::Editor).await;
    let drive = async {
        env.service
            .share_node(&alice, room.folder, &user("drive"), ShareRole::Viewer, None)
            .await
            .unwrap();
    };
    tokio::join!(
        room.share(&alice, "in", ThreadRole::Editor),
        room.unshare(&alice, "out"),
        drive,
    );
    assert_eq!(
        rows(&env, &alice, room.folder).await,
        [row("user:drive", "viewer"), row("user:in", "editor")]
    );
}

/// 会話の削除は、写しを合わせる前に確定する（合わせている間に、消す会話を共有し直せない）。合わせられなくても成功する。
#[tokio::test]
async fn delete_commits_before_the_sync() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let room = room(&env, &alice, &alice, true).await;
    room.share(&alice, "bob", ThreadRole::Editor).await;

    // ドライブの付け外しと同じロックを持ち、写しを合わせる処理を待たせる。
    let mut lock = env.pool.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(hashtextextended('node_share:' || $1, 0))")
        .bind(room.folder.to_string())
        .execute(&mut *lock)
        .await
        .unwrap();
    let chat = room.chat.clone();
    let (ctx, thread) = (alice.clone(), room.thread);
    let delete = tokio::spawn(async move { chat.delete_thread(&ctx, thread, None).await });
    let mut deleted = false;
    for _ in 0..100 {
        deleted = sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM thread WHERE id = $1")
            .bind(room.thread)
            .fetch_one(&env.pool)
            .await
            .unwrap();
        if deleted {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let waiting = !delete.is_finished();
    sqlx::query("SELECT pg_advisory_unlock(hashtextextended('node_share:' || $1, 0))")
        .bind(room.folder.to_string())
        .execute(&mut *lock)
        .await
        .unwrap();
    assert!(deleted && waiting);
    delete.await.unwrap().unwrap();
    assert_eq!(rows(&env, &alice, room.folder).await, []);
}
