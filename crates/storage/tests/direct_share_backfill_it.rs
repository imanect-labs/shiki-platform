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
use authz::fga_http::FgaHttp;
use authz::migrate::{retenant_object_tuples, FromNs};
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, Namespace, ObjectType, Principal,
    Relation, Subject, TenantId,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use storage::audit::{AuditAction, AuditEntry, Decision};
use storage::object_store::S3Config;
use storage::tenant_scope::{rename_tenant_rows, tenant_scoped_tables};
use storage::{
    backfill_direct_shares, redo_direct_share_backfill, spawn_direct_share_backfill,
    sync_direct_shares, DirectShareBackfill, GeneralAccessLevel, ObjectStore, S3ObjectStore,
    ShareRole, ShareTarget, StorageService,
};
use uuid::Uuid;

const JOB_NAME: &str = "storage_node_direct_share_backfill_v2";
const ORG: &str = "acme";

struct Env {
    admin: PgPool,
    name: String,
    pool: PgPool,
    /// 移行（raw の識別子を扱う）に渡す具体の型。
    client: Arc<OpenFgaClient>,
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
    let client = Arc::new(fga);
    let fga: Arc<dyn AuthzClient> = client.clone();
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
        client,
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

/// 共有リンクだけで付いたタプルは、前の版が viewer / editor に直接書いた旧い形でも写さない（再解錠して via_link も
/// 付いた後・リンクが失効して台帳の行が消えた後も）。リンクも開いた相手への明示の共有は、続いていれば写す。
#[tokio::test]
async fn skips_grants_from_share_links() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        for (role, relation, via_link) in [
            (ShareRole::Viewer, Relation::Viewer, Relation::ViewerViaLink),
            (ShareRole::Editor, Relation::Editor, Relation::EditorViaLink),
        ] {
            let folder = e.folder(&alice, relation.as_str()).await;
            let object = alice.ns().folder(&folder.to_string());
            let mut links = Vec::new();
            for _ in 0..2 {
                links.push(
                    e.service
                        .create_share_link(
                            &alice,
                            folder,
                            GeneralAccessLevel::Organization,
                            role,
                            None,
                            Some("password-1"),
                            None,
                            None,
                        )
                        .await
                        .unwrap(),
                );
            }
            // legacy: 旧い形のまま。again: 旧い形の後に再解錠。expired: 旧い形で、リンクは失効した。
            // both: 明示の共有もある。ended: 明示の共有は解除され、旧い形だけが残った。
            for (id, link) in [
                ("redeemer", &links[0]),
                ("legacy", &links[0]),
                ("again", &links[0]),
                ("both", &links[0]),
                ("ended", &links[0]),
                ("expired", &links[1]),
                ("both-expired", &links[1]),
            ] {
                let ctx = e.member("t1", id).await;
                e.service
                    .redeem_share_link(&ctx, &link.token, Some("password-1"), None)
                    .await
                    .unwrap();
            }
            for id in ["both", "both-expired", "ended"] {
                e.share(&alice, folder, &user(id), role).await;
            }
            e.service
                .unshare_node(&alice, folder, &user("ended"), role, None)
                .await
                .unwrap();
            for id in ["legacy", "again", "ended", "expired"] {
                e.fga
                    .write_tuple(&alice.ns().user(id), relation, &object)
                    .await
                    .unwrap();
            }
            for id in ["legacy", "expired"] {
                e.fga
                    .delete_tuple(&alice.ns().user(id), via_link, &object)
                    .await
                    .unwrap();
            }
            let again = e.member("t1", "again").await;
            e.service
                .redeem_share_link(&again, &links[0].token, Some("password-1"), None)
                .await
                .unwrap();
            e.service
                .revoke_share_link(&alice, links[1].link_id, None)
                .await
                .unwrap();
        }
        e.forget_mirror().await;

        assert!(matches!(e.run().await, DirectShareBackfill::Done { .. }));
        let copied: Vec<(String, String)> = sqlx::query_as(
            "SELECT subject, relation FROM node_direct_share ORDER BY relation, subject",
        )
        .fetch_all(&e.pool)
        .await
        .unwrap();
        let pair = |s: &str, r: &str| (s.to_string(), r.to_string());
        assert_eq!(
            copied,
            vec![
                pair("user:both", "editor"),
                pair("user:both-expired", "editor"),
                pair("user:both", "viewer"),
                pair("user:both-expired", "viewer"),
            ]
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

/// `read_tuples` を、決めた回数だけ通した後、決めた回数だけ失敗させる。
struct FailingReads {
    inner: Arc<dyn AuthzClient>,
    pass: AtomicU32,
    left: AtomicU32,
    /// 呼ばれた回数。
    calls: AtomicU32,
    /// 最初に読んだ直後に外すタプル（読んでから行を書くまでの間の解除）。
    revoke_after_read: std::sync::Mutex<Option<(Subject, Relation, FgaObject)>>,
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        let take = |n: &AtomicU32| {
            n.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
        };
        if !take(&self.pass) && take(&self.left) {
            return Err(AuthzError::Unexpected {
                status: 503,
                body: "down".into(),
            });
        }
        let tuples = self.inner.read_tuples(o, r).await?;
        let revoke = self.revoke_after_read.lock().unwrap().take();
        if let Some((s, r, o)) = revoke {
            self.inner.delete_tuple(&s, r, &o).await?;
        }
        Ok(tuples)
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
            pass: AtomicU32::new(0),
            left: AtomicU32::new(5),
            calls: AtomicU32::new(0),
            revoke_after_read: std::sync::Mutex::default(),
        };
        assert!(backfill_direct_shares(&e.pool, &authz).await.is_err());
        assert!(!e.marked().await);
        assert_eq!(e.mirror(folder).await, vec![]);

        // 失敗した回も、戻った時点でロックは外れている。
        let result = backfill_direct_shares(&e.pool, &authz).await.unwrap();
        assert_eq!(
            result,
            DirectShareBackfill::Done {
                nodes: 1,
                copied: 1,
                empty: 0,
            }
        );
        assert_eq!(
            e.mirror(folder).await,
            vec![row("t1", "user:bob", "viewer")]
        );
    })
    .await;
}

/// 同じページの途中で OpenFGA を読めなくなっても、読み終えた単位（8 件）は写したまま残る。
#[tokio::test]
async fn finished_units_survive_a_failure_in_the_same_page() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        for i in 0..10 {
            let folder = e.folder(&alice, &format!("共有{i}")).await;
            e.share(&alice, folder, &user("bob"), ShareRole::Viewer)
                .await;
        }
        e.forget_mirror().await;
        let count = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM node_direct_share")
                .fetch_one(&e.pool)
                .await
                .unwrap()
        };
        let authz = FailingReads {
            inner: e.fga.clone(),
            pass: AtomicU32::new(8),
            left: AtomicU32::new(u32::MAX),
            calls: AtomicU32::new(0),
            revoke_after_read: std::sync::Mutex::default(),
        };
        assert!(backfill_direct_shares(&e.pool, &authz).await.is_err());
        assert_eq!(count().await, 8);
        assert!(!e.marked().await);

        assert!(matches!(e.run().await, DirectShareBackfill::Done { .. }));
        assert_eq!(count().await, 10);
    })
    .await;
}

/// 途中で一度だけ失敗しても、確定した単位は読み直さず、完了の件数にも全部入る。
#[tokio::test]
async fn retry_keeps_settled_units_and_counts() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        for i in 0..10 {
            let folder = e.folder(&alice, &format!("共有{i}")).await;
            e.share(&alice, folder, &user("bob"), ShareRole::Viewer)
                .await;
        }
        e.forget_mirror().await;
        let authz = FailingReads {
            inner: e.fga.clone(),
            pass: AtomicU32::new(16),
            left: AtomicU32::new(1),
            calls: AtomicU32::new(0),
            revoke_after_read: std::sync::Mutex::default(),
        };
        assert_eq!(
            backfill_direct_shares(&e.pool, &authz).await.unwrap(),
            DirectShareBackfill::Done {
                nodes: 10,
                copied: 10,
                empty: 0,
            }
        );
        // 確定した 8 件とその確かめ直しの 8 件 ＋ 失敗した単位の 1〜2 件（失敗した時点で残りは打ち切られうる）
        // ＋ やり直しの 2 件とその確かめ直しの 2 件。
        let calls = authz.calls.load(Ordering::SeqCst);
        assert!((21..=22).contains(&calls), "{calls}");
    })
    .await;
}

/// 旧い識別子（名前空間なし）のタプルは埋め戻しでは見えないので、移行の後にやり直すと写る。
#[tokio::test]
async fn redo_after_legacy_migration_copies_shares() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "旧い識別子").await;
        let id = folder.to_string();
        let write = |user: &'static str| {
            let (client, object) = (e.client.clone(), format!("folder:{id}"));
            async move {
                // 名前空間の無い識別子は AuthzClient では作れないので、HTTP の層で直接書く。
                FgaHttp::new(
                    reqwest::Client::new(),
                    shiki_testenv::var("OPENFGA_TEST_URL").unwrap(),
                )
                .write_tuple(
                    client.store_id(),
                    client.model_id(),
                    user,
                    "viewer",
                    &object,
                )
                .await
                .unwrap();
            }
        };
        write("user:bob").await;
        write("role:sales#member").await;
        assert_eq!(
            e.run().await,
            DirectShareBackfill::Done {
                nodes: 1,
                copied: 0,
                empty: 0,
            }
        );

        // `shiki-admin retenant --legacy --execute` と同じ順: タプルを移してから、やり直す。
        retenant_object_tuples(
            &e.client,
            ObjectType::Folder,
            &id,
            &FromNs::Legacy,
            "t1",
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            redo_direct_share_backfill(&e.pool, e.fga.as_ref())
                .await
                .unwrap(),
            DirectShareBackfill::Done {
                nodes: 1,
                copied: 2,
                empty: 0,
            }
        );
        assert_eq!(
            e.mirror(folder).await,
            vec![
                row("t1", "role:sales#member", "viewer"),
                row("t1", "user:bob", "viewer"),
            ]
        );
        assert!(e.marked().await);
    })
    .await;
}

/// テナント移行がタプルを移し終えて DB の名前を変える前に読んでも、「共有なし」として済ませない。移行の後に新しい
/// 名前で写す。
#[tokio::test]
async fn tenant_move_is_not_mistaken_for_no_shares() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "共有").await;
        e.share(&alice, folder, &user("bob"), ShareRole::Viewer)
            .await;
        e.forget_mirror().await;

        // 移行と同じ順: 排他ロック → タプルの移送 → DB の名前の変更 → ロックを放す。
        let mut mover = e.pool.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('t1', 118488))")
            .execute(&mut *mover)
            .await
            .unwrap();
        let (old, new) = (Namespace::for_tenant("t1"), Namespace::for_tenant("t9"));
        let id = folder.to_string();
        e.fga
            .write_tuple(&new.user("bob"), Relation::Viewer, &new.folder(&id))
            .await
            .unwrap();
        e.fga.delete_object_tuples(&old.folder(&id)).await.unwrap();
        let running = spawn_direct_share_backfill(e.pool.clone(), e.fga.clone());
        // 1 回目と最初のやり直し（0.2 秒後）はロックに当たる。放した後のやり直しで写る。
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!running.is_finished());
        assert!(!e.marked().await);
        let tables = tenant_scoped_tables(&e.pool).await.unwrap();
        rename_tenant_rows(&mut mover, &tables, "t1", "t9")
            .await
            .unwrap();
        mover.commit().await.unwrap();

        tokio::time::timeout(Duration::from_secs(60), running)
            .await
            .expect("埋め戻しが終わる")
            .unwrap();
        assert_eq!(
            e.mirror(folder).await,
            vec![row("t9", "user:bob", "viewer")]
        );
    })
    .await;
}

/// 共用のプールが 1 本でも走れる（走っている間の接続は専用に張る）。
#[tokio::test]
async fn runs_with_a_single_connection_pool() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "共有").await;
        e.share(&alice, folder, &user("bob"), ShareRole::Viewer)
            .await;
        e.forget_mirror().await;
        let one = PgPoolOptions::new()
            .max_connections(1)
            .connect_with((*e.pool.connect_options()).clone())
            .await
            .unwrap();
        assert_eq!(
            backfill_direct_shares(&one, e.fga.as_ref()).await.unwrap(),
            DirectShareBackfill::Done {
                nodes: 1,
                copied: 1,
                empty: 0,
            }
        );
        one.close().await;
    })
    .await;
}

/// 写しを書かない前の版が、埋め戻しの後にタプルだけを変えたとき: 足すだけの版の印があっても、次の起動で欠けた行を足し、
/// 権限の無くなった相手の行を消す。そのまた後の変更は、合わせ直しのコマンドの入口（`redo`）で直る。
#[tokio::test]
async fn resync_adds_missing_rows_and_drops_stale_ones() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "作業").await;
        let object = alice.ns().folder(&folder.to_string());
        for id in ["bob", "kept"] {
            e.share(&alice, folder, &user(id), ShareRole::Editor).await;
        }
        sqlx::query("INSERT INTO maintenance_schedule (job_name) VALUES ($1)")
            .bind("storage_node_direct_share_backfill")
            .execute(&e.pool)
            .await
            .unwrap();
        let editor = |id: &str| row("t1", &format!("user:{id}"), "editor");
        let swap = async |from: &str, to: &str| {
            let ns = alice.ns();
            e.fga
                .delete_tuple(&ns.user(from), Relation::Editor, &object)
                .await
                .unwrap();
            e.fga
                .write_tuple(&ns.user(to), Relation::Editor, &object)
                .await
                .unwrap();
        };

        swap("bob", "carol").await;
        assert_eq!(e.mirror(folder).await, [editor("bob"), editor("kept")]);
        assert_eq!(
            e.run().await,
            DirectShareBackfill::Done {
                nodes: 1,
                copied: 1,
                empty: 0,
            }
        );
        assert_eq!(e.mirror(folder).await, [editor("carol"), editor("kept")]);

        swap("carol", "dave").await;
        assert_eq!(e.run().await, DirectShareBackfill::AlreadyDone);
        redo_direct_share_backfill(&e.pool, e.fga.as_ref())
            .await
            .unwrap();
        assert_eq!(e.mirror(folder).await, [editor("dave"), editor("kept")]);
    })
    .await;
}

/// タプルを読んでから行を足すまでの間に解除された共有は、足した後に確かめ直して消す。
#[tokio::test]
async fn unshare_between_read_and_insert_leaves_no_row() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "解除").await;
        for id in ["bob", "kept"] {
            e.share(&alice, folder, &user(id), ShareRole::Viewer).await;
        }
        e.forget_mirror().await;
        let authz = FailingReads {
            inner: e.fga.clone(),
            pass: AtomicU32::new(u32::MAX),
            left: AtomicU32::new(0),
            calls: AtomicU32::new(0),
            revoke_after_read: std::sync::Mutex::new(Some((
                alice.ns().user("bob"),
                Relation::Viewer,
                alice.ns().folder(&folder.to_string()),
            ))),
        };
        backfill_direct_shares(&e.pool, &authz).await.unwrap();
        assert_eq!(e.mirror(folder).await, [row("t1", "user:kept", "viewer")]);
    })
    .await;
}

/// つなぐ先のストアを間違えると、どのノードにもタプルが無く見える。そのとき写しの行を消さない。
#[tokio::test]
async fn an_empty_store_does_not_drop_rows() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "共有").await;
        e.share(&alice, folder, &user("bob"), ShareRole::Viewer)
            .await;
        // 撤去したテナントのノードは読まないので、「全部にタプルが無い」の判定に入れない。
        let gone = e.member("t2", "carol").await;
        e.folder(&gone, "撤去").await;
        sqlx::query(
            "INSERT INTO tenant (tenant_id, org, display_name, status) \
             VALUES ('t2', $1, '撤去', 'deleted') \
             ON CONFLICT (tenant_id) DO UPDATE SET status = 'deleted'",
        )
        .bind(ORG)
        .execute(&e.pool)
        .await
        .unwrap();
        let wrong = OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url: shiki_testenv::var("OPENFGA_TEST_URL").unwrap(),
                store_name: format!("shiki-share-backfill-wrong-{}", Uuid::new_v4().simple()),
            },
            &authz::model::default_model(),
        )
        .await
        .unwrap();
        assert_eq!(
            redo_direct_share_backfill(&e.pool, &wrong).await.unwrap(),
            DirectShareBackfill::Done {
                nodes: 1,
                copied: 0,
                empty: 1,
            }
        );
        assert!(!e.marked().await, "正しいストアでの次の起動がやり直す");
        sync_direct_shares(&e.pool, &wrong, &alice, folder)
            .await
            .unwrap();
        assert_eq!(e.mirror(folder).await, [row("t1", "user:bob", "viewer")]);
    })
    .await;
}

/// リンクで開いた形跡のある人でも、会話の共有で付いた作業フォルダの editor は写す。確かめるのは会話の監査
/// （最後が共有）と会話の持ち主。解除で終わった人と、削除した会話の人は写さない。
#[tokio::test]
async fn copies_workspace_editors_despite_a_link_history() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "作業").await;
        let object = alice.ns().folder(&folder.to_string());
        let link = e
            .service
            .create_share_link(
                &alice,
                folder,
                GeneralAccessLevel::Organization,
                ShareRole::Editor,
                None,
                Some("password-1"),
                None,
                None,
            )
            .await
            .unwrap();
        let thread = async |owner: &str, deleted: bool| -> Uuid {
            sqlx::query_scalar(
                "INSERT INTO thread (tenant_id, org, owner, title, workspace_folder_id, deleted_at) \
                 VALUES ('t1', $1, $2, '会話', $3, CASE WHEN $4 THEN now() END) RETURNING id",
            )
            .bind(ORG)
            .bind(owner)
            .bind(folder)
            .bind(deleted)
            .fetch_one(&e.pool)
            .await
            .unwrap()
        };
        let live = thread("host", false).await;
        let dead = thread("alice", true).await;
        let recorder = storage::audit::AuditRecorder::new(e.pool.clone());
        let audit = async |thread: Uuid, action: AuditAction, id: &str| {
            recorder
                .record(
                    &alice,
                    AuditEntry {
                        action,
                        object_type: "thread",
                        object_id: &thread.to_string(),
                        decision: Decision::Allow,
                        trace_id: None,
                        metadata: serde_json::json!({ "target": user(id), "role": "editor" }),
                    },
                )
                .await
                .unwrap();
        };
        audit(live, AuditAction::ThreadShare, "guest").await;
        audit(live, AuditAction::ThreadShare, "left").await;
        audit(live, AuditAction::ThreadUnshare, "left").await;
        audit(dead, AuditAction::ThreadShare, "past").await;
        for id in ["host", "guest", "left", "past"] {
            let ctx = e.member("t1", id).await;
            e.service
                .redeem_share_link(&ctx, &link.token, Some("password-1"), None)
                .await
                .unwrap();
            e.fga
                .write_tuple(&ctx.subject(), Relation::Editor, &object)
                .await
                .unwrap();
        }
        e.service
            .revoke_share_link(&alice, link.link_id, None)
            .await
            .unwrap();

        let expected = [
            row("t1", "user:guest", "editor"),
            row("t1", "user:host", "editor"),
        ];
        e.run().await;
        assert_eq!(e.mirror(folder).await, expected);
        e.forget_mirror().await;
        sync_direct_shares(&e.pool, e.fga.as_ref(), &alice, folder)
            .await
            .unwrap();
        assert_eq!(e.mirror(folder).await, expected);
        // 消えたノードは何もしない。
        sync_direct_shares(&e.pool, e.fga.as_ref(), &alice, Uuid::new_v4())
            .await
            .unwrap();
    })
    .await;
}

/// 会話の共有で付いた作業フォルダの閲覧も、リンクで開いた形跡に関わらず写す。確かめるのは、会話が付けた記録。
/// 記録の無い人（リンクで付いた前の版のタプル）は写さない。
#[tokio::test]
async fn copies_workspace_viewers_recorded_by_a_thread() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "作業").await;
        let object = alice.ns().folder(&folder.to_string());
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
        for id in ["guest", "linked"] {
            let ctx = e.member("t1", id).await;
            e.service
                .redeem_share_link(&ctx, &link.token, Some("password-1"), None)
                .await
                .unwrap();
            e.fga
                .write_tuple(&ctx.subject(), Relation::Viewer, &object)
                .await
                .unwrap();
        }
        let thread: Uuid = sqlx::query_scalar(
            "INSERT INTO thread (tenant_id, org, owner, title, workspace_folder_id) \
             VALUES ('t1', $1, 'alice', '会話', $2) RETURNING id",
        )
        .bind(ORG)
        .bind(folder)
        .fetch_one(&e.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO thread_workspace_share \
               (tenant_id, thread_id, target_type, target_id, access, granted, applied_folder_id) \
             VALUES ('t1', $1, 'user', 'guest', 'viewer', 'viewer', $2)",
        )
        .bind(thread)
        .bind(folder)
        .execute(&e.pool)
        .await
        .unwrap();
        sync_direct_shares(&e.pool, e.fga.as_ref(), &alice, folder)
            .await
            .unwrap();
        assert_eq!(e.mirror(folder).await, [row("t1", "user:guest", "viewer")]);
    })
    .await;
}

/// 完全削除（ノードの行を押さえてから写しを消す）と重なっても、互いに待ち合わない。
#[tokio::test]
async fn sync_does_not_deadlock_with_a_purge() {
    with_env(|e| async move {
        let alice = e.member("t1", "alice").await;
        let folder = e.folder(&alice, "作業").await;
        // 消える行（gone）と、足す行（kept）の両方がある状態にする。
        e.share(&alice, folder, &user("kept"), ShareRole::Viewer)
            .await;
        e.forget_mirror().await;
        sqlx::query(
            "INSERT INTO node_direct_share (tenant_id, org, node_id, subject, relation) \
             VALUES ('t1', $1, $2, 'user:gone', 'viewer')",
        )
        .bind(ORG)
        .bind(folder)
        .execute(&e.pool)
        .await
        .unwrap();

        let mut purge = e.pool.begin().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *purge)
            .await
            .unwrap();
        sqlx::query("SELECT 1 FROM node WHERE id = $1 FOR UPDATE")
            .bind(folder)
            .execute(&mut *purge)
            .await
            .unwrap();
        let (pool, fga, ctx) = (e.pool.clone(), e.fga.clone(), alice.clone());
        let sync =
            tokio::spawn(
                async move { sync_direct_shares(&pool, fga.as_ref(), &ctx, folder).await },
            );
        let mut waiting = false;
        for _ in 0..100 {
            waiting = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(pid)
            .fetch_one(&e.pool)
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(waiting, "写しの合わせ直しが、ノードの行を待つ");
        for sql in [
            "DELETE FROM node_direct_share WHERE node_id = $1",
            "DELETE FROM node_closure WHERE descendant = $1",
            "DELETE FROM node WHERE id = $1",
        ] {
            sqlx::query(sql)
                .bind(folder)
                .execute(&mut *purge)
                .await
                .expect("完全削除が中断されない");
        }
        purge.commit().await.unwrap();
        sync.await.unwrap().expect("合わせ直しも失敗しない");
        assert_eq!(e.mirror(folder).await, []);
    })
    .await;
}
