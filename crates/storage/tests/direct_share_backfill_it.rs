//! 0181 より前からある直接の共有の埋め戻し（`backfill_direct_shares`）の結合テスト。
//!
//! 全ノードを走査し、DB に 1 つだけの印を残すので、**テストごとに専用のデータベース**を作る。実 Postgres・OpenFGA・
//! RustFS が必要（`STORAGE_TEST_DATABASE_URL`・`OPENFGA_TEST_URL` が無ければスキップ・`SHIKI_REQUIRE_IT=1` なら失敗）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use authz::client::{OpenFgaClient, OpenFgaConfig, ReadTupleKey};
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, Namespace, ObjectType, Principal,
    Relation, Subject, TenantId,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use storage::object_store::S3Config;
use storage::{
    backfill_direct_shares, spawn_direct_share_backfill, DirectShareBackfill, GeneralAccessLevel,
    ObjectStore, S3ObjectStore, ShareRole, ShareTarget, StorageService,
};
use uuid::Uuid;

const JOB_NAME: &str = "storage_node_direct_share_backfill";
const ORG: &str = "acme";

struct Env {
    admin: PgPool,
    name: String,
    pool: PgPool,
    fga: Arc<dyn AuthzClient>,
    service: StorageService,
}

/// 専用の DB と OpenFGA のストアを用意して本体を走らせ、落ちても DB を消す。
async fn with_env<F, Fut>(body: F)
where
    F: FnOnce(Arc<Env>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let Ok(base) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return;
    };
    let Ok(openfga_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return;
    };
    let fga = OpenFgaClient::connect(
        reqwest::Client::new(),
        &OpenFgaConfig {
            base_url: openfga_url,
            store_name: format!("shiki-share-backfill-it-{}", Uuid::new_v4().simple()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA へ接続できること");
    let fga: Arc<dyn AuthzClient> = Arc::new(fga);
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

    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&base)
        .await
        .expect("connect");
    let name = format!("shiki_share_backfill_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .expect("create database");
    let options: PgConnectOptions = base.parse().expect("db url");
    let pool = PgPoolOptions::new()
        .max_connections(6)
        .connect_with(options.database(&name))
        .await
        .expect("connect isolated");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migrate");
    let service = StorageService::new(
        pool.clone(),
        store,
        fga.clone(),
        Duration::from_secs(300),
        Duration::from_secs(900),
        5 * 1024 * 1024 * 1024,
    );
    let env = Arc::new(Env {
        admin,
        name,
        pool,
        fga,
        service,
    });
    // 別のタスクで走らせ、本体の assert で落ちても DB を消してから落とす。
    let result = tokio::spawn(body(env.clone())).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), env.pool.close()).await;
    sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", env.name))
        .execute(&env.admin)
        .await
        .expect("drop database");
    if let Err(e) = result {
        std::panic::resume_unwind(e.into_panic());
    }
}

impl Env {
    async fn member(&self, tenant: &str, id: &str) -> AuthContext {
        let ctx = AuthContext::new(
            Principal {
                kind: authz::PrincipalKind::User,
                id: id.into(),
                email: None,
                groups: vec![],
                roles: vec![],
                tenant_id: None,
            },
            ORG.into(),
            TenantId::parse(tenant).unwrap(),
        );
        self.fga
            .write_tuple(
                &ctx.subject(),
                Relation::Member,
                &ctx.ns().organization(ORG),
            )
            .await
            .unwrap();
        ctx
    }

    async fn folder(&self, ctx: &AuthContext, name: &str) -> Uuid {
        self.service
            .create_folder(ctx, None, name, None)
            .await
            .unwrap()
            .id
    }

    async fn file(&self, ctx: &AuthContext, name: &str) -> Uuid {
        self.service
            .write_file_internal(ctx, None, name, b"backfill", "text/plain", None)
            .await
            .unwrap()
            .id
    }

    async fn share(&self, ctx: &AuthContext, node: Uuid, target: &ShareTarget, role: ShareRole) {
        self.service
            .share_node(ctx, node, target, role, None)
            .await
            .unwrap();
    }

    /// 0181 より前の状態（共有はあるが写しが無い）にする。
    async fn forget_mirror(&self) {
        sqlx::query("DELETE FROM node_direct_share")
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn run(&self) -> DirectShareBackfill {
        backfill_direct_shares(&self.pool, self.fga.as_ref())
            .await
            .unwrap()
    }

    /// ノードの写しの行（tenant_id, subject, relation）。
    async fn mirror(&self, node: Uuid) -> Vec<(String, String, String)> {
        sqlx::query_as(
            "SELECT tenant_id, subject, relation FROM node_direct_share \
             WHERE node_id = $1 ORDER BY tenant_id, subject, relation",
        )
        .bind(node)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn marked(&self) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM maintenance_schedule WHERE job_name = $1)")
            .bind(JOB_NAME)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

fn user(id: &str) -> ShareTarget {
    ShareTarget::User { id: id.into() }
}

fn row(tenant: &str, subject: &str, relation: &str) -> (String, String, String) {
    (tenant.into(), subject.into(), relation.into())
}

/// 既にある共有（人・部署、ファイル・フォルダ、複数のテナント）が写され、解除済み・未共有のものは写らない。
/// 2 回目の起動では、写しに無い共有があっても何もしない。
#[tokio::test]
async fn copies_existing_shares_once() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let other = e.member("t2", "alice").await;
        let folder = e.folder(&alice, "共有").await;
        let file = e.file(&alice, "共有.txt").await;
        let foreign = e.folder(&other, "別テナント").await;
        let private = e.folder(&alice, "自分だけ").await;
        let revoked = e.folder(&alice, "解除済み").await;
        let trashed = e.folder(&alice, "ゴミ箱").await;
        let dept = ShareTarget::Role {
            id: "sales/team-1".into(),
        };
        for node in [folder, file] {
            e.share(&alice, node, &user("bob"), ShareRole::Viewer).await;
            e.share(&alice, node, &dept, ShareRole::Editor).await;
        }
        e.share(&other, foreign, &user("bob"), ShareRole::Editor)
            .await;
        e.share(&alice, revoked, &user("bob"), ShareRole::Viewer)
            .await;
        e.service
            .unshare_node(&alice, revoked, &user("bob"), ShareRole::Viewer, None)
            .await
            .unwrap();
        e.share(&alice, trashed, &user("bob"), ShareRole::Viewer)
            .await;
        e.service
            .soft_delete_folder(&alice, trashed, None)
            .await
            .unwrap();
        // ほかのテナントの主体のタプルが紛れていても写さない。
        e.fga
            .write_tuple(
                &Namespace::for_tenant("t2").user("eve"),
                Relation::Viewer,
                &alice.ns().folder(&private.to_string()),
            )
            .await
            .unwrap();
        e.forget_mirror().await;

        // 起動と同じ入口から走らせる。
        tokio::time::timeout(
            Duration::from_secs(30),
            spawn_direct_share_backfill(e.pool.clone(), e.fga.clone()),
        )
        .await
        .expect("埋め戻しが終わる")
        .unwrap();

        for node in [folder, file] {
            assert_eq!(
                e.mirror(node).await,
                vec![
                    row("t1", "role:sales/team-1#member", "editor"),
                    row("t1", "user:bob", "viewer"),
                ]
            );
        }
        assert_eq!(
            e.mirror(foreign).await,
            vec![row("t2", "user:bob", "editor")]
        );
        assert_eq!(e.mirror(private).await, vec![]);
        assert_eq!(e.mirror(revoked).await, vec![]);
        // 復元すれば共有に戻るので、ゴミ箱の中も写す。
        assert_eq!(
            e.mirror(trashed).await,
            vec![row("t1", "user:bob", "viewer")]
        );
        assert!(e.marked().await);

        e.forget_mirror().await;
        assert_eq!(e.run().await, DirectShareBackfill::AlreadyDone);
        assert_eq!(e.mirror(folder).await, vec![], "2 回目は何もしない");
    })
    .await;
}

/// 共有リンクを開いて付いたタプルは写さない（いまの via_link も、viewer に直接書いていた形も）。リンクも開いた相手への
/// 明示の共有は写す。
#[tokio::test]
async fn skips_grants_from_share_links() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "リンク").await;
        let link = e
            .service
            .create_share_link(
                &alice,
                folder,
                GeneralAccessLevel::Organization,
                ShareRole::Viewer,
                None,
                Some("password-1"),
                None,
                None,
            )
            .await
            .unwrap();
        for id in ["redeemer", "both", "legacy"] {
            let ctx = e.member("t1", id).await;
            e.service
                .redeem_share_link(&ctx, &link.token, Some("password-1"), None)
                .await
                .unwrap();
        }
        e.share(&alice, folder, &user("both"), ShareRole::Viewer)
            .await;
        // 台帳の行はあり、タプルは via_link ではなく viewer に付いている形にする。
        let object = alice.ns().folder(&folder.to_string());
        let legacy = alice.ns().user("legacy");
        e.fga
            .write_tuple(&legacy, Relation::Viewer, &object)
            .await
            .unwrap();
        e.fga
            .delete_tuple(&legacy, Relation::ViewerViaLink, &object)
            .await
            .unwrap();
        e.forget_mirror().await;

        assert!(matches!(e.run().await, DirectShareBackfill::Done { .. }));
        assert_eq!(
            e.mirror(folder).await,
            vec![row("t1", "user:both", "viewer")]
        );
    })
    .await;
}

/// ほかの 1 台がロックを持つ間は走らず、同時に起動しても写すのは 1 台だけ。撤去中のテナントには書かない。
#[tokio::test]
async fn only_one_replica_runs() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let gone = e.member("t2", "alice").await;
        let folder = e.folder(&alice, "共有").await;
        let deleting = e.folder(&gone, "撤去中").await;
        e.share(&alice, folder, &user("bob"), ShareRole::Viewer)
            .await;
        e.share(&gone, deleting, &user("bob"), ShareRole::Viewer)
            .await;
        e.forget_mirror().await;
        sqlx::query("INSERT INTO tenant (tenant_id, org, display_name, status) VALUES ('t2', $1, 't2', 'deleting')")
            .bind(ORG)
            .execute(&e.pool)
            .await
            .unwrap();

        let mut other = e.pool.acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
            .bind(JOB_NAME)
            .execute(&mut *other)
            .await
            .unwrap();
        assert_eq!(e.run().await, DirectShareBackfill::Busy);
        assert_eq!(e.mirror(folder).await, vec![]);
        assert!(!e.marked().await);
        other.close().await.unwrap();

        // ほかの 1 台の接続が閉じた後に走らせる（閉じた側のロックは少し遅れて外れうる）。
        let mut done = 0;
        for _ in 0..100 {
            let (a, b) = tokio::join!(e.run(), e.run());
            done += [a, b]
                .iter()
                .filter(|r| matches!(r, DirectShareBackfill::Done { .. }))
                .count();
            if e.marked().await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(done, 1, "写すのは 1 台だけ");
        assert_eq!(
            e.mirror(folder).await,
            vec![row("t1", "user:bob", "viewer")]
        );
        assert_eq!(e.mirror(deleting).await, vec![]);
    })
    .await;
}

/// 決めた回数だけ `read_tuples` を失敗させる。
struct FailingReads {
    inner: Arc<dyn AuthzClient>,
    left: AtomicU32,
}

#[async_trait]
impl AuthzClient for FailingReads {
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
        self.inner.write_tuple(s, r, o).await
    }
    async fn delete_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.inner.delete_tuple(s, r, o).await
    }
    async fn read_tuples(
        &self,
        o: &FgaObject,
        r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        let failed = self
            .left
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        if failed.is_ok() {
            return Err(AuthzError::Unexpected {
                status: 503,
                body: "down".into(),
            });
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

/// OpenFGA を読めない間は印を残さず（共有を落としたまま終わらない）、戻れば写す。一時的な失敗は同じ回の中でやり直す。
#[tokio::test]
async fn failure_leaves_no_mark() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "共有").await;
        e.share(&alice, folder, &user("bob"), ShareRole::Viewer)
            .await;
        e.forget_mirror().await;
        // 1 回の試みは 4 回まで読む（初回とやり直し 3 回）。5 回目の失敗は次の試みがやり直す。
        let authz = FailingReads {
            inner: e.fga.clone(),
            left: AtomicU32::new(5),
        };
        assert!(backfill_direct_shares(&e.pool, &authz).await.is_err());
        assert!(!e.marked().await);
        assert_eq!(e.mirror(folder).await, vec![]);

        // 失敗した回のロックは、接続を閉じて外れる（少し遅れうる）。
        let mut result = DirectShareBackfill::Busy;
        for _ in 0..100 {
            result = backfill_direct_shares(&e.pool, &authz).await.unwrap();
            if result != DirectShareBackfill::Busy {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            result,
            DirectShareBackfill::Done {
                nodes: 1,
                copied: 1
            }
        );
        assert_eq!(
            e.mirror(folder).await,
            vec![row("t1", "user:bob", "viewer")]
        );
    })
    .await;
}

/// 撤去でないのにテナントのロックを取れない（移行中など）ときは、飛ばさずにやり直す。
#[tokio::test]
async fn busy_tenant_is_not_skipped() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "共有").await;
        e.share(&alice, folder, &user("bob"), ShareRole::Viewer)
            .await;
        e.forget_mirror().await;
        let mut holder = e.pool.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('t1', 118488))")
            .execute(&mut *holder)
            .await
            .unwrap();
        let running = spawn_direct_share_backfill(e.pool.clone(), e.fga.clone());
        // 1 回目と最初のやり直し（0.2 秒後）はロックに当たる。放した後のやり直しで写る。
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!running.is_finished());
        assert!(!e.marked().await);
        holder.rollback().await.unwrap();
        tokio::time::timeout(Duration::from_secs(60), running)
            .await
            .expect("埋め戻しが終わる")
            .unwrap();
        assert_eq!(
            e.mirror(folder).await,
            vec![row("t1", "user:bob", "viewer")]
        );
    })
    .await;
}

/// 接続が 1 本のプールでは、自分の接続を待って止まらずに断る。
#[tokio::test]
async fn refuses_a_single_connection_pool() {
    with_env(|e| async move {
        let one = PgPoolOptions::new()
            .max_connections(1)
            .connect_with((*e.pool.connect_options()).clone())
            .await
            .unwrap();
        let refused = tokio::time::timeout(
            Duration::from_secs(5),
            backfill_direct_shares(&one, e.fga.as_ref()),
        )
        .await
        .expect("待たされない");
        assert!(refused.is_err());
        one.close().await;
    })
    .await;
}
