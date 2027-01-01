//! 定期の照合で組織から外れた人の、パスワード付き共有リンクで付いた権限が片付くこと（#395・PIT-53）を確かめる。
//! 片付けの後は、文書を開くほかの経路（Office・共同編集）の権限の確認も断る。
//!
//! 実 Postgres と OpenFGA が要る（`STORAGE_TEST_DATABASE_URL`・`OPENFGA_TEST_URL`）。Keycloak は試しのもの（誰もグループを
//! 持たない）。ログインとセッションの更新からの片付けは `tests/auth_flow.rs`・`tests/http.rs` が見る。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::large_futures,
    clippy::too_many_lines
)]

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{
    AuthContext, AuthzClient, Consistency, GroupLayout, Principal, PrincipalKind, Relation,
    TenantId,
};
use axum::{body::Body, http::Request, http::StatusCode};
use storage::audit::AuditRecorder;
use storage::{DirectoryEntry, DirectoryStore, GeneralAccessLevel, ShareRole};
use tower::ServiceExt as _;
use uuid::Uuid;

use super::gateway_fixture::{metadata_storage, NoRefs};
use super::membership_audit::{MembershipSource, RECONCILE_ACTOR};
use super::membership_audit_tests::{mock_auth, test_pool};
use super::membership_reconcile_tests::mock_keycloak;
use super::org_member::{release_link_grants, sync_org_member_audited};
use crate::keycloak_admin::KeycloakAdmin;
use crate::membership_reconcile::{reconcile_page, release_left, ReconcileDeps, ReconcileReport};

const PASSWORD: &str = "pw-12345";

fn ctx(tenant: &str, id: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: PrincipalKind::User,
            id: id.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        TenantId::parse(tenant).unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconcile_releases_link_grants_and_every_surface_denies() {
    let (Ok(db_url), Ok(fga_url)) = (
        shiki_testenv::var("STORAGE_TEST_DATABASE_URL"),
        shiki_testenv::var("OPENFGA_TEST_URL"),
    ) else {
        eprintln!("STORAGE_TEST_DATABASE_URL・OPENFGA_TEST_URL のどちらかが無いためスキップ");
        return;
    };
    let pool = test_pool(&db_url).await;
    let fga = OpenFgaClient::connect(
        reqwest::Client::new(),
        &OpenFgaConfig {
            base_url: fga_url.clone(),
            store_name: format!("link-grant-release-{}", Uuid::new_v4()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA");
    let store_id = fga.store_id().to_string();
    let authz: Arc<dyn AuthzClient> = Arc::new(fga);
    let storage = metadata_storage(&pool, &authz);
    let tenant = format!("t-lgr-{}", Uuid::new_v4().simple());
    let (owner, bob) = (ctx(&tenant, "owner"), ctx(&tenant, "bob"));
    // 試しの Keycloak が所属を返せない人（`bad-` は 500）。
    let unreadable = ctx(&tenant, "bad-dave");
    let org = bob.ns().organization("acme");
    for c in [&owner, &unreadable, &bob] {
        authz
            .write_tuple(&c.subject(), Relation::Member, &org)
            .await
            .unwrap();
    }
    // 解錠の判定は低い整合で読むので、見えるまで待つ。
    for _ in 0..200 {
        if authz
            .check(
                &bob.subject(),
                Relation::Member,
                &org,
                Consistency::MinimizeLatency,
            )
            .await
            .unwrap()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let file = storage
        .write_file_internal(
            &owner,
            None,
            "a.docx",
            Uuid::new_v4().to_string().as_bytes(),
            office::DOCX_CONTENT_TYPE,
            None,
        )
        .await
        .unwrap();
    let link = storage
        .create_share_link(
            &owner,
            file.id,
            GeneralAccessLevel::Organization,
            ShareRole::Editor,
            None,
            Some(PASSWORD),
            None,
            None,
        )
        .await
        .unwrap();
    for c in [&unreadable, &bob] {
        storage
            .redeem_share_link(c, &link.token, Some(PASSWORD), None)
            .await
            .unwrap();
    }

    // 文書を開くほかの経路。
    let key = office::OfficeTokenKey::random();
    let token = office::wopi::token::issue(&key, &bob, file.id).unwrap();
    let wopi = office::build_wopi_router(office::WopiState {
        storage: Arc::clone(&storage),
        authz: Arc::clone(&authz),
        pool: pool.clone(),
        token_key: key,
        web_origin: None,
        max_body_bytes: 1024 * 1024,
    });
    let hub = collab::CollabHub::new(pool.clone(), Arc::clone(&authz), Arc::clone(&storage));
    let office_status = async || {
        let read = Request::get(format!("/wopi/files/{}?access_token={token}", file.id))
            .body(Body::empty())
            .unwrap();
        let write = Request::post(format!(
            "/wopi/files/{}/contents?access_token={token}",
            file.id
        ))
        .body(Body::from("edited"))
        .unwrap();
        (
            wopi.clone().oneshot(read).await.unwrap().status(),
            wopi.clone().oneshot(write).await.unwrap().status(),
        )
    };
    assert_eq!(office_status().await, (StatusCode::OK, StatusCode::OK));
    assert!(hub.authorize(&bob, file.id).await.is_ok());

    // Keycloak の所属グループから外れている（試しの Keycloak は誰にもグループを返さない）ので、照合が組織を外す。
    let base = mock_keycloak(Arc::new(AtomicBool::new(true))).await;
    let deps = ReconcileDeps {
        db: pool.clone(),
        authz: Arc::clone(&authz),
        directory: Arc::new(DirectoryStore::new(pool.clone())),
        data: Arc::new(data::DataStore::new(
            pool.clone(),
            Arc::clone(&authz),
            Arc::new(NoRefs),
        )),
        storage: Arc::clone(&storage),
        http: reqwest::Client::new(),
        auth: mock_auth(&base),
        batch_size: 10,
        interval: Duration::ZERO,
    };
    let admin = KeycloakAdmin::from_config(&deps.http, &deps.auth).unwrap();
    let mut kc = admin.session().await.unwrap();
    let mut report = ReconcileReport::default();
    let page = ["bad-dave", "bob"].map(|user_id| DirectoryEntry {
        tenant_id: tenant.clone(),
        user_id: user_id.into(),
    });
    reconcile_page(&deps, &mut kc, &page, &mut report)
        .await
        .unwrap();
    assert_eq!((report.revoked_orgs, report.failed), (1, 1), "{report:?}");
    // 片付けは、ページの照合を終えてから行う（後ろの人の member の剥奪を待たせない）。
    assert_eq!(report.left.len(), 1, "{report:?}");
    release_left(&storage, &report.left).await;

    assert_eq!(
        office_status().await,
        (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND),
        "片付けの後は断る"
    );
    assert!(hub.authorize(&bob, file.id).await.is_err());
    let left: Vec<String> = sqlx::query_scalar(
        "SELECT user_id FROM node_share_link_grant WHERE tenant_id = $1 AND node_id = $2",
    )
    .bind(&tenant)
    .bind(file.id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(left, ["bad-dave"], "所属を読めない人の権限は消さない");
    assert!(hub.authorize(&unreadable, file.id).await.is_ok());
    let actors: Vec<String> = sqlx::query_scalar(
        "SELECT actor FROM audit_log WHERE tenant_id = $1 AND action = 'node.share_link.grant.revoke'",
    )
    .bind(&tenant)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(actors, [RECONCILE_ACTOR]);

    // 片付けが済まないうちに離れて戻った人: member を付ける前に印を付け、戻った後でも前の在籍の権限を片付ける。
    authz
        .delete_tuple(&unreadable.subject(), Relation::Member, &org)
        .await
        .unwrap();
    let mut back = unreadable.principal().clone();
    back.groups = vec![format!("/tenants/{tenant}/acme")];
    let synced = sync_org_member_audited(
        &*authz,
        &AuditRecorder::new(pool.clone()),
        &*storage,
        MembershipSource::Login,
        &back,
        unreadable.tenant(),
        GroupLayout::TenantScoped,
    )
    .await;
    assert!(synced.granted, "{synced:?}");
    assert_eq!(synced.orgs_to_release(), ["acme"]);
    release_link_grants(
        &storage,
        MembershipSource::Login,
        unreadable.tenant(),
        &unreadable.principal().id,
        &synced.orgs_to_release(),
    )
    .await;
    assert!(hub.authorize(&unreadable, file.id).await.is_err());
    storage
        .redeem_share_link(&unreadable, &link.token, Some(PASSWORD), None)
        .await
        .expect("パスワードを入れ直せば開ける");

    let _ = reqwest::Client::new()
        .delete(format!("{fga_url}/stores/{store_id}"))
        .send()
        .await;
}
