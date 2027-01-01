//! アーティファクトの読み書きと共有は、呼ぶ人の組織の中だけ（design-caveats PIT-45）。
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

use artifact::{ArtifactError, ArtifactKind, ArtifactRole, ArtifactStore, NewArtifact};
use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, Relation};
use serde_json::json;
use shiki_testenv::directory::{add_role, add_user};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use storage::audit::AuditAction;
use storage::ShareTarget;
use uuid::Uuid;

const HOME: &str = "acme";
const AWAY: &str = "beta";
const KINDS: [ArtifactKind; 7] = [
    ArtifactKind::Workflow,
    ArtifactKind::Skill,
    ArtifactKind::MiniApp,
    ArtifactKind::MiniAppCode,
    ArtifactKind::DataView,
    ArtifactKind::Fsm,
    ArtifactKind::Script,
];

struct Env {
    pool: PgPool,
    fga: Arc<OpenFgaClient>,
    store: ArtifactStore,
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
            store_name: format!("shiki-artifact-org-scope-{}", Uuid::new_v4()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA 接続");
    let fga = Arc::new(fga);
    Some(Env {
        store: ArtifactStore::new(pool.clone(), fga.clone()),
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

    async fn create(&self, owner: &AuthContext, kind: ArtifactKind) -> Uuid {
        let input = NewArtifact {
            kind,
            name: format!("{}-{}", kind.as_str(), Uuid::new_v4().simple()),
            body: json!({ "v": 1 }),
        };
        self.store
            .create(owner, input, None)
            .await
            .expect("create")
            .id
    }

    async fn grant(&self, who: &AuthContext, relation: Relation, id: Uuid) {
        let obj = who.ns().artifact(&id.to_string());
        self.fga
            .write_tuple(&who.subject(), relation, &obj)
            .await
            .expect("tuple");
    }

    async fn tuples(&self, owner: &AuthContext, id: Uuid) -> Vec<String> {
        let obj = owner.ns().artifact(&id.to_string());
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
fn not_found<T: std::fmt::Debug>(what: &str, r: Result<T, ArtifactError>) {
    assert!(matches!(r, Err(ArtifactError::NotFound)), "{what}: {r:?}");
}

/// どの種類も、owner の relation があっても組織が違えば、読むことも書くこともできない。同じ組織ならできる。
#[tokio::test]
async fn reads_and_writes_require_the_row_org() {
    let Some(e) = setup().await else { return };
    let s = &e.store;
    let alice = e.ctx(HOME, "alice");
    // 同じ relation を、同じ組織の carol と、別の組織の bob に付ける。
    let (carol, bob) = (e.ctx(HOME, "carol"), e.ctx(AWAY, "bob"));
    for kind in KINDS {
        let id = e.create(&alice, kind).await;
        for who in [&carol, &bob] {
            e.grant(who, Relation::Owner, id).await;
        }
        let name = s.get(&alice, id, None).await.unwrap().name;

        assert!(!s.allows(&bob, id, Relation::Viewer).await.unwrap());
        not_found("get", s.get(&bob, id, None).await);
        not_found("name", s.get_by_name(&bob, kind, &name, None).await);
        not_found("version", s.get_version(&bob, id, 1, None).await);
        not_found("versions", s.list_versions(&bob, id, None).await);
        not_found("shares", s.list_shares(&bob, id, None).await);
        not_found(
            "pinned",
            s.get_version_pinned(&bob, id, 1, kind, "test", None).await,
        );
        not_found(
            "append",
            s.append_version(&bob, id, json!({ "v": 2 }), None, None)
                .await,
        );
        not_found("publish", s.publish(&bob, id, 1, None).await);
        not_found(
            "relation",
            s.require_relation(&bob, id, Relation::Owner, AuditAction::ArtifactDelete, None)
                .await,
        );
        let away = ShareTarget::User { id: "bob".into() };
        not_found(
            "unshare",
            s.unshare(&bob, id, &away, ArtifactRole::Viewer, None).await,
        );
        add_user(&e.pool, &e.tenant, AWAY, "bob").await;
        not_found(
            "share",
            s.share(&bob, id, &away, ArtifactRole::Viewer, None).await,
        );
        not_found("delete", s.delete(&bob, id, None).await);

        // 断った操作は何も変えていない。同じ relation を持つ同じ組織の carol は、全部できる。
        assert!(s.allows(&carol, id, Relation::Viewer).await.unwrap());
        assert_eq!(s.get(&carol, id, None).await.unwrap().current_version, 1);
        s.get_by_name(&carol, kind, &name, None).await.unwrap();
        s.get_version(&carol, id, 1, None).await.unwrap();
        s.get_version_pinned(&carol, id, 1, kind, "test", None)
            .await
            .unwrap();
        assert_eq!(s.list_versions(&carol, id, None).await.unwrap().len(), 1);
        s.list_shares(&carol, id, None).await.unwrap();
        s.append_version(&carol, id, json!({ "v": 2 }), None, None)
            .await
            .unwrap();
        if kind.has_drafts() {
            s.publish(&carol, id, 1, None).await.unwrap();
        }
        s.delete(&carol, id, None).await.unwrap();
    }
}

/// バンドル経由の部品も、バンドルと部品の両方が呼ぶ人の組織にあるときだけ読める。
#[tokio::test]
async fn bundle_parts_require_the_row_org() {
    let Some(e) = setup().await else { return };
    let (alice, bob) = (e.ctx(HOME, "alice"), e.ctx(AWAY, "bob"));
    let app = e.create(&alice, ArtifactKind::MiniApp).await;
    let part = e.create(&alice, ArtifactKind::Workflow).await;
    let away_part = e.create(&bob, ArtifactKind::Workflow).await;
    e.grant(&bob, Relation::Viewer, app).await;
    let pins = [(part, 1), (away_part, 1)];
    let s = &e.store;

    not_found(
        "one",
        s.get_version_via_bundle(&bob, app, part, 1, None).await,
    );
    not_found(
        "many",
        s.get_versions_via_bundle(&bob, app, &pins, "test", None)
            .await,
    );
    not_found(
        "別の組織の部品",
        s.get_version_via_bundle(&alice, app, away_part, 1, None)
            .await,
    );

    s.get_version_via_bundle(&alice, app, part, 1, None)
        .await
        .unwrap();
    let read = s
        .get_versions_via_bundle(&alice, app, &pins, "test", None)
        .await
        .unwrap();
    assert_eq!(read.into_keys().collect::<Vec<_>>(), [(part, 1)]);
}

/// 共有された人も、今の組織で判定する。関係の無い人には今までどおり Forbidden。
#[tokio::test]
async fn access_follows_the_current_org() {
    let Some(e) = setup().await else { return };
    let (alice, carol) = (e.ctx(HOME, "alice"), e.ctx(HOME, "carol"));
    add_user(&e.pool, &e.tenant, HOME, "carol").await;
    let id = e.create(&alice, ArtifactKind::Skill).await;
    let to_carol = ShareTarget::User { id: "carol".into() };
    e.store
        .share(&alice, id, &to_carol, ArtifactRole::Editor, None)
        .await
        .unwrap();
    e.store.get(&carol, id, None).await.unwrap();

    let moved = e.ctx(AWAY, "carol");
    not_found("get", e.store.get(&moved, id, None).await);
    not_found(
        "append",
        e.store
            .append_version(&moved, id, json!({}), None, None)
            .await,
    );
    let stranger = e.ctx(AWAY, "dave");
    assert!(matches!(
        e.store.get(&stranger, id, None).await,
        Err(ArtifactError::Forbidden)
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
    for kind in KINDS {
        let id = e.create(&alice, kind).await;
        let before = e.tuples(&alice, id).await;
        for target in [user("bob"), role("legal"), user("nobody"), role("nowhere")] {
            for r in [ArtifactRole::Viewer, ArtifactRole::Editor] {
                let res = e.store.share(&alice, id, &target, r, None).await;
                assert!(
                    matches!(res, Err(ArtifactError::Invalid(_))),
                    "{target:?}: {res:?}"
                );
            }
        }
        assert_eq!(e.tuples(&alice, id).await, before);

        for target in [user("carol"), role("sales")] {
            e.store
                .share(&alice, id, &target, ArtifactRole::Viewer, None)
                .await
                .unwrap();
        }
        let shares = e.store.list_shares(&alice, id, None).await.unwrap();
        assert_eq!(shares.len(), 2);
        e.store.get(&e.ctx(HOME, "carol"), id, None).await.unwrap();

        // 前からある、名簿にいない相手の relation も外せる。
        e.grant(&e.ctx(AWAY, "bob"), Relation::Viewer, id).await;
        for target in [user("bob"), user("carol"), role("sales")] {
            e.store
                .unshare(&alice, id, &target, ArtifactRole::Viewer, None)
                .await
                .unwrap();
        }
        assert_eq!(e.tuples(&alice, id).await, before);
    }
}
