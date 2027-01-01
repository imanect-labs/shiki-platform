//! 会話の読み書きと共有は、呼ぶ人の組織の中だけ（design-caveats PIT-45）。
//!
//! 実 Postgres ＋ 実 OpenFGA。OpenFGA の relation を直接付けた状態で、行の組織と `ctx.org()` の一致を確かめる。
//! 同じ組織の人が同じ操作をできることも並べて見る（全部断って緑になるのを防ぐ）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, Relation};
use chat::{ChatError, ChatStore, ThreadRole};
use shiki_testenv::directory::{add_role, add_user};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use storage::ShareTarget;
use uuid::Uuid;

const HOME: &str = "acme";
const AWAY: &str = "beta";
struct Env {
    pool: PgPool,
    fga: Arc<OpenFgaClient>,
    store: ChatStore,
    tenant: String,
}

async fn setup() -> Option<Env> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let Ok(base_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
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
    let fga = OpenFgaClient::connect(
        reqwest::Client::new(),
        &OpenFgaConfig {
            base_url,
            store_name: format!("shiki-chat-org-scope-{}", Uuid::new_v4()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA 接続");
    let fga = Arc::new(fga);
    Some(Env {
        store: ChatStore::connect(pool.clone(), fga.clone(), None)
            .await
            .expect("chat store"),
        pool,
        fga,
        tenant: format!("t-{}", Uuid::new_v4()),
    })
}

impl Env {
    fn ctx(&self, org: &str, user: &str) -> AuthContext {
        AuthContext::new(
            Principal {
                kind: authz::PrincipalKind::User,
                id: user.into(),
                email: None,
                groups: vec![],
                roles: vec![],
                tenant_id: Some(self.tenant.clone()),
            },
            org.into(),
            authz::TenantId::parse(self.tenant.as_str()).unwrap(),
        )
    }

    async fn create(&self, owner: &AuthContext) -> Uuid {
        self.store
            .create_thread(owner, "会話", false, None, None)
            .await
            .expect("create")
            .id
    }

    async fn grant(&self, who: &AuthContext, relation: Relation, id: Uuid) {
        let obj = who.ns().thread(&id.to_string());
        self.fga
            .write_tuple(&who.subject(), relation, &obj)
            .await
            .expect("tuple");
    }

    async fn tuples(&self, owner: &AuthContext, id: Uuid) -> Vec<String> {
        let obj = owner.ns().thread(&id.to_string());
        let mut out: Vec<String> = self
            .fga
            .read_tuples(&obj, None)
            .await
            .unwrap()
            .into_iter()
            .map(|t| format!("{} {}", t.user, t.relation))
            .collect();
        out.sort();
        out
    }
}

#[allow(clippy::needless_pass_by_value)] // 呼ぶ側で await の結果をそのまま渡す。
fn not_found<T: std::fmt::Debug>(what: &str, r: Result<T, ChatError>) {
    assert!(matches!(r, Err(ChatError::NotFound)), "{what}: {r:?}");
}

/// owner の relation があっても組織が違えば、会話を読むことも書くこともできない。同じ組織ならできる。
#[tokio::test]
async fn reads_and_writes_require_the_row_org() {
    let Some(e) = setup().await else { return };
    let s = &e.store;
    let alice = e.ctx(HOME, "alice");
    let (carol, bob) = (e.ctx(HOME, "carol"), e.ctx(AWAY, "bob"));
    add_user(&e.pool, &e.tenant, HOME, "carol").await;
    add_user(&e.pool, &e.tenant, AWAY, "bob").await;
    let id = e.create(&alice).await;
    for who in [&carol, &bob] {
        e.grant(who, Relation::Owner, id).await;
    }
    let post = async |who: &AuthContext| {
        s.post_message(who, id, "こんにちは", &[], None, None, false, &[], None)
            .await
    };
    let to = |id: &str| ShareTarget::User { id: id.into() };

    not_found("get", s.get_thread(&bob, id, None).await);
    not_found("messages", s.get_messages(&bob, id, None).await);
    not_found("post", post(&bob).await);
    not_found("rename", s.rename_thread(&bob, id, "別名", None).await);
    not_found("pin", s.set_thread_pinned(&bob, id, true, None).await);
    not_found("shares", s.list_thread_shares(&bob, id, None).await);
    let viewer = ThreadRole::Viewer;
    not_found(
        "share",
        s.share_thread(&bob, id, &to("bob"), viewer, None).await,
    );
    not_found(
        "unshare",
        s.unshare_thread(&bob, id, &to("bob"), viewer, None).await,
    );
    not_found("delete", s.delete_thread(&bob, id, None).await);

    assert_eq!(s.get_thread(&carol, id, None).await.unwrap().title, "会話");
    assert!(s.get_messages(&carol, id, None).await.unwrap().is_empty());
    post(&carol).await.unwrap();
    s.rename_thread(&carol, id, "別名", None).await.unwrap();
    s.set_thread_pinned(&carol, id, true, None).await.unwrap();
    s.list_thread_shares(&carol, id, None).await.unwrap();
    s.share_thread(&carol, id, &to("carol"), viewer, None)
        .await
        .unwrap();
    s.unshare_thread(&carol, id, &to("carol"), viewer, None)
        .await
        .unwrap();
    s.delete_thread(&carol, id, None).await.unwrap();
}

/// 共有された人も、今の組織で判定する。関係の無い人には今までどおり Forbidden。
#[tokio::test]
async fn access_follows_the_current_org() {
    let Some(e) = setup().await else { return };
    let (alice, carol) = (e.ctx(HOME, "alice"), e.ctx(HOME, "carol"));
    add_user(&e.pool, &e.tenant, HOME, "carol").await;
    let id = e.create(&alice).await;
    let to_carol = ShareTarget::User { id: "carol".into() };
    e.store
        .share_thread(&alice, id, &to_carol, ThreadRole::Editor, None)
        .await
        .unwrap();
    e.store.get_messages(&carol, id, None).await.unwrap();

    let moved = e.ctx(AWAY, "carol");
    not_found("get", e.store.get_thread(&moved, id, None).await);
    not_found("messages", e.store.get_messages(&moved, id, None).await);
    let stranger = e.ctx(AWAY, "dave");
    assert!(matches!(
        e.store.get_thread(&stranger, id, None).await,
        Err(ChatError::Forbidden)
    ));
}

/// 共有できるのは同じ組織の名簿にいる人と部署だけ。断ったときは relation を書かない。解除は名簿を見ない。
#[tokio::test]
async fn share_targets_are_limited_to_the_org_directory() {
    let Some(e) = setup().await else { return };
    let alice = e.ctx(HOME, "alice");
    add_user(&e.pool, &e.tenant, HOME, "carol").await;
    add_role(&e.pool, &e.tenant, HOME, "sales").await;
    add_user(&e.pool, &e.tenant, AWAY, "bob").await;
    add_role(&e.pool, &e.tenant, AWAY, "legal").await;
    let user = |id: &str| ShareTarget::User { id: id.into() };
    let role = |id: &str| ShareTarget::Role { id: id.into() };
    let id = e.create(&alice).await;
    let before = e.tuples(&alice, id).await;
    for target in [
        user("bob"),
        role("legal"),
        user("nobody"),
        role("nowhere"),
        user("a#b"),
    ] {
        for r in [
            ThreadRole::Viewer,
            ThreadRole::Commenter,
            ThreadRole::Editor,
        ] {
            let res = e.store.share_thread(&alice, id, &target, r, None).await;
            assert!(
                matches!(res, Err(ChatError::Invalid(_))),
                "{target:?}: {res:?}"
            );
        }
    }
    assert_eq!(e.tuples(&alice, id).await, before);

    for target in [user("carol"), role("sales")] {
        e.store
            .share_thread(&alice, id, &target, ThreadRole::Viewer, None)
            .await
            .unwrap();
    }
    let shares = e.store.list_thread_shares(&alice, id, None).await.unwrap();
    assert_eq!(shares.len(), 2);
    e.store
        .get_thread(&e.ctx(HOME, "carol"), id, None)
        .await
        .unwrap();

    // 前からある、名簿にいない相手の relation も外せる。
    e.grant(&e.ctx(AWAY, "bob"), Relation::Viewer, id).await;
    for target in [user("bob"), user("carol"), role("sales")] {
        e.store
            .unshare_thread(&alice, id, &target, ThreadRole::Viewer, None)
            .await
            .unwrap();
    }
    assert_eq!(e.tuples(&alice, id).await, before);
}
