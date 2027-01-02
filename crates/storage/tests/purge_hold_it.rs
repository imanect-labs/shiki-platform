//! バックアップの hold（`BlobStorage::hold_backup`）と完全削除の結合テスト。実 Postgres・RustFS・OpenFGA が必要。
//!
//! `STORAGE_TEST_DATABASE_URL` と `OPENFGA_TEST_URL` が設定されている時のみ実行する（未設定ならスキップ・
//! `SHIKI_REQUIRE_IT=1` なら失敗）。掃除はテナントを横断して行を取るので、DB をテストごとに作る
//! （ほかのテストの掃除が先に行を取ると、別の OpenFGA のストアやゲートの無いストアで片付けてしまう）。

#![allow(
    clippy::disallowed_methods, // テスト用のストアの包みと後始末
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, Relation, TenantId};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::blob_storage::BlobStorage;
use storage::content_address::{blob_object_key, sha256_hex};
use storage::object_store::ObjectStoreError;
use storage::service::PurgeOutcome;
use storage::{ObjectStore, S3Config, S3ObjectStore, StorageError, StorageService};
use tokio::sync::Semaphore;
use uuid::Uuid;

/// 掃除の 1 回の上限（`MAX_ROWS_PER_CYCLE`）より多い行数。
const MORE_THAN_A_CYCLE: i64 = 2100;
const TTL: Duration = Duration::from_secs(300);
/// 空の DB への migration を 1 本ずつ流す（重なると、サーバーの共有ロック表を使い切って落ちる）。
static MIGRATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `armed` の間、`delete` を入口で止める（本体の削除の途中を作る）。
struct Gated {
    inner: Arc<dyn ObjectStore>,
    armed: AtomicBool,
    entered: Semaphore,
    gate: Semaphore,
}

#[async_trait]
impl ObjectStore for Gated {
    async fn ensure_bucket(&self) -> Result<(), ObjectStoreError> {
        self.inner.ensure_bucket().await
    }
    async fn presign_put(
        &self,
        key: &str,
        ttl: Duration,
        content_length: i64,
    ) -> Result<String, ObjectStoreError> {
        self.inner.presign_put(key, ttl, content_length).await
    }
    async fn presign_get(
        &self,
        key: &str,
        ttl: Duration,
        filename: Option<&str>,
        content_type: Option<&str>,
    ) -> Result<String, ObjectStoreError> {
        self.inner
            .presign_get(key, ttl, filename, content_type)
            .await
    }
    async fn presign_get_internal(
        &self,
        key: &str,
        ttl: Duration,
    ) -> Result<String, ObjectStoreError> {
        self.inner.presign_get_internal(key, ttl).await
    }
    async fn read_and_hash(&self, key: &str) -> Result<(String, u64), ObjectStoreError> {
        self.inner.read_and_hash(key).await
    }
    async fn put_object(
        &self,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<(), ObjectStoreError> {
        self.inner.put_object(key, bytes, content_type).await
    }
    async fn get_object(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError> {
        self.inner.get_object(key).await
    }
    async fn exists(&self, key: &str) -> Result<bool, ObjectStoreError> {
        self.inner.exists(key).await
    }
    async fn copy(&self, src_key: &str, dst_key: &str) -> Result<(), ObjectStoreError> {
        self.inner.copy(src_key, dst_key).await
    }
    async fn delete(&self, key: &str) -> Result<(), ObjectStoreError> {
        if self.armed.load(Ordering::SeqCst) {
            self.entered.add_permits(1);
            self.gate.acquire().await.unwrap().forget();
        }
        self.inner.delete(key).await
    }
    async fn list_prefix(
        &self,
        prefix: &str,
        continuation: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), ObjectStoreError> {
        self.inner.list_prefix(prefix, continuation).await
    }
    async fn delete_batch(&self, keys: &[String]) -> Result<(), ObjectStoreError> {
        self.inner.delete_batch(keys).await
    }
}

struct Env {
    admin: PgPool,
    database: String,
    pool: PgPool,
    service: Arc<StorageService>,
    archive: BlobStorage,
    store: Arc<Gated>,
    authz: Arc<dyn AuthzClient>,
    ctx: AuthContext,
}

async fn setup() -> Option<Env> {
    let (Ok(db), Ok(fga)) = (
        shiki_testenv::var("STORAGE_TEST_DATABASE_URL"),
        shiki_testenv::var("OPENFGA_TEST_URL"),
    ) else {
        eprintln!("接続先が未設定のためスキップ");
        return None;
    };
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&db)
        .await
        .unwrap();
    let database = format!("purge_hold_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&admin)
        .await
        .unwrap();
    let options: sqlx::postgres::PgConnectOptions = db.parse().unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(12)
        .connect_with(options.database(&database))
        .await
        .unwrap();
    {
        let _one = MIGRATE.lock().await;
        sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    }
    let authz: Arc<dyn AuthzClient> = Arc::new(
        OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url: fga,
                store_name: format!("purge-hold-{}", Uuid::new_v4()),
            },
            &authz::model::default_model(),
        )
        .await
        .unwrap(),
    );
    let endpoint = std::env::var("STORAGE_TEST_S3_ENDPOINT")
        .unwrap_or_else(|_| "http://localhost:9000".into());
    let env = |name: &str| std::env::var(name).unwrap_or_else(|_| "minioadmin".into());
    let inner: Arc<dyn ObjectStore> = Arc::new(S3ObjectStore::new(&S3Config {
        internal_endpoint: endpoint.clone(),
        public_endpoint: endpoint,
        bucket: "shiki-it-blobs".into(),
        access_key: env("STORAGE_TEST_S3_ACCESS_KEY"),
        secret_key: env("STORAGE_TEST_S3_SECRET_KEY"),
        region: "us-east-1".into(),
        presign_get_ttl_secs: 300,
        presign_put_ttl_secs: 900,
        cors_allowed_origins: vec![],
    }));
    inner.ensure_bucket().await.unwrap();
    let store = Arc::new(Gated {
        inner,
        armed: AtomicBool::new(false),
        entered: Semaphore::new(0),
        gate: Semaphore::new(0),
    });
    let org = format!("ph-{}", Uuid::new_v4().simple());
    let ctx = AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: None,
        },
        org.clone(),
        TenantId::parse(org).unwrap(),
    );
    authz
        .write_tuple(
            &ctx.subject(),
            Relation::Member,
            &ctx.ns().organization(ctx.org()),
        )
        .await
        .unwrap();
    let service = Arc::new(StorageService::new(
        pool.clone(),
        store.clone(),
        authz.clone(),
        Duration::from_secs(300),
        Duration::from_secs(900),
        64 * 1024 * 1024,
    ));
    Some(Env {
        admin,
        database,
        archive: BlobStorage::new(pool.clone(), store.clone()),
        pool,
        service,
        store,
        authz,
        ctx,
    })
}

impl Env {
    /// テスト用の DB を消す（落ちたテストの DB は調べられるように残る）。
    async fn finish(self) {
        self.pool.close().await;
        sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.database))
            .execute(&self.admin)
            .await
            .unwrap();
    }

    /// ファイルを書いてゴミ箱に入れる。（ノード, 本体のキー）を返す。
    async fn trashed(&self, name: &str) -> (Uuid, String) {
        let bytes = format!("purge-hold-it {name} {}", Uuid::new_v4()).into_bytes();
        let node = self
            .service
            .write_file_internal(&self.ctx, None, name, &bytes, "text/plain", None)
            .await
            .unwrap();
        self.service
            .soft_delete_file(&self.ctx, node.id, None)
            .await
            .unwrap();
        let key = blob_object_key(self.ctx.tenant_id(), self.ctx.org(), &sha256_hex(&bytes));
        (node.id, key)
    }

    async fn purge(&self, id: Uuid) {
        let out = self.service.purge_node(&self.ctx, id, None).await.unwrap();
        assert!(matches!(out, PurgeOutcome::Purged(_)), "{out:?}");
    }

    async fn hold(&self) -> Uuid {
        let id = Uuid::new_v4();
        self.archive
            .hold_backup(self.ctx.tenant(), self.ctx.org(), id, TTL)
            .await
            .unwrap();
        id
    }

    async fn release(&self, id: Uuid) {
        self.archive
            .release_backup(self.ctx.tenant(), self.ctx.org(), id)
            .await
            .unwrap();
    }

    async fn body(&self, key: &str) -> bool {
        self.store.exists(key).await.unwrap()
    }

    /// この DB で advisory lock を待つ接続が現れるまで待つ（DB はこのテストだけが使う）。
    async fn someone_waits_for_an_advisory_lock(&self) {
        for _ in 0..1200 {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                   AND wait_event = 'advisory' AND cardinality(pg_blocking_pids(pid)) > 0)",
            )
            .fetch_one(&self.pool)
            .await
            .unwrap();
            if waiting {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("advisory lock を待つ接続が現れませんでした");
    }

    /// blob の行が無い本体を置き、片付け待ちに入れる。本体のキーを返す。
    async fn orphan(&self, org: &str, created_at: &str) -> String {
        let bytes = format!("orphan {}", Uuid::new_v4()).into_bytes();
        let sha = sha256_hex(&bytes);
        let key = blob_object_key(self.ctx.tenant_id(), org, &sha);
        self.store
            .put_object(&key, bytes, "text/plain")
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO storage_purge_pending (tenant_id, org, kind, sha256, object_key, created_at) \
             VALUES ($1, $2, 'object', $3, $4, $5::timestamptz)",
        )
        .bind(self.ctx.tenant_id())
        .bind(org)
        .bind(&sha)
        .bind(&key)
        .bind(created_at)
        .execute(&self.pool)
        .await
        .unwrap();
        key
    }

    /// 本体の片付け待ちの（行数, 失敗の回数の合計）。
    async fn pending(&self) -> (i64, i64) {
        sqlx::query_as(
            "SELECT count(*), coalesce(sum(attempts), 0)::bigint FROM storage_purge_pending \
             WHERE tenant_id = $1 AND org = $2 AND kind = 'object'",
        )
        .bind(self.ctx.tenant_id())
        .bind(self.ctx.org())
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// 本体の片付け待ちが無くなるまで掃除を回す。
    async fn sweep_until_clear(&self) {
        for _ in 0..100 {
            self.service.sweep_purge_pending().await.unwrap();
            if self.pending().await.0 == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("本体の片付け待ちが残りました");
    }
}

/// hold の間は本体だけが残り、ファイルは見えない。hold が終わった後の掃除で消える。
#[tokio::test]
async fn held_body_survives_purge_until_release() {
    let Some(env) = setup().await else { return };
    let (id, key) = env.trashed("held.txt").await;
    let lease = env.hold().await;
    env.purge(id).await;

    assert!(env.body(&key).await, "本体は残る");
    let file = env.ctx.ns().file(&id.to_string());
    assert!(
        env.authz.read_tuples(&file, None).await.unwrap().is_empty(),
        "タプルはその場で外れる"
    );
    assert!(matches!(
        env.service.get_metadata(&env.ctx, id, None).await,
        Err(StorageError::NotFound | StorageError::Forbidden)
    ));
    assert!(env
        .service
        .read_file_internal(&env.ctx, id, None)
        .await
        .is_err());
    assert!(env.service.restore_file(&env.ctx, id, None).await.is_err());

    env.service.sweep_purge_pending().await.unwrap();
    assert!(env.body(&key).await, "掃除も消さない");
    assert_eq!(env.pending().await, (1, 0), "失敗に数えずに行を残す");

    env.release(lease).await;
    env.sweep_until_clear().await;
    assert!(!env.body(&key).await, "hold が終わった後の回で消える");
    env.finish().await;
}

/// 解除されなくても、期限を過ぎた hold は片付けを止めない。
#[tokio::test]
async fn expired_hold_no_longer_defers() {
    let Some(env) = setup().await else { return };
    let (id, key) = env.trashed("expired.txt").await;
    env.hold().await;
    env.purge(id).await;
    assert!(env.body(&key).await);
    sqlx::query("UPDATE blob_storage_hold SET expires_at = now() - interval '1 second' WHERE tenant_id = $1")
        .bind(env.ctx.tenant_id())
        .execute(&env.pool)
        .await
        .unwrap();
    env.sweep_until_clear().await;
    assert!(!env.body(&key).await);
    env.finish().await;
}

/// hold が無ければ、完全削除の中で本体まで消える。ほかの組織の hold には左右されない。
#[tokio::test]
async fn purge_without_own_hold_deletes_inline() {
    let Some(env) = setup().await else { return };
    let (id, key) = env.trashed("plain.txt").await;
    let other = Uuid::new_v4();
    env.archive
        .hold_backup(env.ctx.tenant(), "other-org", other, TTL)
        .await
        .unwrap();
    env.purge(id).await;
    assert!(!env.body(&key).await);
    assert_eq!(env.pending().await.0, 0);
    env.finish().await;
}

/// 本体を消している途中の hold の取得は、消し終わるまで待つ（取得が済んだ後には消えない）。
#[tokio::test]
async fn hold_waits_for_a_delete_in_flight() {
    let Some(env) = setup().await else { return };
    let (id, key) = env.trashed("inflight.txt").await;
    env.store.armed.store(true, Ordering::SeqCst);
    let purge = env.purge(id);
    let hold = async {
        env.store.entered.acquire().await.unwrap().forget();
        let mut hold = Box::pin(env.hold());
        tokio::select! {
            _ = &mut hold => panic!("削除の途中で hold が取れた"),
            () = env.someone_waits_for_an_advisory_lock() => {}
        }
        assert!(env.body(&key).await, "まだ消えていない");
        env.store.gate.add_permits(1);
        hold.await;
        assert!(!env.body(&key).await, "hold を取れた時点で消し終わっている");
    };
    tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(purge, hold) })
        .await
        .expect("互いに待って止まらない");
    env.finish().await;
}

/// 組織のロックが排他で取られている間（hold の取得中・GC 中）の完全削除は、待たずに終わり、本体を残す。
#[tokio::test]
async fn purge_does_not_wait_for_the_org_lock() {
    let Some(env) = setup().await else { return };
    let (id, key) = env.trashed("busy.txt").await;
    let mut tx = env.pool.begin().await.unwrap();
    lock_org(&mut tx, env.ctx.tenant_id(), env.ctx.org()).await;
    tokio::time::timeout(Duration::from_secs(20), env.purge(id))
        .await
        .expect("待たずに終わる");
    env.service.sweep_purge_pending().await.unwrap();
    assert!(env.body(&key).await);
    assert_eq!(env.pending().await, (1, 0), "失敗に数えない");
    tx.rollback().await.unwrap();
    env.sweep_until_clear().await;
    assert!(!env.body(&key).await);
    env.finish().await;
}

/// 掃除が候補を選んだ後に取られた hold も、本体を守る。
///
/// 別の組織の行を先に置いてその削除を止め、候補に自分の組織の行が入った状態で hold を確定させてから進める。
#[tokio::test]
async fn hold_taken_after_the_sweep_chose_candidates_keeps_the_body() {
    let Some(env) = setup().await else { return };
    let first = env.orphan("other-org", "2000-01-01").await;
    let kept = env.orphan(env.ctx.org(), "2000-01-02").await;
    env.store.armed.store(true, Ordering::SeqCst);
    let backup = async {
        env.store.entered.acquire().await.unwrap().forget();
        env.hold().await;
        env.store.armed.store(false, Ordering::SeqCst);
        env.store.gate.add_permits(1);
    };
    let (report, ()) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(env.service.sweep_purge_pending(), backup)
    })
    .await
    .expect("互いに待って止まらない");
    let report = report.unwrap();
    assert_eq!((report.done, report.failed, report.deferred), (1, 0, 1));
    assert!(!env.body(&first).await);
    assert!(env.body(&kept).await, "hold の後に本体が消えた");
    assert_eq!(env.pending().await, (1, 0));
    env.finish().await;
}

/// 完全削除・掃除・hold の取得を同時に走らせ、hold を取れた時点で在った本体が hold の間に 1 つも消えないことを見る。
/// 最初の回は、全部の本体を見届けてから完全削除を始める（見る本体が無いまま通らない）。
#[tokio::test]
async fn bodies_seen_under_a_hold_never_disappear() {
    let Some(env) = setup().await else { return };
    for round in 0..8u64 {
        let mut files = Vec::new();
        for i in 0..8 {
            files.push(env.trashed(&format!("race-{round}-{i}.txt")).await);
        }
        let start = Semaphore::new(usize::from(round > 0));
        let purges = async {
            start.acquire().await.unwrap().forget();
            futures::future::join_all(files.iter().map(|(id, _)| env.purge(*id))).await
        };
        let backup = async {
            tokio::time::sleep(Duration::from_millis(round * 8)).await;
            let lease = env.hold().await;
            let mut seen = Vec::new();
            for (_, key) in &files {
                if env.body(key).await {
                    seen.push(key);
                }
            }
            start.add_permits(1);
            (lease, seen)
        };
        let (_, sweep, (lease, seen)) =
            tokio::join!(purges, env.service.sweep_purge_pending(), backup);
        sweep.unwrap();
        if round == 0 {
            assert_eq!(seen.len(), files.len());
        }
        env.service.sweep_purge_pending().await.unwrap();
        for key in seen {
            assert!(env.body(key).await, "hold の間に本体が消えた");
        }
        env.release(lease).await;
        env.sweep_until_clear().await;
    }
    env.finish().await;
}

/// hold のある組織の行が掃除の 1 回の上限より多く先に並んでいても、ほかの組織の片付けは同じ回で進む。
#[tokio::test]
async fn held_rows_do_not_starve_other_orgs() {
    let Some(env) = setup().await else { return };
    fill_held_org(&env).await;
    env.archive
        .hold_backup(env.ctx.tenant(), "held-org", Uuid::new_v4(), TTL)
        .await
        .unwrap();
    assert_eq!(other_org_progresses(&env).await, 0, "候補に入らない");
    env.finish().await;
}

/// 組織のロックを GC などが持っている組織の行が並んでいても、同じ。
#[tokio::test]
async fn locked_org_rows_do_not_starve_other_orgs() {
    let Some(env) = setup().await else { return };
    fill_held_org(&env).await;
    let mut tx = env.pool.begin().await.unwrap();
    lock_org(&mut tx, env.ctx.tenant_id(), "held-org").await;
    assert_eq!(
        other_org_progresses(&env).await,
        1,
        "1 行試したら残りは飛ばす"
    );
    tx.rollback().await.unwrap();
    env.finish().await;
}

async fn lock_org(conn: &mut sqlx::PgConnection, tenant: &str, org: &str) {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended(json_build_array($1::text, $2::text)::text, 488))")
        .bind(tenant)
        .bind(org)
        .execute(conn)
        .await
        .unwrap();
}

/// ほかのトランザクション（テナントの撤去など）が押さえている行が並んでいても、同じ。
#[tokio::test]
async fn rows_locked_by_others_do_not_starve_other_orgs() {
    let Some(env) = setup().await else { return };
    fill_held_org(&env).await;
    let mut tx = env.pool.begin().await.unwrap();
    sqlx::query("DELETE FROM storage_purge_pending WHERE tenant_id = $1 AND org = 'held-org'")
        .bind(env.ctx.tenant_id())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(other_org_progresses(&env).await, 0);
    tx.rollback().await.unwrap();
    env.finish().await;
}

/// `held-org` の行を、掃除の 1 回の上限より多く、いちばん古い時刻で並べる。
async fn fill_held_org(env: &Env) {
    sqlx::query(
        "INSERT INTO storage_purge_pending (tenant_id, org, kind, sha256, object_key, created_at) \
         SELECT $1, 'held-org', 'object', s, $1 || '/held-org/' || s, '2000-01-01' \
         FROM (SELECT lpad(to_hex(i), 64, '0') AS s FROM generate_series(1, $2::bigint) i) g",
    )
    .bind(env.ctx.tenant_id())
    .bind(MORE_THAN_A_CYCLE)
    .execute(&env.pool)
    .await
    .unwrap();
}

/// `held-org` の行の後ろに並んだ、自分の組織の本体が 1 回の掃除で消えることを見る。
async fn other_org_progresses(env: &Env) -> usize {
    let key = env.orphan(env.ctx.org(), "2000-01-02").await;

    let report = env.service.sweep_purge_pending().await.unwrap();
    assert!(!env.body(&key).await);
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM storage_purge_pending WHERE tenant_id = $1 AND org = 'held-org'",
    )
    .bind(env.ctx.tenant_id())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(held, MORE_THAN_A_CYCLE, "hold のある組織の行は残る");
    report.deferred
}
