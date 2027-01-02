//! 一覧に出す共有の状態（`StorageService::share_states`）の結合テスト。実 Postgres と OpenFGA が必要。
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

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, Relation, TenantId};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::object_store::S3Config;
use storage::{
    GeneralAccessLevel, ObjectStore, S3ObjectStore, ShareRole, ShareState, ShareTarget,
    StorageService,
};
use tracing_subscriber::layer::{Context, SubscriberExt};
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
                store_name: format!("shiki-share-state-it-{}", Uuid::new_v4().simple()),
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
    for id in ["alice", "bob"] {
        shiki_testenv::directory::add_user(&env.pool, &org, &org, id).await;
    }
    shiki_testenv::directory::add_role(&env.pool, &org, &org, "sales").await;
    ctx
}

fn user(id: &str) -> ShareTarget {
    ShareTarget::User { id: id.into() }
}

async fn folder(env: &Env, ctx: &AuthContext, parent: Option<Uuid>, name: &str) -> Uuid {
    env.service
        .create_folder(ctx, parent, name, None)
        .await
        .unwrap()
        .id
}

async fn state(env: &Env, ctx: &AuthContext, id: Uuid) -> ShareState {
    env.service.share_states(ctx, &[id]).await.unwrap()[&id]
}

async fn link(env: &Env, ctx: &AuthContext, node: Uuid, audience: GeneralAccessLevel) -> Uuid {
    env.service
        .create_share_link(
            ctx,
            node,
            audience,
            ShareRole::Viewer,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap()
        .link_id
}

/// 直接の共有（人・部署）があるノードは direct、その配下は inherited、外すとどちらも none に戻る。
/// 自分にも直接の共有があれば、上のフォルダに関わらず direct。
#[tokio::test]
async fn direct_share_is_direct_and_descendants_inherit() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let top = folder(&env, &alice, None, "top").await;
    let mid = folder(&env, &alice, Some(top), "mid").await;
    let leaf = folder(&env, &alice, Some(mid), "leaf").await;
    let other = folder(&env, &alice, None, "other").await;
    let ids = [top, mid, leaf, other];
    let all = async || {
        let states = env.service.share_states(&alice, &ids).await.unwrap();
        ids.map(|id| states[&id])
    };
    use ShareState::{Direct, Inherited, None as Private};
    assert_eq!(all().await, [Private; 4]);

    let dept = ShareTarget::Role { id: "sales".into() };
    for target in [user("bob"), dept] {
        env.service
            .share_node(&alice, top, &target, ShareRole::Viewer, None)
            .await
            .unwrap();
        assert_eq!(all().await, [Direct, Inherited, Inherited, Private]);
        env.service
            .unshare_node(&alice, top, &target, ShareRole::Viewer, None)
            .await
            .unwrap();
        assert_eq!(all().await, [Private; 4]);
    }

    for node in [top, leaf] {
        env.service
            .share_node(&alice, node, &user("bob"), ShareRole::Editor, None)
            .await
            .unwrap();
    }
    assert_eq!(all().await, [Direct, Inherited, Direct, Private]);
}

/// 有効な共有リンクは direct（配下は inherited）。失効・期限切れ・restricted だけなら none。
#[tokio::test]
async fn only_active_open_links_count() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let top = folder(&env, &alice, None, "top").await;
    let child = folder(&env, &alice, Some(top), "child").await;

    link(&env, &alice, top, GeneralAccessLevel::Restricted).await;
    assert_eq!(state(&env, &alice, top).await, ShareState::None);

    let revoked = link(&env, &alice, top, GeneralAccessLevel::Organization).await;
    assert_eq!(state(&env, &alice, top).await, ShareState::Direct);
    assert_eq!(state(&env, &alice, child).await, ShareState::Inherited);
    env.service
        .revoke_share_link(&alice, revoked, None)
        .await
        .unwrap();
    assert_eq!(state(&env, &alice, top).await, ShareState::None);
    assert_eq!(state(&env, &alice, child).await, ShareState::None);

    let expired = link(&env, &alice, top, GeneralAccessLevel::Organization).await;
    for (offset, expected) in [(1, ShareState::Direct), (-1, ShareState::None)] {
        // 過去の期限は API が断るので、行を直接書き換える。
        sqlx::query(
            "UPDATE node_share_link SET expires_at = now() + make_interval(hours => $3) \
             WHERE tenant_id = $1 AND org = $4 AND link_id = $2",
        )
        .bind(alice.tenant_id())
        .bind(expired)
        .bind(offset)
        .bind(alice.org())
        .execute(&env.pool)
        .await
        .unwrap();
        assert_eq!(
            state(&env, &alice, top).await,
            expected,
            "期限 {offset} 時間"
        );
    }
}

/// 作成者本人への共有は数えない。別のテナント・別の org の文脈では状態が見えない。
#[tokio::test]
async fn self_share_and_other_scopes_do_not_count() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let top = folder(&env, &alice, None, "top").await;
    let child = folder(&env, &alice, Some(top), "child").await;
    env.service
        .share_node(&alice, top, &user("alice"), ShareRole::Editor, None)
        .await
        .unwrap();
    assert_eq!(state(&env, &alice, top).await, ShareState::None);
    assert_eq!(state(&env, &alice, child).await, ShareState::None);

    env.service
        .share_node(&alice, top, &user("bob"), ShareRole::Viewer, None)
        .await
        .unwrap();
    assert_eq!(state(&env, &alice, top).await, ShareState::Direct);
    for outsider in [
        make_ctx("other-tenant", alice.org(), "alice"),
        make_ctx(alice.tenant_id(), "other-org", "alice"),
    ] {
        assert_eq!(state(&env, &outsider, top).await, ShareState::None);
    }
}

/// sqlx が発行した文を数える。
struct Statements(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        struct Reads(bool);
        impl tracing::field::Visit for Reads {
            fn record_debug(&mut self, f: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0 |= f.name() == "summary" && format!("{value:?}").contains("SELECT");
                // テナント文脈を付ける文は、判定の問い合わせに数えない。
                self.0 &= !format!("{value:?}").contains("set_config");
            }
        }
        if event.metadata().target() == "sqlx::query" {
            let mut reads = Reads(false);
            event.record(&mut reads);
            if reads.0 {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

/// ノードが何件でも、発行する文は 1 本。空なら 0 本。
#[tokio::test]
async fn one_query_per_page() {
    let Some(env) = setup().await else { return };
    let alice = new_member(&env, "alice").await;
    let top = folder(&env, &alice, None, "top").await;
    env.service
        .share_node(&alice, top, &user("bob"), ShareRole::Viewer, None)
        .await
        .unwrap();
    let mut ids = vec![top];
    for i in 0..12 {
        ids.push(folder(&env, &alice, Some(top), &format!("f{i}")).await);
    }

    // 別のテストのスレッドが先に callsite を踏んでも interest が never で固まらないように、global も置く。
    let _ = tracing::subscriber::set_global_default(tracing_subscriber::registry());
    let count = Arc::new(AtomicUsize::new(0));
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(Statements(count.clone())),
    );
    let states = env.service.share_states(&alice, &ids).await.unwrap();
    assert_eq!(states.len(), 13);
    assert_eq!(count.swap(0, Ordering::SeqCst), 1);
    assert!(env
        .service
        .share_states(&alice, &[])
        .await
        .unwrap()
        .is_empty());
    assert_eq!(count.load(Ordering::SeqCst), 0);
}
