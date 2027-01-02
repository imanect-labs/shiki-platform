//! 組織を離れた人の、パスワード付き共有リンクで付いた権限の片付け（#395・PIT-53）の結合テスト。
//!
//! 実 Postgres と OpenFGA が必要（`STORAGE_TEST_DATABASE_URL`・`OPENFGA_TEST_URL`）。掃除は DB の全部を見るので、
//! 共有の DB で流すとほかのテストの権限まで消す。テストごとに専用の DB を作る。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic,
    clippy::cognitive_complexity
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject, TenantId,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::object_store::S3Config;
use storage::{
    GeneralAccessLevel, Joining, LinkGrantHolder, LinkGrantRelease, ObjectStore, S3ObjectStore,
    ShareLink, ShareRole, ShareTarget, StorageError, StorageService,
};
use tokio::sync::oneshot;
use uuid::Uuid;

#[path = "../../chat/tests/isolated_db/mod.rs"]
mod isolated_db;

use isolated_db::IsolatedDb;

const TENANT: &str = "t1";
const ORG: &str = "acme";
const PASSWORD: &str = "pw-12345";
const ACTOR: &str = "system:test";

/// 止まったことの知らせと、進む合図。
type Gate = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// 実 OpenFGA に流し、判定と剥奪だけを失敗させられるクライアント。
struct Flaky {
    inner: OpenFgaClient,
    fail_check: AtomicBool,
    fail_delete: AtomicBool,
    /// 次の member の判定を、答えを得た後で止める（止まったことを知らせ、合図を待つ）。
    gate: Mutex<Option<Gate>>,
    /// 剥奪がいつも失敗するオブジェクト（`<object>` か `<object>#<relation>`）。
    broken: Mutex<Vec<String>>,
}

fn down() -> AuthzError {
    AuthzError::Unexpected {
        status: 503,
        body: "試しの障害".into(),
    }
}

#[async_trait]
impl AuthzClient for Flaky {
    async fn check(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
        c: Consistency,
    ) -> Result<bool, AuthzError> {
        if self.fail_check.load(Ordering::SeqCst) {
            return Err(down());
        }
        let answer = self.inner.check(s, r, o, c).await;
        let gate = (r == Relation::Member)
            .then(|| self.gate.lock().unwrap().take())
            .flatten();
        if let Some((reached, go)) = gate {
            reached.send(()).unwrap();
            go.await.unwrap();
        }
        answer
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
        let key = format!("{}#{r}", o.as_str());
        let broken = self
            .broken
            .lock()
            .unwrap()
            .iter()
            .any(|b| b == o.as_str() || *b == key);
        if broken || self.fail_delete.load(Ordering::SeqCst) {
            return Err(down());
        }
        self.inner.delete_tuple(s, r, o).await
    }
    async fn read_tuples(
        &self,
        o: &FgaObject,
        r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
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

struct Env {
    service: Arc<StorageService>,
    pool: PgPool,
    fga: Arc<Flaky>,
    _db: IsolatedDb,
}

async fn connect_fga() -> Option<Arc<Flaky>> {
    let Ok(base_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return None;
    };
    let inner = OpenFgaClient::connect(
        reqwest::Client::new(),
        &OpenFgaConfig {
            base_url,
            store_name: format!("shiki-departed-it-{}", Uuid::new_v4().simple()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA へ接続できること");
    Some(Arc::new(Flaky {
        inner,
        fail_check: AtomicBool::new(false),
        fail_delete: AtomicBool::new(false),
        broken: Mutex::default(),
        gate: Mutex::default(),
    }))
}

fn service_on(pool: &PgPool, fga: Arc<Flaky>) -> Arc<StorageService> {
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
    let store_id = fga.inner.store_id().to_string();
    Arc::new(
        StorageService::new(
            pool.clone(),
            store,
            fga,
            Duration::from_secs(300),
            Duration::from_secs(900),
            1024 * 1024,
        )
        .with_authz_store(&store_id),
    )
}

async fn setup() -> Option<Env> {
    let fga = connect_fga().await?;
    let db = IsolatedDb::create("shiki_departed").await?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(db.url())
        .await
        .expect("connect isolated");
    Some(Env {
        service: service_on(&pool, fga.clone()),
        pool,
        fga,
        _db: db,
    })
}

fn ctx(org: &str, uid: &str) -> AuthContext {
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
        TenantId::parse(TENANT).unwrap(),
    )
}

impl Env {
    /// 組織に入れる（低い整合で読む経路からも見えるまで待つ）。
    async fn join(&self, c: &AuthContext) {
        let org = c.ns().organization(c.org());
        self.fga
            .write_tuple(&c.subject(), Relation::Member, &org)
            .await
            .unwrap();
        for _ in 0..200 {
            if self
                .fga
                .check(
                    &c.subject(),
                    Relation::Member,
                    &org,
                    Consistency::MinimizeLatency,
                )
                .await
                .unwrap()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("member が見えない");
    }

    async fn leave(&self, c: &AuthContext) {
        self.fga
            .delete_tuple(
                &c.subject(),
                Relation::Member,
                &c.ns().organization(c.org()),
            )
            .await
            .unwrap();
    }

    async fn member(&self, org: &str, uid: &str) -> AuthContext {
        let c = ctx(org, uid);
        self.join(&c).await;
        c
    }

    async fn folder(&self, owner: &AuthContext, name: &str) -> Uuid {
        self.service
            .create_folder(owner, None, name, None)
            .await
            .unwrap()
            .id
    }

    async fn link(&self, owner: &AuthContext, node: Uuid, role: ShareRole) -> ShareLink {
        self.service
            .create_share_link(
                owner,
                node,
                GeneralAccessLevel::Organization,
                role,
                None,
                Some(PASSWORD),
                None,
                None,
            )
            .await
            .unwrap()
    }

    async fn redeem(&self, c: &AuthContext, link: &ShareLink) -> Result<(), StorageError> {
        self.service
            .redeem_share_link(c, &link.token, Some(PASSWORD), None)
            .await
    }

    /// その人のそのノードの via_link のタプルの本数。
    async fn via_link(&self, c: &AuthContext, node: Uuid) -> usize {
        self.fga
            .read_tuples(&c.ns().folder(&node.to_string()), None)
            .await
            .unwrap()
            .iter()
            .filter(|t| t.user == c.subject().as_str() && t.relation.ends_with("_via_link"))
            .count()
    }

    /// その人のそのノードの台帳の行（有効・取り消し済み）の数。
    async fn rows(&self, c: &AuthContext, node: Uuid) -> (i64, i64) {
        sqlx::query_as(
            "SELECT count(*) FILTER (WHERE revoked_at IS NULL), \
                    count(*) FILTER (WHERE revoked_at IS NOT NULL) \
             FROM node_share_link_grant WHERE tenant_id = $1 AND node_id = $2 AND user_id = $3",
        )
        .bind(TENANT)
        .bind(node)
        .bind(&c.principal().id)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// 片付けが控えた行の数。
    async fn released(&self, link: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM node_share_link_released WHERE tenant_id = $1 AND link_id = $2",
        )
        .bind(TENANT)
        .bind(link)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn can_read(&self, c: &AuthContext, node: Uuid) -> bool {
        self.fga
            .check(
                &c.subject(),
                Relation::Viewer,
                &c.ns().folder(&node.to_string()),
                Consistency::HigherConsistency,
            )
            .await
            .unwrap()
    }

    async fn prepare(&self, c: &AuthContext) -> Joining {
        self.service
            .prepare_joining(c.tenant(), c.org(), &c.principal().id)
            .await
            .unwrap()
    }

    /// 掃除を頭から 1 ページ。
    async fn sweep(&self) -> storage::FormerMemberSweep {
        self.service
            .sweep_link_grants_of_former_members(None, 50)
            .await
            .unwrap()
    }

    async fn clean(&self, c: &AuthContext) -> Result<LinkGrantRelease, StorageError> {
        self.service
            .revoke_link_grants_of_former_member(TENANT, c.org(), &c.principal().id, ACTOR)
            .await
    }
}

/// 離れた人の、その組織の分だけがまとめて片付く。ほかの人・ほかの組織・明示の共有・owner の取り消しには触れない。
#[tokio::test]
async fn leaving_removes_only_that_persons_link_grants_in_that_org() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = env.member(ORG, "bob").await;
    let carol = env.member(ORG, "carol").await;
    let other_owner = env.member("other", "owner2").await;
    let bob_other = env.member("other", "bob").await;

    let doc = env.folder(&owner, "doc").await;
    let second = env.folder(&owner, "second").await;
    let shared = env.folder(&owner, "shared").await;
    let foreign = env.folder(&other_owner, "foreign").await;
    let viewer = env.link(&owner, doc, ShareRole::Viewer).await;
    let editor = env.link(&owner, doc, ShareRole::Editor).await;
    let denied = env.link(&owner, doc, ShareRole::Viewer).await;
    let on_second = env.link(&owner, second, ShareRole::Viewer).await;
    let on_shared = env.link(&owner, shared, ShareRole::Viewer).await;
    let on_foreign = env.link(&other_owner, foreign, ShareRole::Viewer).await;
    for l in [&viewer, &editor, &denied, &on_second, &on_shared] {
        env.redeem(&bob, l).await.unwrap();
    }
    env.redeem(&bob_other, &on_foreign).await.unwrap();
    env.redeem(&carol, &viewer).await.unwrap();
    env.service
        .share_node(
            &owner,
            shared,
            &ShareTarget::User { id: "bob".into() },
            ShareRole::Viewer,
            None,
        )
        .await
        .unwrap();
    // owner が個別に取り消した行。
    env.service
        .revoke_share_link_grant(&owner, denied.link_id, "bob", None)
        .await
        .unwrap();
    assert_eq!(env.via_link(&bob, doc).await, 2);
    assert_eq!(env.rows(&bob, doc).await, (2, 1));

    // いまも member なら何もしない。
    assert_eq!(env.clean(&bob).await.unwrap().revoked_nodes, 0);
    assert_eq!(env.rows(&bob, doc).await, (2, 1));

    env.leave(&bob).await;
    assert_eq!(env.clean(&bob).await.unwrap().revoked_nodes, 3);
    for (node, revoked) in [(doc, 1), (second, 0), (shared, 0)] {
        assert_eq!(env.via_link(&bob, node).await, 0);
        assert_eq!(env.rows(&bob, node).await, (0, revoked));
    }
    assert!(!env.can_read(&bob, doc).await);
    assert!(env.can_read(&bob, shared).await, "明示の共有は残る");
    assert_eq!(
        env.via_link(&carol, doc).await,
        1,
        "残っている人は変わらない"
    );
    assert_eq!(env.rows(&carol, doc).await, (1, 0));
    assert_eq!(
        env.via_link(&bob_other, foreign).await,
        1,
        "別の組織の文書は変わらない"
    );
    assert_eq!(env.rows(&bob_other, foreign).await, (1, 0));

    // 監査: システムを主体に、ノードごとに 1 行がチェーンに残る。
    let audits: Vec<(String, serde_json::Value, bool)> = sqlx::query_as(
        "SELECT actor, metadata, entry_hash IS NOT NULL FROM audit_log \
         WHERE tenant_id = $1 AND org = $2 AND action = 'node.share_link.grant.revoke' \
           AND actor = $3 AND object_id = $4",
    )
    .bind(TENANT)
    .bind(ORG)
    .bind(ACTOR)
    .bind(doc.to_string())
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0].1["reason"], "left_organization");
    assert_eq!(audits[0].1["user_id"], "bob");
    assert_eq!(audits[0].1["link_ids"].as_array().unwrap().len(), 2);
    assert_eq!(audits[0].1["tuple_revoked"], true);
    assert_eq!(audits[0].1["still_viewer"], false);
    assert!(audits[0].2);

    // もう一度呼んでも何も起きない。
    assert_eq!(env.clean(&bob).await.unwrap().revoked_nodes, 0);

    // 戻った人は、パスワードを入れ直せば開ける。owner が取り消したリンクでは開けない。
    env.join(&bob).await;
    assert!(!env.can_read(&bob, doc).await);
    assert!(matches!(
        env.redeem(&bob, &denied).await,
        Err(StorageError::Forbidden)
    ));
    env.redeem(&bob, &viewer).await.unwrap();
    assert!(env.can_read(&bob, doc).await);
}

/// 確かめられない・外せないときは何も消さず、次の掃除で終わる。
#[tokio::test]
async fn failures_remove_nothing_and_the_sweep_finishes_later() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = env.member(ORG, "bob").await;
    let doc = env.folder(&owner, "doc").await;
    let link = env.link(&owner, doc, ShareRole::Editor).await;
    env.redeem(&bob, &link).await.unwrap();
    env.leave(&bob).await;
    let untouched = async || {
        assert_eq!(env.via_link(&bob, doc).await, 1);
        assert_eq!(env.rows(&bob, doc).await, (1, 0));
    };

    env.fga.fail_check.store(true, Ordering::SeqCst);
    assert!(env.clean(&bob).await.is_err());
    let r = env
        .service
        .sweep_link_grants_of_former_members(None, 10)
        .await
        .unwrap();
    assert_eq!((r.failed, r.revoked_nodes), (1, 0));
    env.fga.fail_check.store(false, Ordering::SeqCst);
    untouched().await;

    env.fga.fail_delete.store(true, Ordering::SeqCst);
    assert!(env.clean(&bob).await.is_err());
    env.fga.fail_delete.store(false, Ordering::SeqCst);
    untouched().await;

    // つなぐ先のストアを間違えると全員が member でないように見える。行が指すタプルが無いので、台帳を消さない。ノードと
    // 持ち主のタプルまで揃った古い写しでも同じ。
    let other = connect_fga().await.unwrap();
    for with_owner in [false, true] {
        if with_owner {
            other
                .write_tuple(
                    &owner.subject(),
                    Relation::Owner,
                    &owner.ns().folder(&doc.to_string()),
                )
                .await
                .unwrap();
        }
        let wrong = service_on(&env.pool, other.clone());
        let r = wrong
            .sweep_link_grants_of_former_members(None, 10)
            .await
            .unwrap();
        assert_eq!((r.failed, r.revoked_nodes, r.unconfirmed), (0, 0, 1));
        let direct = wrong
            .revoke_link_grants_of_former_member(TENANT, ORG, "bob", ACTOR)
            .await
            .unwrap();
        assert_eq!((direct.revoked_nodes, direct.unconfirmed), (0, 1));
    }
    untouched().await;

    // テナントの撤去・移行の間は手を出さない。
    let mut busy = env.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 118488))")
        .bind(TENANT)
        .execute(&mut *busy)
        .await
        .unwrap();
    assert_eq!(env.clean(&bob).await.unwrap().revoked_nodes, 0);
    busy.rollback().await.unwrap();
    untouched().await;

    // この人の member はもう外れているが、掃除が台帳から見つけて終える。タイマから回す。
    let timer = storage::former_member_timer::spawn_with(
        env.service.clone(),
        Duration::ZERO,
        Duration::from_millis(50),
    );
    for _ in 0..200 {
        if env.rows(&bob, doc).await == (0, 0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    timer.abort();
    assert_eq!(env.rows(&bob, doc).await, (0, 0));
    assert_eq!(env.via_link(&bob, doc).await, 0);
}

/// 解錠と片付けが重なっても、台帳から参照されないタプルを残さない。member の確認の後に付いた権限は次の掃除で消える。
#[tokio::test]
async fn a_redeem_racing_with_the_cleanup_leaves_no_orphan_tuple() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = env.member(ORG, "bob").await;
    let doc = env.folder(&owner, "doc").await;
    let link = env.link(&owner, doc, ShareRole::Viewer).await;

    // 解錠を「member の確認の後・ノードのロックの前」で止め、その間に離れて片付けまで終わらせる。
    let mut gate = env.pool.begin().await.unwrap();
    let key: i64 = sqlx::query_scalar("SELECT hashtextextended('share_link:' || $1, 0)")
        .bind(doc.to_string())
        .fetch_one(&mut *gate)
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(key)
        .execute(&mut *gate)
        .await
        .unwrap();
    let redeem = tokio::spawn({
        let (service, bob, token) = (env.service.clone(), bob.clone(), link.token.clone());
        async move {
            service
                .redeem_share_link(&bob, &token, Some(PASSWORD), None)
                .await
        }
    });
    let mut waiting = false;
    for _ in 0..400 {
        waiting = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))",
        )
        .fetch_one(&env.pool)
        .await
        .unwrap();
        if waiting {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(waiting, "解錠がロック待ちに入る");
    env.leave(&bob).await;
    assert_eq!(
        env.clean(&bob).await.unwrap().revoked_nodes,
        0,
        "まだ行が無い"
    );
    gate.rollback().await.unwrap();
    redeem.await.unwrap().unwrap();
    // タプルには必ず台帳の行がある。
    assert_eq!(env.via_link(&bob, doc).await, 1);
    assert_eq!(env.rows(&bob, doc).await, (1, 0));
    let r = env
        .service
        .sweep_link_grants_of_former_members(None, 10)
        .await
        .unwrap();
    assert_eq!(r.revoked_nodes, 1);
    assert_eq!(env.via_link(&bob, doc).await, 0);
    assert_eq!(env.rows(&bob, doc).await, (0, 0));

    // 同時に走らせても、タプルだけが残ることはない。
    for _ in 0..10 {
        env.join(&bob).await;
        let left = async {
            env.leave(&bob).await;
            env.clean(&bob).await
        };
        let (_, cleaned) = tokio::join!(env.redeem(&bob, &link), left);
        cleaned.unwrap();
        if env.via_link(&bob, doc).await > 0 {
            assert_eq!(env.rows(&bob, doc).await, (1, 0), "行の無いタプルが残った");
        }
        env.service
            .sweep_link_grants_of_former_members(None, 10)
            .await
            .unwrap();
        assert_eq!(env.via_link(&bob, doc).await, 0);
        assert_eq!(env.rows(&bob, doc).await, (0, 0));
    }
}

/// 掃除は少しずつ進んで 1 周し、離れた人だけを片付ける。続けて失敗したら止まり、位置は進める。
#[tokio::test]
async fn the_sweep_pages_through_everyone_and_stops_on_repeated_failures() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let doc = env.folder(&owner, "doc").await;
    let link = env.link(&owner, doc, ShareRole::Viewer).await;
    let mut people = Vec::new();
    for i in 0..5 {
        let c = env.member(ORG, &format!("u{i}")).await;
        env.redeem(&c, &link).await.unwrap();
        people.push(c);
    }
    for i in [1, 4] {
        env.leave(&people[i]).await;
    }

    env.fga.fail_check.store(true, Ordering::SeqCst);
    let r = env
        .service
        .sweep_link_grants_of_former_members(None, 10)
        .await
        .unwrap();
    env.fga.fail_check.store(false, Ordering::SeqCst);
    assert_eq!((r.checked, r.failed), (3, 3), "3 人続けて失敗したら止める");
    let expected = LinkGrantHolder {
        tenant_id: TENANT.into(),
        user_id: "u2".into(),
    };
    assert_eq!(r.next, Some(expected), "次の回は、終えた人の次から");

    let (mut after, mut checked, mut revoked, mut pages) = (None, 0, 0, 0);
    loop {
        let r = env
            .service
            .sweep_link_grants_of_former_members(after.as_ref(), 2)
            .await
            .unwrap();
        checked += r.checked;
        revoked += r.revoked_nodes;
        pages += 1;
        after = r.next;
        if after.is_none() {
            break;
        }
        if pages == 1 {
            let expected = LinkGrantHolder {
                tenant_id: TENANT.into(),
                user_id: "u1".into(),
            };
            assert_eq!(after, Some(expected));
        }
        assert!(pages < 10);
    }
    assert_eq!((checked, revoked, pages), (5, 2, 3));
    for (i, c) in people.iter().enumerate() {
        let left = i == 1 || i == 4;
        assert_eq!(env.via_link(c, doc).await, usize::from(!left), "u{i}");
        assert_eq!(env.rows(c, doc).await, (i64::from(!left), 0), "u{i}");
    }
}

/// 直らない失敗が続いても、その後ろの人・後ろのノードの片付けを止め続けない。
#[tokio::test]
async fn persistent_failures_do_not_starve_the_rest() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let other_owner = env.member("other", "owner2").await;
    // 片付けが毎回失敗するノード。
    let broken = |node: Uuid| {
        let object = owner.ns().folder(&node.to_string());
        env.fga
            .broken
            .lock()
            .unwrap()
            .push(object.as_str().to_string());
    };

    // 先頭の 3 人は片付けられない。3 人目は 2 つの組織の文書を開いていて、後の組織（other）のほうは片付けられる。
    let bad = env.folder(&owner, "bad").await;
    let good = env.folder(&owner, "good").await;
    let good_other = env.folder(&other_owner, "good-other").await;
    let bad_link = env.link(&owner, bad, ShareRole::Viewer).await;
    let good_link = env.link(&owner, good, ShareRole::Viewer).await;
    let other_link = env.link(&other_owner, good_other, ShareRole::Viewer).await;
    let mut stuck = Vec::new();
    for id in ["a1", "a2", "a3"] {
        let c = env.member(ORG, id).await;
        env.redeem(&c, &bad_link).await.unwrap();
        stuck.push(c);
    }
    let third_other = env.member("other", "a3").await;
    env.redeem(&third_other, &other_link).await.unwrap();
    let last = env.member(ORG, "b1").await;
    env.redeem(&last, &good_link).await.unwrap();

    // 1 人が多くの文書を開いていて、先に回る 5 つが片付けられない。
    let many = env.member(ORG, "c1").await;
    let mut nodes = Vec::new();
    for i in 0..6 {
        let node = env.folder(&owner, &format!("many-{i}")).await;
        let link = env.link(&owner, node, ShareRole::Viewer).await;
        env.redeem(&many, &link).await.unwrap();
        nodes.push(node);
    }
    nodes.sort();
    for node in nodes.iter().take(5).chain([&bad]) {
        broken(*node);
    }
    for c in stuck.iter().chain([&third_other, &last, &many]) {
        env.leave(c).await;
    }

    // 1 ページに全員が収まる大きさで、タイマと同じく続きの位置を渡して回す。
    let mut after = None;
    for _ in 0..6 {
        after = env
            .service
            .sweep_link_grants_of_former_members(after.as_ref(), 200)
            .await
            .unwrap()
            .next;
    }
    assert_eq!(
        env.rows(&third_other, good_other).await,
        (0, 0),
        "同じ人の後の組織"
    );
    assert_eq!(env.rows(&last, good).await, (0, 0), "後ろの人");
    assert_eq!(env.rows(&many, nodes[5]).await, (0, 0), "後ろのノード");
    for c in &stuck {
        assert_eq!(env.rows(c, bad).await, (1, 0), "片付けられない行は残る");
    }
}

/// いま member の人でも、入った時刻より前の付与は片付く。入った時刻より後の解錠は残る。
#[tokio::test]
async fn grants_from_before_the_join_time_are_released() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = env.member(ORG, "bob").await;
    let old = env.folder(&owner, "old").await;
    let again = env.folder(&owner, "again").await;
    let old_link = env.link(&owner, old, ShareRole::Viewer).await;
    let first = env.link(&owner, again, ShareRole::Viewer).await;
    let second = env.link(&owner, again, ShareRole::Viewer).await;
    for l in [&old_link, &first, &second] {
        env.redeem(&bob, l).await.unwrap();
    }

    // 直後の片付けは失敗させて、掃除に任せる。
    env.leave(&bob).await;
    env.fga.fail_delete.store(true, Ordering::SeqCst);
    assert!(env.clean(&bob).await.is_err());
    env.fga.fail_delete.store(false, Ordering::SeqCst);
    assert_eq!(
        env.prepare(&bob).await,
        Joining::Absent { prior_grants: true }
    );
    env.join(&bob).await;
    // 1 本だけ解錠し直す。
    env.redeem(&bob, &first).await.unwrap();

    let r = env
        .service
        .sweep_link_grants_of_former_members(None, 10)
        .await
        .unwrap();
    assert_eq!((r.revoked_nodes, r.failed), (2, 0));
    assert_eq!(env.rows(&bob, old).await, (0, 0));
    assert!(!env.can_read(&bob, old).await);
    assert_eq!(env.rows(&bob, again).await, (1, 0), "解錠し直した行は残る");
    assert!(env.can_read(&bob, again).await);

    // 2 周目は何もしない。
    let r = env
        .service
        .sweep_link_grants_of_former_members(None, 10)
        .await
        .unwrap();
    assert_eq!((r.revoked_nodes, r.failed, r.unconfirmed), (0, 0, 0));
}

/// 片付けで行が消えた後の owner の個別取消も残り、本人は解錠し直せない。
#[tokio::test]
async fn owner_revocation_after_the_cleanup_is_durable() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = env.member(ORG, "bob").await;
    let doc = env.folder(&owner, "doc").await;
    let link = env.link(&owner, doc, ShareRole::Viewer).await;
    let other = env.link(&owner, doc, ShareRole::Viewer).await;
    env.redeem(&bob, &link).await.unwrap();
    env.leave(&bob).await;
    assert_eq!(env.clean(&bob).await.unwrap().revoked_nodes, 1);
    assert_eq!(env.rows(&bob, doc).await, (0, 0));

    // 解錠したことの無い人・リンクへの取消は、今までどおり何も残さない（後から解錠できる）。
    let carol = env.member(ORG, "carol").await;
    for (link_id, user) in [(link.link_id, "carol"), (other.link_id, "bob")] {
        env.service
            .revoke_share_link_grant(&owner, link_id, user, None)
            .await
            .unwrap();
    }
    assert_eq!(env.rows(&carol, doc).await, (0, 0));
    assert_eq!(env.rows(&bob, doc).await, (0, 0));
    env.redeem(&carol, &link).await.unwrap();

    // 片付けの監査の行が保持期間で消えた後でも、取消は効く。
    let purged = sqlx::query(
        "DELETE FROM audit_log WHERE tenant_id = $1 AND metadata->>'reason' = 'left_organization'",
    )
    .bind(TENANT)
    .execute(&env.pool)
    .await
    .unwrap();
    assert_eq!(purged.rows_affected(), 1);

    for _ in 0..2 {
        env.service
            .revoke_share_link_grant(&owner, link.link_id, "bob", None)
            .await
            .unwrap();
        assert_eq!(env.rows(&bob, doc).await, (0, 1));
    }
    env.join(&bob).await;
    assert!(matches!(
        env.redeem(&bob, &link).await,
        Err(StorageError::Forbidden)
    ));
    assert!(!env.can_read(&bob, doc).await);

    // 控えは、リンクを失効すると消える（有効な付与が残っていないリンクでも）。
    env.leave(&carol).await;
    assert_eq!(env.clean(&carol).await.unwrap().revoked_nodes, 1);
    assert_eq!(env.released(link.link_id).await, 2);
    env.service
        .revoke_share_link(&owner, link.link_id, None)
        .await
        .unwrap();
    assert_eq!(env.released(link.link_id).await, 0);
}

/// 途中で失敗しても、外し終えた分の行は残さない。via_link になる前の版の解錠の行は、残して知らせる。
#[tokio::test]
async fn interrupted_cleanup_finishes_and_legacy_grants_are_kept() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = env.member(ORG, "bob").await;
    let doc = env.folder(&owner, "doc").await;
    let legacy = env.folder(&owner, "legacy").await;
    for (node, role) in [
        (doc, ShareRole::Viewer),
        (doc, ShareRole::Editor),
        (legacy, ShareRole::Viewer),
    ] {
        let link = env.link(&owner, node, role).await;
        env.redeem(&bob, &link).await.unwrap();
    }
    // legacy は、旧い版と同じく viewer に書いた状態にする。
    let (me, object) = (bob.subject(), bob.ns().folder(&legacy.to_string()));
    env.fga
        .delete_tuple(&me, Relation::ViewerViaLink, &object)
        .await
        .unwrap();
    env.fga
        .write_tuple(&me, Relation::Viewer, &object)
        .await
        .unwrap();
    env.leave(&bob).await;

    // タプルを外した後の commit を 2 度続けて失敗させる（sequence は巻き戻らない）。
    for sql in [
        "CREATE SEQUENCE fail_once",
        "CREATE FUNCTION fail_once() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
           IF nextval('fail_once') <= 2 THEN RAISE EXCEPTION 'commit'; END IF; RETURN NULL; END $$",
        "CREATE CONSTRAINT TRIGGER fail_once AFTER DELETE ON node_share_link_grant \
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_once()",
    ] {
        sqlx::query(sql).execute(&env.pool).await.unwrap();
    }
    for _ in 0..2 {
        assert!(env.clean(&bob).await.is_err());
        assert_eq!(env.via_link(&bob, doc).await, 0, "タプルは外れている");
        assert_eq!(env.rows(&bob, doc).await, (2, 0), "行は次の回まで残る");
    }
    // 中断した分は、いま member でも次の掃除が終える。
    env.join(&bob).await;
    let r = env
        .service
        .sweep_link_grants_of_former_members(None, 10)
        .await
        .unwrap();
    assert_eq!((r.revoked_nodes, r.failed), (1, 0));
    env.leave(&bob).await;
    let r = env
        .service
        .sweep_link_grants_of_former_members(None, 10)
        .await
        .unwrap();
    assert_eq!((r.revoked_nodes, r.unconfirmed), (0, 1));
    let (holder, node) = r.sample.unwrap();
    assert_eq!((holder.user_id.as_str(), node), ("bob", legacy));
    assert_eq!(env.rows(&bob, doc).await, (0, 0));
    assert_eq!(env.via_link(&bob, doc).await, 0);
    assert_eq!(
        env.rows(&bob, legacy).await,
        (1, 0),
        "出自の手がかりを消さない"
    );
    assert!(
        env.can_read(&bob, legacy).await,
        "明示の共有と見分けられない"
    );
    let nodes: Vec<(String, bool)> = sqlx::query_as(
        "SELECT object_id, (metadata->>'tuple_revoked')::bool FROM audit_log \
         WHERE tenant_id = $1 AND org = $2 AND action = 'node.share_link.grant.revoke'",
    )
    .bind(TENANT)
    .bind(ORG)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        nodes,
        [(doc.to_string(), true)],
        "片付けた 1 件だけを記録する"
    );

    // 残した行は、owner の個別取消で終わらせられる（掃除の対象から外れる）。
    let link: Uuid = sqlx::query_scalar(
        "SELECT link_id FROM node_share_link_grant WHERE tenant_id = $1 AND node_id = $2",
    )
    .bind(TENANT)
    .bind(legacy)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    env.service
        .revoke_share_link_grant(&owner, link, "bob", None)
        .await
        .unwrap();
    let r = env
        .service
        .sweep_link_grants_of_former_members(None, 10)
        .await
        .unwrap();
    assert_eq!((r.checked, r.unconfirmed), (0, 0));
}

/// 2 つの role のうち片方だけ外せたときも、外せたほうの行は消え、残りは次の回に終わる。
#[tokio::test]
async fn partial_tuple_failures_do_not_strand_rows() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = env.member(ORG, "bob").await;
    let doc = env.folder(&owner, "doc").await;
    for role in [ShareRole::Viewer, ShareRole::Editor] {
        let link = env.link(&owner, doc, role).await;
        env.redeem(&bob, &link).await.unwrap();
    }
    env.leave(&bob).await;
    let key = format!(
        "{}#{}",
        bob.ns().folder(&doc.to_string()).as_str(),
        Relation::EditorViaLink
    );
    env.fga.broken.lock().unwrap().push(key);
    assert!(env.clean(&bob).await.is_err());
    assert_eq!(env.rows(&bob, doc).await, (1, 0));
    assert_eq!(env.via_link(&bob, doc).await, 1);
    env.fga.broken.lock().unwrap().clear();
    let r = env.clean(&bob).await.unwrap();
    assert_eq!((r.revoked_nodes, r.unconfirmed), (1, 0));
    assert_eq!(env.rows(&bob, doc).await, (0, 0));
    assert_eq!(env.via_link(&bob, doc).await, 0);
}

/// ノードのロックを握る（解錠を、member の確認の後・commit の前で止める）。
async fn hold_node(pool: &PgPool, node: Uuid) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('share_link:' || $1, 0))")
        .bind(node.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn wait_for_lock_waiter(pool: &PgPool) {
    for _ in 0..400 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("ロック待ちが現れない");
}

/// 解錠は、commit した時刻ではなく member を確かめた時刻で判定する。
#[tokio::test]
async fn a_redeem_is_judged_by_when_membership_was_checked() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = env.member(ORG, "bob").await;
    let doc = env.folder(&owner, "doc").await;
    let link = env.link(&owner, doc, ShareRole::Viewer).await;

    let gate = hold_node(&env.pool, doc).await;
    let redeem = tokio::spawn({
        let (service, bob, token) = (env.service.clone(), bob.clone(), link.token.clone());
        async move {
            service
                .redeem_share_link(&bob, &token, Some(PASSWORD), None)
                .await
        }
    });
    wait_for_lock_waiter(&env.pool).await;
    env.leave(&bob).await;
    // まだ commit していないので、残っている権限は見つからない。
    assert_eq!(
        env.prepare(&bob).await,
        Joining::Absent {
            prior_grants: false
        }
    );
    env.join(&bob).await;
    gate.rollback().await.unwrap();
    redeem.await.unwrap().unwrap();
    assert_eq!(env.via_link(&bob, doc).await, 1);

    assert_eq!(env.sweep().await.revoked_nodes, 1);
    assert_eq!(env.via_link(&bob, doc).await, 0);
    assert_eq!(env.rows(&bob, doc).await, (0, 0));
    // 入った時刻より後の解錠は残る。
    env.redeem(&bob, &link).await.unwrap();
    assert_eq!(env.sweep().await.revoked_nodes, 0);
    assert!(env.can_read(&bob, doc).await);
}

/// 遅れて終わった同期があっても、新しい解錠は片付けない。
#[tokio::test]
async fn a_late_sync_keeps_newer_grants() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = ctx(ORG, "bob");
    let doc = env.folder(&owner, "doc").await;
    let link = env.link(&owner, doc, ShareRole::Viewer).await;

    // 1 つ目の同期が「member でない」と読んだところで止まる。
    let (reached_tx, reached) = oneshot::channel();
    let (go, go_rx) = oneshot::channel();
    *env.fga.gate.lock().unwrap() = Some((reached_tx, go_rx));
    let late = tokio::spawn({
        let (service, bob) = (env.service.clone(), bob.clone());
        async move { service.prepare_joining(bob.tenant(), ORG, "bob").await }
    });
    reached.await.unwrap();
    // その間に、2 つ目の同期が組織へ入れ、本人が解錠する。
    assert!(matches!(env.prepare(&bob).await, Joining::Absent { .. }));
    env.join(&bob).await;
    env.redeem(&bob, &link).await.unwrap();
    go.send(()).unwrap();
    assert_eq!(
        late.await.unwrap().unwrap(),
        Joining::Absent {
            prior_grants: false
        }
    );

    assert_eq!(env.sweep().await.revoked_nodes, 0);
    assert!(env.can_read(&bob, doc).await);
    assert_eq!(env.prepare(&bob).await, Joining::AlreadyMember);
}

/// テナントの作成の API も、member を付ける前に入った時刻を残す。
#[tokio::test]
async fn provisioning_an_admin_records_the_join_time() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = env.member(ORG, "bob").await;
    let doc = env.folder(&owner, "doc").await;
    let link = env.link(&owner, doc, ShareRole::Viewer).await;
    env.redeem(&bob, &link).await.unwrap();
    env.leave(&bob).await;
    for _ in 0..2 {
        // 2 回目はすでに member で、何も変わらない。
        env.service
            .provision_tenant_admin(TENANT, ORG, "bob", ACTOR)
            .await
            .unwrap();
    }
    assert_eq!(env.sweep().await.revoked_nodes, 1);
    assert_eq!(env.via_link(&bob, doc).await, 0);
    env.redeem(&bob, &link).await.unwrap();
    assert_eq!(env.sweep().await.revoked_nodes, 0);
}

/// 別のストアにつないだサーバーは、外し始めた片付けを引き継がず、そこで付けた member の記録も正しいストアに影響しない。
#[tokio::test]
async fn a_server_on_another_store_neither_finishes_nor_reclaims() {
    let Some(env) = setup().await else { return };
    let owner = env.member(ORG, "owner").await;
    let bob = env.member(ORG, "bob").await;
    let carol = env.member(ORG, "carol").await;
    let doc = env.folder(&owner, "doc").await;
    let link = env.link(&owner, doc, ShareRole::Viewer).await;
    env.redeem(&bob, &link).await.unwrap();
    env.redeem(&carol, &link).await.unwrap();
    env.leave(&bob).await;
    // 正しいストアのサーバーが、印を commit したところで止まった状態。
    sqlx::query(
        "UPDATE node_share_link_grant SET release_started_at = now(), release_store = $3 \
         WHERE tenant_id = $1 AND user_id = $2",
    )
    .bind(TENANT)
    .bind("bob")
    .bind(env.fga.inner.store_id())
    .execute(&env.pool)
    .await
    .unwrap();

    let wrong = service_on(&env.pool, connect_fga().await.unwrap());
    for c in [&bob, &carol] {
        wrong
            .prepare_joining(c.tenant(), ORG, &c.principal().id)
            .await
            .unwrap();
    }
    let r = wrong
        .sweep_link_grants_of_former_members(None, 50)
        .await
        .unwrap();
    assert_eq!((r.revoked_nodes, r.unconfirmed), (0, 2));
    for c in [&bob, &carol] {
        assert_eq!(env.rows(c, doc).await, (1, 0), "台帳を消さない");
        assert_eq!(env.via_link(c, doc).await, 1);
    }
    let started: bool = sqlx::query_scalar(
        "SELECT release_started_at IS NOT NULL FROM node_share_link_grant \
         WHERE tenant_id = $1 AND user_id = 'bob'",
    )
    .bind(TENANT)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert!(started, "印も残す");

    // 正しいストアのサーバーは続きを終え、在籍中の人には触れない。
    assert_eq!(env.sweep().await.revoked_nodes, 1);
    assert_eq!(env.rows(&bob, doc).await, (0, 0));
    assert_eq!(env.rows(&carol, doc).await, (1, 0));
    assert_eq!(env.via_link(&carol, doc).await, 1);
}
