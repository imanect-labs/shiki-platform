//! 組織のテンプレート（#1482・migration 0175）の結合テスト（実 Postgres ＋ 実 OpenFGA ＋ S3 互換ストレージ）。
//!
//! - 出せるのは元のファイルの owner だけ・Office の形式だけ。
//! - 出すと、写しはシステム領域に置かれ、組織のメンバーだけが一覧で見て・読んで・自分のドライブに作れる
//!   （組織の外の人には一覧に出ず、作れない）。写しは「共有されたもの」に出ない。
//! - 出し直すと前の写しを置き換える（前の写しは読めなくなる）。取り下げは出した人か組織の管理者だけ。
//!
//! `STORAGE_TEST_DATABASE_URL` と `OPENFGA_TEST_URL` が無ければスキップ（`SHIKI_REQUIRE_IT=1` なら失敗）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::sync::Arc;
use std::time::Duration;

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, Relation};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use storage::{
    object_store::S3Config, ObjectStore, OrgTemplateDraft, OrgTemplateKind, S3ObjectStore,
    StorageError, StorageService,
};
use uuid::Uuid;

const ORG: &str = "acme";
const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

struct Env {
    service: StorageService,
    pool: PgPool,
    authz: Arc<dyn AuthzClient>,
    tenant: String,
    alice: AuthContext,
    bob: AuthContext,
    /// 組織のメンバーでない人。
    carol: AuthContext,
    /// 組織の管理者。
    admin: AuthContext,
}

fn ctx(tenant: &str, user: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: user.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        ORG.into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

async fn setup() -> Option<Env> {
    let (Ok(db_url), Ok(base_url)) = (
        shiki_testenv::var("STORAGE_TEST_DATABASE_URL"),
        shiki_testenv::var("OPENFGA_TEST_URL"),
    ) else {
        eprintln!("STORAGE_TEST_DATABASE_URL / OPENFGA_TEST_URL 未設定のためスキップ");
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
    let client = OpenFgaClient::connect(
        reqwest::Client::new(),
        &OpenFgaConfig {
            base_url,
            store_name: format!("shiki-storage-org-template-{}", Uuid::new_v4()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA 接続");
    let authz: Arc<dyn AuthzClient> = Arc::new(client);
    let endpoint = std::env::var("STORAGE_TEST_S3_ENDPOINT")
        .unwrap_or_else(|_| "http://localhost:9000".into());
    let store: Arc<dyn ObjectStore> = Arc::new(S3ObjectStore::new(&S3Config {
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
    store.ensure_bucket().await.expect("バケット準備");
    let service = StorageService::new(
        pool.clone(),
        store,
        Arc::clone(&authz),
        Duration::from_secs(300),
        Duration::from_secs(900),
        1024 * 1024,
    );
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = ctx(&tenant, "alice");
    let bob = ctx(&tenant, "bob");
    let carol = ctx(&tenant, "carol");
    let admin = ctx(&tenant, "admin");
    for who in [&alice, &bob, &admin] {
        authz
            .write_tuple(
                &who.subject(),
                Relation::Member,
                &who.ns().organization(ORG),
            )
            .await
            .unwrap();
    }
    authz
        .write_tuple(
            &admin.subject(),
            Relation::Admin,
            &admin.ns().organization(ORG),
        )
        .await
        .unwrap();
    Some(Env {
        service,
        pool,
        authz,
        tenant,
        alice,
        bob,
        carol,
        admin,
    })
}

/// 本体を走らせ、落ちても後片付け（テナント）をしてから結果を返す。
async fn run<F, Fut>(body: F)
where
    F: FnOnce(Arc<Env>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let Some(env) = setup().await else { return };
    let env = Arc::new(env);
    let outcome = tokio::spawn(body(Arc::clone(&env))).await;
    let purged = env
        .service
        .purge_tenant(&env.tenant, ORG, "provisioner:test")
        .await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
    purged.expect("テナントの撤去");
}

fn draft(title: &str) -> OrgTemplateDraft {
    OrgTemplateDraft {
        title: title.into(),
        description: "毎週の報告に使う".into(),
        preview_text: "# 週報\n\n今週やったこと".into(),
    }
}

/// alice のマイドライブにファイルを置く。
async fn file(env: &Env, name: &str, bytes: &[u8]) -> Uuid {
    env.service
        .write_file_internal(&env.alice, None, name, bytes, DOCX, None)
        .await
        .unwrap()
        .id
}

/// 台帳の写しの ID。
async fn snapshot_of(env: &Env, template: Uuid) -> Uuid {
    sqlx::query_scalar(
        "SELECT snapshot_node_id FROM store_template WHERE tenant_id = $1 AND id = $2",
    )
    .bind(&env.tenant)
    .bind(template)
    .fetch_one(&env.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn members_see_and_use_the_snapshot_and_outsiders_do_not() {
    run(|env| async move {
        let source = file(&env, "週報.docx", b"v1").await;

        // owner でない人・Office でないファイルは出せない。
        let denied = env
            .service
            .publish_org_template(&env.bob, source, draft("週報"), None)
            .await;
        assert!(
            matches!(
                denied,
                Err(StorageError::Forbidden | StorageError::NotFound)
            ),
            "{denied:?}"
        );
        let md = env
            .service
            .write_file_internal(&env.alice, None, "メモ.md", b"x", "text/markdown", None)
            .await
            .unwrap();
        let invalid = env
            .service
            .publish_org_template(&env.alice, md.id, draft("メモ"), None)
            .await;
        assert!(
            matches!(invalid, Err(StorageError::Invalid(_))),
            "{invalid:?}"
        );

        let t = env
            .service
            .publish_org_template(&env.alice, source, draft(" 週報 "), None)
            .await
            .unwrap();
        assert_eq!(t.kind, OrgTemplateKind::Document);
        assert_eq!(t.title, "週報");
        assert_eq!(t.file_name, "週報.docx");
        assert!(t.mine && t.can_withdraw);

        // 元のファイルを後から書き換えても、写しは出した時点の内容。
        env.service
            .write_file_internal(&env.alice, None, "週報.docx", b"v2", DOCX, None)
            .await
            .ok();

        // bob（メンバー）は一覧で見て、キーワードで絞れる。
        let listed = env.service.list_org_templates(&env.bob, "").await.unwrap();
        assert_eq!(listed.iter().map(|x| x.id).collect::<Vec<_>>(), vec![t.id]);
        assert!(!listed[0].mine);
        assert!(!listed[0].can_withdraw);
        assert!(
            env.service
                .get_org_template(&env.admin, t.id)
                .await
                .unwrap()
                .can_withdraw,
            "管理者は詳細で取り下げられると分かる"
        );
        assert!(
            !env.service
                .get_org_template(&env.bob, t.id)
                .await
                .unwrap()
                .can_withdraw
        );
        assert_eq!(listed[0].preview_text, "# 週報\n\n今週やったこと");
        assert!(env
            .service
            .list_org_templates(&env.bob, "週報 毎週")
            .await
            .unwrap()
            .iter()
            .any(|x| x.id == t.id));
        assert!(env
            .service
            .list_org_templates(&env.bob, "経理")
            .await
            .unwrap()
            .is_empty());

        // bob が作ると、bob のマイドライブに同じ名前・出した時点の内容で入る（重なれば名前に番号）。
        let made = env
            .service
            .use_org_template(&env.bob, t.id, None, None)
            .await
            .unwrap();
        // トップの名前は組織で 1 つなので、alice の元のファイルと重なれば番号が付く。
        assert!(
            made.name.starts_with("週報") && made.name.ends_with(".docx"),
            "{}",
            made.name
        );
        assert_eq!(made.created_by, "bob");
        let (_, bytes) = env
            .service
            .read_file_internal(&env.bob, made.id, None)
            .await
            .unwrap();
        assert_eq!(bytes, b"v1");
        let again = env
            .service
            .use_org_template(&env.bob, t.id, None, None)
            .await
            .unwrap();
        assert_ne!(again.name, made.name);

        // 写しは bob の「共有されたもの」に出ない（システム領域）。
        let shared = env
            .service
            .list_shared_with_me(&env.bob, None, 50, None)
            .await
            .unwrap();
        let snapshot = snapshot_of(&env, t.id).await;
        assert!(shared.items.iter().all(|n| n.id != snapshot));

        // carol（組織の外）には一覧に出ず、詳細も作るのも無い扱い。
        assert!(env
            .service
            .list_org_templates(&env.carol, "")
            .await
            .unwrap()
            .is_empty());
        assert!(matches!(
            env.service.get_org_template(&env.carol, t.id).await,
            Err(StorageError::NotFound)
        ));
        assert!(matches!(
            env.service
                .use_org_template(&env.carol, t.id, None, None)
                .await,
            Err(StorageError::NotFound)
        ));
    })
    .await;
}

#[tokio::test]
async fn republish_replaces_and_withdraw_is_for_the_publisher_or_an_admin() {
    run(|env| async move {
        let source = file(&env, "提案.pptx", b"deck").await;
        let first = env
            .service
            .publish_org_template(&env.alice, source, draft("提案"), None)
            .await
            .unwrap();
        assert_eq!(first.kind, OrgTemplateKind::Presentation);
        let old_snapshot = snapshot_of(&env, first.id).await;

        // 出し直すと 1 件のまま置き換わり、前の写しはメンバーにも読めない。
        let second = env
            .service
            .publish_org_template(&env.alice, source, draft("提案 v2"), None)
            .await
            .unwrap();
        let listed = env.service.list_org_templates(&env.bob, "").await.unwrap();
        assert_eq!(
            listed.iter().map(|x| x.id).collect::<Vec<_>>(),
            vec![second.id]
        );
        assert!(matches!(
            env.service.get_org_template(&env.bob, first.id).await,
            Err(StorageError::NotFound)
        ));
        assert!(!env
            .authz
            .check(
                &env.bob.subject(),
                Relation::Viewer,
                &env.bob.ns().file(&old_snapshot.to_string()),
                authz::Consistency::HigherConsistency,
            )
            .await
            .unwrap());

        // bob（出した人でも管理者でもない）は取り下げられない。
        assert!(matches!(
            env.service
                .withdraw_org_template(&env.bob, second.id, None)
                .await,
            Err(StorageError::Forbidden)
        ));
        // 管理者は取り下げられる。取り下げた後は一覧に無く、作れず、2 度目は無い扱い。
        env.service
            .withdraw_org_template(&env.admin, second.id, None)
            .await
            .unwrap();
        assert!(env
            .service
            .list_org_templates(&env.bob, "")
            .await
            .unwrap()
            .is_empty());
        assert!(matches!(
            env.service
                .use_org_template(&env.bob, second.id, None, None)
                .await,
            Err(StorageError::NotFound)
        ));
        assert!(matches!(
            env.service
                .withdraw_org_template(&env.alice, second.id, None)
                .await,
            Err(StorageError::NotFound)
        ));

        // 出した人は自分で取り下げられる（出し直してから）。
        let third = env
            .service
            .publish_org_template(&env.alice, source, draft("提案 v3"), None)
            .await
            .unwrap();
        let third_snapshot = snapshot_of(&env, third.id).await;
        env.service
            .withdraw_org_template(&env.alice, third.id, None)
            .await
            .unwrap();
        assert!(matches!(
            env.service
                .read_file_internal(&env.bob, third_snapshot, None)
                .await,
            Err(StorageError::Forbidden | StorageError::NotFound)
        ));
    })
    .await;
}
