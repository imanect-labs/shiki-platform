//! ストアからのアプリの導入申請（`InstallService::request_install` ほか・#1482）の結合テスト。
//!
//! 実 Postgres（`STORAGE_TEST_DATABASE_URL`）と実 OpenFGA（`OPENFGA_TEST_URL`）。判断できる人は、アプリの
//! アーティファクトを作ったときに張られる owner の relation だけで決める（モデルは変えない）。
//!
//! - 組織のメンバーは申請でき、申請中に重ねて申請すると同じ申請が返る（行も監査も増えない）
//! - 受信箱と件数はアプリの持ち主にだけ出る。持ち主でない人の判断は 403 で deny を監査に残す
//! - 承認はその場で同意インストールし、申請した人の未読になる。見たら未読から外れる。2 回目の判断は 409
//! - 入っているアプリ・取り下げた版は申請できない。却下はコメントが申請した人に見える
//! - 取り下げは申請した本人だけ（他人には在ることも明かさない）。決まった申請は取り下げられない
//! - ほかの組織からは申請も読み出しもできない

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::large_futures
)]

use std::sync::Arc;

use app_platform::{
    AppPlatformError, InstallDecision, InstallRequestStatus, InstallService, MiniAppCodeStore,
    MiniAppManifest, Registry, RegistryEntry, TrustTier, ALREADY_DECIDED, ALREADY_INSTALLED,
};
use artifact::ArtifactStore;
use async_trait::async_trait;
use authz::{
    client::{OpenFgaClient, OpenFgaConfig},
    AuthContext, AuthzClient, Principal, Relation,
};
use data::{DataStore, RefResolver};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

#[path = "../../gui/tests/common/mod.rs"]
mod common;

struct AnyRef;
#[async_trait]
impl RefResolver for AnyRef {
    async fn user_exists(&self, _: &AuthContext, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    async fn role_exists(&self, _: &AuthContext, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    async fn file_readable(&self, _: &AuthContext, _: Uuid) -> Result<bool, String> {
        Ok(false)
    }
}

struct Env {
    pool: PgPool,
    authz: Arc<dyn AuthzClient>,
    code: Arc<MiniAppCodeStore>,
    installs: InstallService,
}

async fn setup() -> Option<Env> {
    let db_url = shiki_testenv::var("STORAGE_TEST_DATABASE_URL")
        .ok()
        .or_else(|| {
            eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
            None
        })?;
    let fga_url = shiki_testenv::var("OPENFGA_TEST_URL").ok().or_else(|| {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        None
    })?;
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("pg");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migrate");
    let fga = OpenFgaClient::connect(
        reqwest::Client::new(),
        &OpenFgaConfig {
            base_url: fga_url,
            store_name: format!("install-request-it-{}", Uuid::new_v4()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA へ接続");
    let authz: Arc<dyn AuthzClient> = Arc::new(fga);
    let artifacts = Arc::new(ArtifactStore::new(pool.clone(), authz.clone()));
    let code = Arc::new(MiniAppCodeStore::new(
        Arc::clone(&artifacts),
        Registry::new(pool.clone()),
    ));
    let installs = InstallService::new(
        pool.clone(),
        Registry::new(pool.clone()),
        Arc::clone(&code),
        Arc::new(DataStore::new(
            pool.clone(),
            authz.clone(),
            Arc::new(AnyRef),
        )),
        authz.clone(),
        None,
        vec![],
    );
    Some(Env {
        pool,
        authz,
        code,
        installs,
    })
}

fn ctx(tenant: &str, org: &str, user: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: user.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        org.into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

async fn join(env: &Env, c: &AuthContext) {
    env.authz
        .write_tuple(
            &c.subject(),
            Relation::Member,
            &c.ns().organization(c.org()),
        )
        .await
        .expect("組織のタプル");
}

/// テーブルも画面も持たないコードアプリを作って 1.0.0 を公開する（呼ぶ人がアプリの持ち主になる）。
async fn publish(env: &Env, c: &AuthContext, name: &str) -> (Uuid, RegistryEntry) {
    let manifest = MiniAppManifest {
        name: name.into(),
        version: "1.0.0".into(),
        description: "申請のテスト".into(),
        requested_scopes: vec!["data.read".into(), "data.write".into()],
        tools: vec![],
        tables: vec![],
        workflows: vec![],
        budget: app_platform::Budget::default(),
        frontend: None,
        server: None,
        trust_tier: TrustTier::InHouse,
    };
    let id = env.code.create(c, &manifest, None).await.expect("create");
    let entry = env
        .code
        .publish(c, id, None, None, None)
        .await
        .expect("publish");
    (id, entry)
}

fn approve(scopes: &[&str]) -> InstallDecision {
    InstallDecision::Approve {
        granted_scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
        viewer_roles: vec![],
        editor_roles: vec![],
        submitter_roles: vec![],
    }
}

/// テナントの監査の行（action・actor・decision・object_id）。
async fn audit(pool: &PgPool, tenant: &str) -> Vec<(String, String, String, String)> {
    sqlx::query_as(
        "SELECT action, actor, decision, object_id FROM audit_log \
         WHERE tenant_id = $1 AND action LIKE 'app.install_request%' ORDER BY id",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .expect("監査の行")
}

async fn run_then_purge<F: std::future::Future<Output = ()>>(pool: &PgPool, tenant: &str, body: F) {
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(body)).await;
    common::purge_tenant_rows(pool, tenant).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// 承認のあと: 申請した人の未読になり見たら外れる・入っているアプリはもう申請できない・決まった申請は取り下げられない。
async fn after_approval(env: &Env, bob: &AuthContext, carol: &AuthContext, req_id: Uuid) {
    // 申請した人の未読になり、見たら外れる（2 回目は何も変えない）。
    let counts = env.installs.install_request_counts(bob).await.unwrap();
    assert_eq!(counts.mine_unseen, 1);
    // 見せていない ID（ほかの申請）を渡しても外れない。
    assert_eq!(
        env.installs
            .mark_install_requests_seen(bob, &[Uuid::new_v4()])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        env.installs
            .mark_install_requests_seen(bob, &[])
            .await
            .unwrap(),
        0
    );
    // 申請した本人でない人が ID を渡しても外れない。
    assert_eq!(
        env.installs
            .mark_install_requests_seen(carol, &[req_id])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        env.installs
            .mark_install_requests_seen(bob, &[req_id])
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        env.installs
            .mark_install_requests_seen(bob, &[req_id])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        env.installs
            .install_request_counts(bob)
            .await
            .unwrap()
            .mine_unseen,
        0
    );
    assert!(env.installs.my_install_requests(bob).await.unwrap()[0].seen);

    // 入っているアプリはもう申請できない。決まった申請は取り下げられない。
    let installed_again = env
        .installs
        .request_install(carol, "store-app", "1.0.0", "", None)
        .await;
    assert!(
        matches!(&installed_again, Err(AppPlatformError::Conflict(m)) if m == ALREADY_INSTALLED),
        "{installed_again:?}"
    );
    let late = env
        .installs
        .withdraw_install_request(bob, req_id, None)
        .await;
    assert!(
        matches!(&late, Err(AppPlatformError::Conflict(m)) if m == ALREADY_DECIDED),
        "{late:?}"
    );
}

/// 申請 → 持ち主の受信箱 → 持ち主でない人の判断は 403 → 承認（同意インストール）→ 未読 → 既読 → 申請し直せない。
#[tokio::test]
async fn request_then_owner_approves_and_requester_is_notified() {
    let Some(env) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let alice = ctx(&tenant, "acme", "alice");
    let bob = ctx(&tenant, "acme", "bob");
    let carol = ctx(&tenant, "acme", "carol");
    let body = async {
        for c in [&alice, &bob, &carol] {
            join(&env, c).await;
        }
        let (app, _) = publish(&env, &alice, "store-app").await;

        // bob が申請する。理由の前後の空白は落とす。申請中に重ねると同じ申請が返る。
        let req = env
            .installs
            .request_install(
                &bob,
                "store-app",
                "1.0.0",
                "  経理で使いたい \n",
                Some("t1"),
            )
            .await
            .expect("申請");
        assert_eq!(req.status, InstallRequestStatus::Pending);
        assert_eq!(req.reason, "経理で使いたい");
        assert_eq!(req.app_id, app);
        assert_eq!(req.requested_by, "bob");
        assert!(!req.seen);
        let again = env
            .installs
            .request_install(&bob, "store-app", "1.0.0", "もう一度", None)
            .await
            .expect("重ねた申請");
        assert_eq!(again.id, req.id);
        assert_eq!(again.reason, "経理で使いたい");
        assert_eq!(
            env.installs.my_install_requests(&bob).await.unwrap().len(),
            1
        );

        // 受信箱と件数はアプリの持ち主（alice）にだけ出る。
        let inbox = env.installs.install_request_inbox(&alice).await.unwrap();
        assert_eq!(inbox.iter().map(|r| r.id).collect::<Vec<_>>(), [req.id]);
        assert!(env
            .installs
            .install_request_inbox(&carol)
            .await
            .unwrap()
            .is_empty());
        let counts = env.installs.install_request_counts(&alice).await.unwrap();
        assert_eq!((counts.inbox_pending, counts.mine_unseen), (1, 0));
        let counts = env.installs.install_request_counts(&bob).await.unwrap();
        assert_eq!((counts.inbox_pending, counts.mine_unseen), (0, 0));

        // 持ち主でない人（carol）の判断は 403。決めず、deny を残す。
        let refused = env
            .installs
            .decide_install_request(&carol, req.id, approve(&["data.read"]), "", None)
            .await;
        assert!(
            matches!(refused, Err(AppPlatformError::Forbidden)),
            "{refused:?}"
        );

        // 持ち主が承認する（チェックした権限だけを付けて、その場でインストールする）。
        let decided = env
            .installs
            .decide_install_request(
                &alice,
                req.id,
                approve(&["data.read"]),
                " どうぞ ",
                Some("t2"),
            )
            .await
            .expect("承認");
        assert_eq!(decided.status, InstallRequestStatus::Approved);
        assert_eq!(decided.decided_by.as_deref(), Some("alice"));
        assert_eq!(decided.decision_comment, "どうぞ");
        let installed = env
            .installs
            .installations()
            .resolve_active_by_app(&tenant, app)
            .await
            .unwrap()
            .expect("承認でインストールされる");
        assert_eq!(installed.granted_scopes, ["data.read"]);

        // 2 回目の判断は 409。受信箱から外れる。
        let twice = env
            .installs
            .decide_install_request(&alice, req.id, InstallDecision::Reject, "", None)
            .await;
        assert!(
            matches!(&twice, Err(AppPlatformError::Conflict(m)) if m == ALREADY_DECIDED),
            "{twice:?}"
        );
        assert!(env
            .installs
            .install_request_inbox(&alice)
            .await
            .unwrap()
            .is_empty());

        after_approval(&env, &bob, &carol, req.id).await;

        // 監査: 申請（allow）・carol の deny・承認（allow）。重ねた申請は残さない。
        let rows = audit(&env.pool, &tenant).await;
        let app_id = app.to_string();
        assert_eq!(
            rows,
            [
                (
                    "app.install_request".into(),
                    "bob".into(),
                    "allow".into(),
                    app_id.clone()
                ),
                (
                    "app.install_request.decide".into(),
                    "carol".into(),
                    "deny".into(),
                    app_id.clone()
                ),
                (
                    "app.install_request.decide".into(),
                    "alice".into(),
                    "allow".into(),
                    app_id
                ),
            ]
        );
    };
    run_then_purge(&env.pool, &tenant, body).await;
}

/// 却下のコメントが申請した人に見える・取り下げは本人だけ・取り下げた版や長すぎる理由・ほかの組織は断る。
#[tokio::test]
async fn reject_withdraw_and_refusals() {
    let Some(env) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let alice = ctx(&tenant, "acme", "alice");
    let bob = ctx(&tenant, "acme", "bob");
    let carol = ctx(&tenant, "acme", "carol");
    let other_org = ctx(&tenant, "other", "dave");
    let body = async {
        for c in [&alice, &bob, &carol, &other_org] {
            join(&env, c).await;
        }
        publish(&env, &alice, "reject-app").await;
        let (_, yanked_entry) = publish(&env, &alice, "yanked-app").await;

        // 却下: 入れずに閉じ、コメントは申請した人に見える。
        let req = env
            .installs
            .request_install(&bob, "reject-app", "1.0.0", "", None)
            .await
            .unwrap();
        let rejected = env
            .installs
            .decide_install_request(
                &alice,
                req.id,
                InstallDecision::Reject,
                "今期は見送ります",
                None,
            )
            .await
            .unwrap();
        assert_eq!(rejected.status, InstallRequestStatus::Rejected);
        let mine = env.installs.my_install_requests(&bob).await.unwrap();
        assert_eq!(mine[0].decision_comment, "今期は見送ります");
        assert_eq!(
            env.installs
                .install_request_counts(&bob)
                .await
                .unwrap()
                .mine_unseen,
            1
        );

        // 却下の後は申請し直せる（決まった申請は履歴に残る）。取り下げは本人だけで、他人には在ることも明かさない。
        let retry = env
            .installs
            .request_install(&bob, "reject-app", "1.0.0", "やはり使いたい", None)
            .await
            .unwrap();
        assert_ne!(retry.id, req.id);
        let not_mine = env
            .installs
            .withdraw_install_request(&carol, retry.id, None)
            .await;
        assert!(
            matches!(not_mine, Err(AppPlatformError::NotFound)),
            "{not_mine:?}"
        );
        let withdrawn = env
            .installs
            .withdraw_install_request(&bob, retry.id, None)
            .await
            .unwrap();
        assert_eq!(withdrawn.status, InstallRequestStatus::Withdrawn);
        assert!(env
            .installs
            .install_request_inbox(&alice)
            .await
            .unwrap()
            .is_empty());

        // ほかの組織の人には、申請も読み出しもできない。
        let elsewhere = env
            .installs
            .request_install(&other_org, "reject-app", "1.0.0", "", None)
            .await;
        assert!(
            matches!(elsewhere, Err(AppPlatformError::NotFound)),
            "{elsewhere:?}"
        );
        let peek = env
            .installs
            .withdraw_install_request(&other_org, req.id, None)
            .await;
        assert!(matches!(peek, Err(AppPlatformError::NotFound)), "{peek:?}");
        let decide_elsewhere = env
            .installs
            .decide_install_request(&other_org, req.id, InstallDecision::Reject, "", None)
            .await;
        assert!(
            matches!(decide_elsewhere, Err(AppPlatformError::NotFound)),
            "{decide_elsewhere:?}"
        );

        // 長すぎる理由と、無い版・取り下げた版は断る。
        let long = "あ".repeat(app_platform::MAX_REQUEST_TEXT + 1);
        let too_long = env
            .installs
            .request_install(&bob, "reject-app", "1.0.0", &long, None)
            .await;
        assert!(
            matches!(too_long, Err(AppPlatformError::Invalid(_))),
            "{too_long:?}"
        );
        let missing = env
            .installs
            .request_install(&bob, "reject-app", "9.9.9", "", None)
            .await;
        assert!(
            matches!(missing, Err(AppPlatformError::NotFound)),
            "{missing:?}"
        );
        env.installs
            .yank(&alice, yanked_entry.id, None)
            .await
            .expect("取り下げ");
        let yanked = env
            .installs
            .request_install(&bob, "yanked-app", "1.0.0", "", None)
            .await;
        assert!(
            matches!(yanked, Err(AppPlatformError::Conflict(_))),
            "{yanked:?}"
        );

        // ストアの掲載情報: 持ち主でない組織の人にも、publish の時点の説明・権限が見える（マニフェストの viewer で
        // なくてよい）。取り下げた版は出さず、ほかの組織には見えない。
        let listings = env.installs.app_listings(&bob).await.expect("掲載情報");
        assert_eq!(listings.len(), 1, "{listings:?}");
        let body = &listings[0].body;
        assert_eq!(body.description, "申請のテスト");
        assert_eq!(body.requested_scopes, ["data.read", "data.write"]);
        assert!(body.tables.is_empty());
        assert!(env
            .installs
            .app_listings(&other_org)
            .await
            .expect("ほかの組織")
            .is_empty());
    };
    run_then_purge(&env.pool, &tenant, body).await;
}

/// 承認は同じアプリのほかの申請中もまとめて閉じる・取り下げは監査に残る・決まった申請でも持ち主でない人には 403・
/// 承認と取り下げが重なっても「入ったのに取り下げ」「取り下げたのに入った」にならない。
#[tokio::test]
async fn approval_closes_siblings_and_races_with_withdraw() {
    let Some(env) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let alice = ctx(&tenant, "acme", "alice");
    let bob = ctx(&tenant, "acme", "bob");
    let carol = ctx(&tenant, "acme", "carol");
    let body = async {
        for c in [&alice, &bob, &carol] {
            join(&env, c).await;
        }
        let (app, _) = publish(&env, &alice, "shared-app").await;
        let by_bob = env
            .installs
            .request_install(&bob, "shared-app", "1.0.0", "", None)
            .await
            .unwrap();
        let by_carol = env
            .installs
            .request_install(&carol, "shared-app", "1.0.0", "", None)
            .await
            .unwrap();
        assert_eq!(by_bob.artifact_version, 1);
        assert_eq!(
            env.installs
                .install_request_inbox(&alice)
                .await
                .unwrap()
                .len(),
            2
        );

        // bob の申請を承認すると、carol の申請も承認に閉じ、受信箱が空になり、carol にも結果が届く。
        env.installs
            .decide_install_request(&alice, by_bob.id, approve(&["data.read"]), "", None)
            .await
            .expect("承認");
        assert!(env
            .installs
            .install_request_inbox(&alice)
            .await
            .unwrap()
            .is_empty());
        let carols = env.installs.my_install_requests(&carol).await.unwrap();
        assert_eq!(carols[0].id, by_carol.id);
        assert_eq!(carols[0].status, InstallRequestStatus::Approved);
        assert_eq!(
            env.installs
                .install_request_counts(&carol)
                .await
                .unwrap()
                .mine_unseen,
            1
        );

        // 決まった申請でも、持ち主でない人には 409 ではなく 403（判断できる人かを先に確かめる）。
        let refused = env
            .installs
            .decide_install_request(&carol, by_carol.id, InstallDecision::Reject, "", None)
            .await;
        assert!(
            matches!(refused, Err(AppPlatformError::Forbidden)),
            "{refused:?}"
        );

        // 承認と取り下げを同時に走らせる: どちらか片方だけが決まり、入ったかどうかと状態が食い違わない。
        let (other, _) = publish(&env, &alice, "race-app").await;
        let req = env
            .installs
            .request_install(&bob, "race-app", "1.0.0", "", None)
            .await
            .unwrap();
        let (decided, withdrawn) = tokio::join!(
            env.installs
                .decide_install_request(&alice, req.id, approve(&["data.read"]), "", None),
            env.installs.withdraw_install_request(&bob, req.id, None),
        );
        assert!(
            decided.is_ok() != withdrawn.is_ok(),
            "{decided:?} {withdrawn:?}"
        );
        let installed = env
            .installs
            .installations()
            .resolve_active_by_app(&tenant, other)
            .await
            .unwrap()
            .is_some();
        let status = env.installs.my_install_requests(&bob).await.unwrap()[0].status;
        assert_eq!(
            installed,
            status == InstallRequestStatus::Approved,
            "installed={installed} status={status:?}"
        );

        // 監査: 申請 2 件・承認 2 件（carol の分は bob の申請と一緒に閉じた）・carol の deny。取り下げは別の行。
        let rows = audit(&env.pool, &tenant).await;
        let app_id = app.to_string();
        assert_eq!(
            rows.iter()
                .filter(|(a, _, d, o)| a == "app.install_request.decide"
                    && d == "allow"
                    && *o == app_id)
                .count(),
            2,
            "{rows:?}"
        );
        assert!(rows
            .iter()
            .any(|(a, who, d, _)| a == "app.install_request.decide"
                && who == "carol"
                && d == "deny"));
        if withdrawn.is_ok() {
            assert!(rows
                .iter()
                .any(|(a, who, _, _)| a == "app.install_request.withdraw" && who == "bob"));
        }
    };
    run_then_purge(&env.pool, &tenant, body).await;
}
