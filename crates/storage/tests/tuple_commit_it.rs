//! FGA のタプルと commit の区間を、呼ぶ側のフューチャを捨てても最後まで走らせる（BUG-134）の結合テスト。
//! 実 Postgres・RustFS・OpenFGA が必要。
//!
//! `STORAGE_TEST_DATABASE_URL` と `OPENFGA_TEST_URL` が設定されている時のみ実行する（未設定ならスキップ・
//! `SHIKI_REQUIRE_IT=1` なら失敗）。
//!
//! 本物の AuthzClient を包む [`Gated`] で、決めたタプルの書き込み（外し）の前か後で区間を止め、止まったのを確かめて
//! から呼ぶ側のフューチャを捨てる。時間で打ち切ると区間の前か後で切れて揺れる（BUG-164 の型）ので、時間は
//! 「別のタスクが終わるのを待つ上限」にだけ使う。その後に、行とタプル（共有なら監査の行とタプル）が両方あるか、
//! 両方無いことを確かめる。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::pedantic,
    clippy::cognitive_complexity
)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use authz::client::{CheckTuple, OpenFgaClient, OpenFgaConfig, ReadTupleKey};
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal, Relation,
    Subject,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::{
    object_store::S3Config, GeneralAccessLevel, ObjectStore, OnNameTaken, S3ObjectStore, ShareRole,
    ShareTarget, StorageError, StorageService,
};
use tokio::sync::oneshot;
use uuid::Uuid;

const TENANT: &str = "default";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Write,
    Delete,
}

/// 本物へ渡す前に止めるか、渡した後に止めるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum When {
    Before,
    After,
}

/// 止めた書き込み（外し）の続け方。
enum Release {
    /// そのまま進める（Before なら本物へ渡す・After なら本物の結果を返す）。
    Go,
    /// `Err` を返す（Before なら本物へ渡さない・After なら適用した後に `Err`）。
    Fail,
}

struct Gate {
    op: Op,
    relation: Relation,
    when: When,
    reached: oneshot::Sender<()>,
    release: oneshot::Receiver<Release>,
}

/// check を止める関所（着いた合図・続けてよい合図）。
type CheckGate = (oneshot::Sender<()>, oneshot::Receiver<Release>);

/// 本物の OpenFGA へ渡しつつ、決めた 1 つの書き込み（外し）を関所で止める・適用した後に `Err` を返す。
struct Gated {
    inner: Arc<dyn AuthzClient>,
    gate: Mutex<Option<Gate>>,
    /// 次の check を 1 回だけ、本物の答えを得た後で止める。
    check_gate: Mutex<Option<CheckGate>>,
    /// 書き込みをすべて、本物へ渡さずに `Err` で返す（認可のサーバが落ちている形）。
    fail_writes: AtomicBool,
    /// 立てている間、書き込みと外しを本物へ渡す前で待たせる（認可のサーバが遅い形）。
    stall_writes: AtomicBool,
    /// いま待たせている書き込みの数。
    stalled: AtomicUsize,
    /// この relation の書き込みは、適用した後に `Err` を返す（応答だけ失われた形）。
    fail_after_apply: Mutex<Option<Relation>>,
}

fn fake_err() -> AuthzError {
    AuthzError::Unexpected {
        status: 503,
        body: "gated".into(),
    }
}

impl Gated {
    fn arm(
        &self,
        op: Op,
        relation: Relation,
        when: When,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<Release>) {
        let (reached, reached_rx) = oneshot::channel();
        let (release_tx, release) = oneshot::channel();
        *self.gate.lock().unwrap() = Some(Gate {
            op,
            relation,
            when,
            reached,
            release,
        });
        (reached_rx, release_tx)
    }

    fn arm_check(&self) -> (oneshot::Receiver<()>, oneshot::Sender<Release>) {
        let (reached, reached_rx) = oneshot::channel();
        let (release_tx, release) = oneshot::channel();
        *self.check_gate.lock().unwrap() = Some((reached, release));
        (reached_rx, release_tx)
    }

    fn take_gate(&self, op: Op, relation: Relation) -> Option<Gate> {
        let mut g = self.gate.lock().unwrap();
        if g.as_ref()
            .is_some_and(|g| g.op == op && g.relation == relation)
        {
            g.take()
        } else {
            None
        }
    }

    /// 関所を通す。`Err` を返すなら、その誤りで返す。
    async fn pass(gate: Gate) -> Result<(), AuthzError> {
        let _ = gate.reached.send(());
        match gate.release.await {
            Ok(Release::Go) => Ok(()),
            Ok(Release::Fail) | Err(_) => Err(fake_err()),
        }
    }

    async fn gated<F>(&self, op: Op, relation: Relation, call: F) -> Result<bool, AuthzError>
    where
        F: std::future::Future<Output = Result<bool, AuthzError>>,
    {
        if op == Op::Write && self.fail_writes.load(Ordering::SeqCst) {
            return Err(fake_err());
        }
        if self.stall_writes.load(Ordering::SeqCst) {
            self.stalled.fetch_add(1, Ordering::SeqCst);
            while self.stall_writes.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            self.stalled.fetch_sub(1, Ordering::SeqCst);
        }
        let gate = self.take_gate(op, relation);
        let (before, after) = match gate {
            Some(g) if g.when == When::Before => (Some(g), None),
            Some(g) => (None, Some(g)),
            None => (None, None),
        };
        if let Some(g) = before {
            Self::pass(g).await?;
        }
        let r = call.await;
        if let Some(g) = after {
            Self::pass(g).await?;
        }
        if op == Op::Write && *self.fail_after_apply.lock().unwrap() == Some(relation) {
            r?;
            return Err(fake_err());
        }
        r
    }
}

#[async_trait]
impl AuthzClient for Gated {
    async fn check(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
        c: Consistency,
    ) -> Result<bool, AuthzError> {
        let answer = self.inner.check(s, r, o, c).await;
        let gate = self.check_gate.lock().unwrap().take();
        if let Some((reached, release)) = gate {
            let _ = reached.send(());
            let _ = release.await;
        }
        answer
    }
    async fn batch_check(
        &self,
        items: &[CheckTuple],
        c: Consistency,
    ) -> Result<Vec<bool>, AuthzError> {
        self.inner.batch_check(items, c).await
    }
    async fn write_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.gated(Op::Write, r, self.inner.write_tuple(s, r, o))
            .await
    }
    async fn delete_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.gated(Op::Delete, r, self.inner.delete_tuple(s, r, o))
            .await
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

struct Ctx {
    service: StorageService,
    pool: PgPool,
    /// 本物（関所を通らない・確かめと seed に使う）。
    fga: Arc<dyn AuthzClient>,
    gated: Arc<Gated>,
}

async fn setup() -> Option<Ctx> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let Ok(openfga_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return None;
    };
    let s3_endpoint = std::env::var("STORAGE_TEST_S3_ENDPOINT")
        .unwrap_or_else(|_| "http://localhost:9000".into());
    let access_key =
        std::env::var("STORAGE_TEST_S3_ACCESS_KEY").unwrap_or_else(|_| "minioadmin".into());
    let secret_key =
        std::env::var("STORAGE_TEST_S3_SECRET_KEY").unwrap_or_else(|_| "minioadmin".into());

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
            base_url: openfga_url,
            store_name: format!("shiki-tuple-commit-it-{}", Uuid::new_v4().simple()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA へ接続できること");
    let fga: Arc<dyn AuthzClient> = Arc::new(fga);
    let gated = Arc::new(Gated {
        inner: fga.clone(),
        gate: Mutex::new(None),
        check_gate: Mutex::new(None),
        fail_writes: AtomicBool::new(false),
        stall_writes: AtomicBool::new(false),
        stalled: AtomicUsize::new(0),
        fail_after_apply: Mutex::new(None),
    });

    let s3 = S3Config {
        internal_endpoint: s3_endpoint.clone(),
        public_endpoint: s3_endpoint,
        bucket: "shiki-it-blobs".into(),
        access_key,
        secret_key,
        region: "us-east-1".into(),
        presign_get_ttl_secs: 300,
        presign_put_ttl_secs: 900,
        cors_allowed_origins: vec![],
    };
    let store: Arc<dyn ObjectStore> = Arc::new(S3ObjectStore::new(&s3));
    store.ensure_bucket().await.expect("バケット準備");

    let service = StorageService::new(
        pool.clone(),
        store,
        gated.clone(),
        Duration::from_secs(300),
        Duration::from_secs(900),
        5 * 1024 * 1024 * 1024,
    );
    Some(Ctx {
        service,
        pool,
        fga,
        gated,
    })
}

fn make_ctx(org: &str, uid: &str) -> AuthContext {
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
        authz::TenantId::parse(TENANT).unwrap(),
    )
}

/// org のメンバーを seed し、見えるまで待つ（作成の認可は member@org）。
async fn new_member(c: &Ctx, org: &str) -> AuthContext {
    let ctx = make_ctx(org, &format!("tcuser{}", Uuid::new_v4().simple()));
    let org_obj = ctx.ns().organization(org);
    c.fga
        .write_tuple(&ctx.subject(), Relation::Member, &org_obj)
        .await
        .expect("member tuple seed");
    for _ in 0..200 {
        if c.fga
            .check(
                &ctx.subject(),
                Relation::Member,
                &org_obj,
                Consistency::MinimizeLatency,
            )
            .await
            .expect("member check")
        {
            seed_share_targets(c, &ctx).await;
            return ctx;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("seed した org member タプルが見えませんでした");
}

/// 共有の相手の id。テナントはテストで共用で、名簿は 1 テナント 1 人 1 組織なので、組織ごとに分ける。
fn peer(owner: &AuthContext) -> String {
    format!("peer-{}", owner.org())
}

/// 共有の相手（人・部署）を `owner` の組織の名簿に載せる。
async fn seed_share_targets(c: &Ctx, owner: &AuthContext) {
    let peer = peer(owner);
    for id in [
        peer.clone(),
        format!("kept-{peer}"),
        format!("fresh-{peer}"),
    ] {
        shiki_testenv::directory::add_user(&c.pool, owner.tenant_id(), owner.org(), &id).await;
    }
    let dept = format!("sales/{peer}");
    shiki_testenv::directory::add_role(&c.pool, owner.tenant_id(), owner.org(), &dept).await;
}

fn new_org() -> String {
    format!("tcorg{}", Uuid::new_v4().simple())
}

/// オブジェクトに直接張られたタプル（subject, relation）。
async fn tuples_of(fga: &Arc<dyn AuthzClient>, obj: &FgaObject) -> Vec<(String, String)> {
    fga.read_tuples(obj, None)
        .await
        .expect("read_tuples")
        .into_iter()
        .map(|t| (t.user, t.relation))
        .collect()
}

fn has(tuples: &[(String, String)], subject: &Subject, relation: Relation) -> bool {
    tuples
        .iter()
        .any(|(u, r)| u == subject.as_str() && r == relation.as_str())
}

/// 別のタスクが進むのを待つ（打ち切りの点は関所で決めるので、ここの時間は観測の上限だけ）。
async fn eventually<F, Fut>(what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..400 {
        if cond().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("10 秒待っても {what} になりませんでした");
}

/// フォルダの中の生きているファイル（名前で引く）。
async fn file_in(pool: &PgPool, parent: Uuid, name: &str) -> Option<Uuid> {
    sqlx::query_scalar(
        "SELECT id FROM node WHERE tenant_id = $1 AND parent_id = $2 AND name = $3 \
         AND kind = 'file' AND deleted_at IS NULL",
    )
    .bind(TENANT)
    .bind(parent)
    .bind(name)
    .fetch_optional(pool)
    .await
    .unwrap()
}

async fn save(
    c: &Ctx,
    ctx: &AuthContext,
    parent: Uuid,
    name: &str,
    key: &str,
) -> Result<serde_json::Value, StorageError> {
    c.service
        .write_file_internal_idempotent(
            ctx,
            Some(parent),
            name,
            b"# tuple commit",
            "text/markdown",
            OnNameTaken::Fail,
            key,
            "digest-tuple-commit-it",
            None,
        )
        .await
}

/// parent の書き込みの前で止め、呼ぶ側のフューチャを捨てても、区間は commit まで走って行とタプルが両方残る。
/// 冪等の storage.write をやり直すと、dedup で同じノードが返る。
#[tokio::test]
async fn dropped_storage_write_runs_to_commit() {
    let Some(c) = setup().await else { return };
    let org = new_org();
    let ctx = new_member(&c, &org).await;
    let folder = c
        .service
        .create_folder(&ctx, None, "保存先", None)
        .await
        .unwrap();
    let key = format!("wf:tuple-commit:{}", Uuid::new_v4().simple());

    let (reached, release) = c.gated.arm(Op::Write, Relation::Parent, When::Before);
    let call = save(&c, &ctx, folder.id, "捨てた.md", &key);
    tokio::select! {
        r = call => panic!("parent の書き込みの前で止まるはず: {r:?}"),
        _ = reached => {}
    }
    // 呼ぶ側のフューチャは捨てた（owner を書いた後・parent の前）。区間を進める。
    let _ = release.send(Release::Go);

    let pool = c.pool.clone();
    eventually("ファイルの行が commit される", || {
        let pool = pool.clone();
        async move { file_in(&pool, folder.id, "捨てた.md").await.is_some() }
    })
    .await;
    let id = file_in(&c.pool, folder.id, "捨てた.md").await.unwrap();
    let obj = ctx.ns().file(&id.to_string());
    let tuples = tuples_of(&c.fga, &obj).await;
    assert!(
        has(&tuples, &ctx.subject(), Relation::Owner),
        "owner がある: {tuples:?}"
    );
    assert!(
        has(
            &tuples,
            &Subject::object(&ctx.ns().folder(&folder.id.to_string())),
            Relation::Parent
        ),
        "parent がある: {tuples:?}"
    );

    // やり直しは dedup で同じノードを返す（書き込みは 1 回のまま）。
    let again = save(&c, &ctx, folder.id, "捨てた.md", &key).await.unwrap();
    assert_eq!(again["id"], id.to_string(), "{again}");
    let read = c.service.read_file_internal(&ctx, id, None).await.unwrap();
    assert_eq!(read.1, b"# tuple commit");
}

/// parent の書き込みの前で止めて呼ぶ側を捨て、その書き込みが失敗すると、補償で owner も外れ、行も無い。
/// 冪等キーの予約も同じ Tx で巻き戻るので、やり直すと新しく書ける。
#[tokio::test]
async fn dropped_storage_write_compensates_on_parent_error() {
    let Some(c) = setup().await else { return };
    let org = new_org();
    let ctx = new_member(&c, &org).await;
    let folder = c
        .service
        .create_folder(&ctx, None, "保存先", None)
        .await
        .unwrap();
    let key = format!("wf:tuple-commit:{}", Uuid::new_v4().simple());

    // owner の subject で張られた file のタプルを、タスクが外すまで追う（file の id は commit 前なので見えない）。
    let owner_files = || {
        let (fga, subject) = (c.fga.clone(), ctx.subject());
        async move {
            fga.read_subject_objects(&subject, ObjectType::File)
                .await
                .expect("read_subject_objects")
        }
    };
    let (reached, release) = c.gated.arm(Op::Write, Relation::Parent, When::Before);
    let call = save(&c, &ctx, folder.id, "失敗.md", &key);
    tokio::select! {
        r = call => panic!("parent の書き込みの前で止まるはず: {r:?}"),
        _ = reached => {}
    }
    assert_eq!(owner_files().await.len(), 1, "owner は書いた後で止まった");
    let _ = release.send(Release::Fail);

    eventually("補償で owner が外れる", || {
        let files = owner_files();
        async move { files.await.is_empty() }
    })
    .await;
    assert_eq!(
        file_in(&c.pool, folder.id, "失敗.md").await,
        None,
        "行も無い"
    );

    // 予約も巻き戻ったので、やり直すと新しく書ける（行とタプルが両方ある）。
    let again = save(&c, &ctx, folder.id, "失敗.md", &key).await.unwrap();
    let id = file_in(&c.pool, folder.id, "失敗.md").await.unwrap();
    assert_eq!(again["id"], id.to_string());
    let tuples = tuples_of(&c.fga, &ctx.ns().file(&id.to_string())).await;
    assert!(has(&tuples, &ctx.subject(), Relation::Owner), "{tuples:?}");
}

/// 共有リンクの台帳の行（redeem した人）。
async fn grant_rows(pool: &PgPool, link_id: Uuid, user_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM node_share_link_grant \
         WHERE tenant_id = $1 AND link_id = $2 AND user_id = $3",
    )
    .bind(TENANT)
    .bind(link_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// redeem の via_link の書き込みが「適用した後に Err」でも、孤児の via_link タプルを残さない（台帳の行も無い）。
/// 呼ぶ側を書き込みの前で捨てても、区間は commit まで走って台帳の行とタプルが両方残る。
#[tokio::test]
async fn redeem_leaves_no_orphan_via_link_tuple() {
    let Some(c) = setup().await else { return };
    let org = new_org();
    let owner = new_member(&c, &org).await;
    let member = new_member(&c, &org).await;
    let file = c
        .service
        .write_file_internal(&owner, None, "鍵付き.txt", b"secret", "text/plain", None)
        .await
        .unwrap();
    let link = c
        .service
        .create_share_link(
            &owner,
            file.id,
            GeneralAccessLevel::Organization,
            ShareRole::Viewer,
            None,
            Some("pw-tuple-commit"),
            None,
            None,
        )
        .await
        .unwrap();
    let obj = owner.ns().file(&file.id.to_string());
    let member_subject = member.ns().user(&member.principal().id);

    // (a) 適用した後に Err → 補償で外す・台帳の行は巻き戻る。
    *c.gated.fail_after_apply.lock().unwrap() = Some(Relation::ViewerViaLink);
    let r = c
        .service
        .redeem_share_link(&member, &link.token, Some("pw-tuple-commit"), None)
        .await;
    *c.gated.fail_after_apply.lock().unwrap() = None;
    assert!(matches!(r, Err(StorageError::Authz(_))), "{r:?}");
    let tuples = tuples_of(&c.fga, &obj).await;
    assert!(
        !has(&tuples, &member_subject, Relation::ViewerViaLink),
        "孤児の via_link タプルが残った: {tuples:?}"
    );
    assert_eq!(
        grant_rows(&c.pool, link.link_id, &member.principal().id).await,
        0
    );

    // 書き込みの前で呼ぶ側を捨てる → 区間は commit まで走る。
    let (reached, release) = c
        .gated
        .arm(Op::Write, Relation::ViewerViaLink, When::Before);
    let call = c
        .service
        .redeem_share_link(&member, &link.token, Some("pw-tuple-commit"), None);
    tokio::select! {
        r = call => panic!("via_link の書き込みの前で止まるはず: {r:?}"),
        _ = reached => {}
    }
    let _ = release.send(Release::Go);
    let pool = c.pool.clone();
    let link_id = link.link_id;
    let uid = member.principal().id.clone();
    eventually("台帳の行が commit される", || {
        let (pool, uid) = (pool.clone(), uid.clone());
        async move { grant_rows(&pool, link_id, &uid).await == 1 }
    })
    .await;
    let tuples = tuples_of(&c.fga, &obj).await;
    assert!(
        has(&tuples, &member_subject, Relation::ViewerViaLink),
        "台帳の行があるのに via_link タプルが無い: {tuples:?}"
    );
}

async fn share_audits(pool: &PgPool, node_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM audit_log \
         WHERE tenant_id = $1 AND action = 'node.share' AND object_id = $2 AND decision = 'allow'",
    )
    .bind(TENANT)
    .bind(node_id.to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

/// 共有のタプルを書いた後で呼ぶ側を捨てても、監査まで走って「タプルと監査の行が両方ある」で終わる（NFR-6）。
#[tokio::test]
async fn dropped_share_keeps_tuple_and_audit_together() {
    let Some(c) = setup().await else { return };
    let org = new_org();
    let owner = new_member(&c, &org).await;
    let file = c
        .service
        .write_file_internal(&owner, None, "共有.txt", b"share", "text/plain", None)
        .await
        .unwrap();
    let target_id = peer(&owner);
    let target = ShareTarget::User {
        id: target_id.clone(),
    };

    let (reached, release) = c.gated.arm(Op::Write, Relation::Viewer, When::After);
    let call = c
        .service
        .share_node(&owner, file.id, &target, ShareRole::Viewer, None);
    tokio::select! {
        r = call => panic!("viewer の書き込みの後で止まるはず: {r:?}"),
        _ = reached => {}
    }
    assert_eq!(share_audits(&c.pool, file.id).await, 0, "監査はまだ");
    let _ = release.send(Release::Go);

    let pool = c.pool.clone();
    let node_id = file.id;
    eventually("共有の監査が残る", || {
        let pool = pool.clone();
        async move { share_audits(&pool, node_id).await == 1 }
    })
    .await;
    let tuples = tuples_of(&c.fga, &owner.ns().file(&file.id.to_string())).await;
    assert!(
        has(&tuples, &owner.ns().user(&target_id), Relation::Viewer),
        "監査があるのに共有のタプルが無い: {tuples:?}"
    );
}

/// 直接の共有の写しの行（subject, relation）。
async fn mirror_of(pool: &PgPool, ctx: &AuthContext, node_id: Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT subject, relation FROM node_direct_share \
         WHERE tenant_id = $1 AND org = $2 AND node_id = $3 ORDER BY subject, relation",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(node_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// 共有すると写しの行ができ、解除すると消える（人・部署、ファイル・フォルダ）。どちらも重ねて呼べる。
#[tokio::test]
async fn share_and_unshare_keep_mirror_rows() {
    let Some(c) = setup().await else { return };
    let owner = new_member(&c, &new_org()).await;
    let file = c
        .service
        .write_file_internal(&owner, None, "写し.txt", b"mirror", "text/plain", None)
        .await
        .unwrap();
    let folder = c
        .service
        .create_folder(&owner, None, "写し", None)
        .await
        .unwrap();
    let user = ShareTarget::User { id: peer(&owner) };
    let dept = ShareTarget::Role {
        id: format!("sales/{}", peer(&owner)),
    };
    let row = |s: &str, r: &str| (s.to_string(), r.to_string());

    for node in [file.id, folder.id] {
        for (target, role) in [
            (&user, ShareRole::Viewer),
            (&user, ShareRole::Viewer), // 共有し直しても 1 行のまま
            (&user, ShareRole::Editor),
            (&dept, ShareRole::Viewer),
        ] {
            c.service
                .share_node(&owner, node, target, role, None)
                .await
                .unwrap();
        }
        assert_eq!(
            mirror_of(&c.pool, &owner, node).await,
            vec![
                row(&format!("role:sales/{}#member", peer(&owner)), "viewer"),
                row(&format!("user:{}", peer(&owner)), "editor"),
                row(&format!("user:{}", peer(&owner)), "viewer"),
            ]
        );
    }
    for (target, role) in [
        (&user, ShareRole::Viewer),
        (&user, ShareRole::Viewer), // 共有していないものの解除も通る
        (&dept, ShareRole::Viewer),
    ] {
        c.service
            .unshare_node(&owner, file.id, target, role, None)
            .await
            .unwrap();
    }
    assert_eq!(
        mirror_of(&c.pool, &owner, file.id).await,
        vec![row(&format!("user:{}", peer(&owner)), "editor")],
        "外した相手と権限の行だけが消える"
    );
    assert_eq!(
        mirror_of(&c.pool, &owner, folder.id).await.len(),
        3,
        "別のノードの行は変わらない"
    );
}

/// 張ったトリガーを止める SQL と、片付ける SQL。
struct Refusal {
    /// 関数を何もしないものに差し替える。表のロックを取らないので、表を読んでいる Tx があっても待たない。
    disarm: String,
    drop: String,
}

/// `table` への、このノードの行の書き込み（`op`）を失敗させるトリガーを張る。
async fn refuse_writes(pool: &PgPool, table: &str, op: &str, column: &str, node: Uuid) -> Refusal {
    let name = format!("tc_refuse_{}", Uuid::new_v4().simple());
    let row = if op == "DELETE" { "OLD" } else { "NEW" };
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN RAISE EXCEPTION 'refused by test'; END $$; \
         CREATE TRIGGER {name} BEFORE {op} ON {table} FOR EACH ROW \
           WHEN ({row}.{column}::text = '{node}') EXECUTE FUNCTION {name}();"
    ))
    .execute(pool)
    .await
    .expect("トリガーを張れること");
    Refusal {
        disarm: format!(
            "CREATE OR REPLACE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS \
               $$ BEGIN RETURN {row}; END $$;"
        ),
        drop: format!("DROP TRIGGER {name} ON {table}; DROP FUNCTION {name}();"),
    }
}

/// タプルを変えた後に写しか監査の書き込みが失敗したら、タプルも写しも元のまま（付与なら残らず、解除なら残る）。
/// もともとあった共有の付け直しが失敗しても、その共有は外さない。
#[tokio::test]
async fn failed_mirror_or_audit_undoes_share_change() {
    let Some(c) = setup().await else { return };
    let owner = new_member(&c, &new_org()).await;
    let kept = ShareTarget::User {
        id: format!("kept-{}", peer(&owner)),
    };
    let fresh = ShareTarget::User {
        id: format!("fresh-{}", peer(&owner)),
    };

    for table in ["node_direct_share", "audit_log"] {
        let file = c
            .service
            .write_file_internal(
                &owner,
                None,
                &format!("失敗-{table}.txt"),
                table.as_bytes(),
                "text/plain",
                None,
            )
            .await
            .unwrap();
        let obj = owner.ns().file(&file.id.to_string());
        c.service
            .share_node(&owner, file.id, &kept, ShareRole::Viewer, None)
            .await
            .unwrap();
        let before = mirror_of(&c.pool, &owner, file.id).await;
        assert_eq!(before.len(), 1);

        let (column, revoke_op) = if table == "audit_log" {
            ("object_id", "INSERT")
        } else {
            ("node_id", "DELETE")
        };
        for (grant, op, target) in [
            (true, "INSERT", &fresh),
            (true, "INSERT", &kept),
            (false, revoke_op, &kept),
        ] {
            let cleanup = refuse_writes(&c.pool, table, op, column, file.id).await;
            let r = if grant {
                c.service
                    .share_node(&owner, file.id, target, ShareRole::Viewer, None)
                    .await
            } else {
                c.service
                    .unshare_node(&owner, file.id, target, ShareRole::Viewer, None)
                    .await
            };
            // 後片付けを先にする（検証で落ちてもトリガーを残さない）。
            sqlx::raw_sql(&cleanup.drop).execute(&c.pool).await.unwrap();
            let what = format!("{table} grant={grant} target={target:?}");
            assert!(
                matches!(&r, Err(StorageError::Db(e)) if e.to_string().contains("refused by test")),
                "{what}: {r:?}"
            );
            let tuples = tuples_of(&c.fga, &obj).await;
            assert!(
                has(
                    &tuples,
                    &owner.ns().user(&format!("kept-{}", peer(&owner))),
                    Relation::Viewer
                ),
                "{what}: もとの共有は残る: {tuples:?}"
            );
            assert!(
                !has(
                    &tuples,
                    &owner.ns().user(&format!("fresh-{}", peer(&owner))),
                    Relation::Viewer
                ),
                "{what}: 失敗した付与のタプルが残らない: {tuples:?}"
            );
            assert_eq!(mirror_of(&c.pool, &owner, file.id).await, before, "{what}");
        }
    }
}

/// 監査に失敗した共有がタプルを戻し終えるまで、同じ相手への次の共有は待つ（成功した共有を、前の補償が外さない）。
#[tokio::test]
async fn compensation_finishes_before_next_share() {
    let Some(c) = setup().await else { return };
    let owner = new_member(&c, &new_org()).await;
    let file = c
        .service
        .write_file_internal(&owner, None, "補償.txt", b"undo", "text/plain", None)
        .await
        .unwrap();
    let target = ShareTarget::User { id: peer(&owner) };
    let share = || {
        c.service
            .share_node(&owner, file.id, &target, ShareRole::Viewer, None)
    };

    let cleanup = refuse_writes(&c.pool, "audit_log", "INSERT", "object_id", file.id).await;
    // 補償の delete_tuple の前で止める。
    let (reached, release) = c.gated.arm(Op::Delete, Relation::Viewer, When::Before);
    let next = async {
        reached.await.unwrap();
        sqlx::raw_sql(&cleanup.disarm)
            .execute(&c.pool)
            .await
            .unwrap();
        let call = share();
        tokio::pin!(call);
        tokio::select! {
            r = &mut call => panic!("補償の途中で次の共有が終わった: {r:?}"),
            () = share_lock_waiter(&c.pool, file.id) => {}
        }
        let _ = release.send(Release::Go);
        call.await
    };
    let (failed, shared) = tokio::join!(share(), next);
    sqlx::raw_sql(&cleanup.drop).execute(&c.pool).await.unwrap();
    assert!(matches!(failed, Err(StorageError::Db(_))), "{failed:?}");
    shared.unwrap();

    let tuples = tuples_of(&c.fga, &owner.ns().file(&file.id.to_string())).await;
    assert!(has(
        &tuples,
        &owner.ns().user(&peer(&owner)),
        Relation::Viewer
    ));
    assert_eq!(mirror_of(&c.pool, &owner, file.id).await.len(), 1);
}

/// advisory lock（`hashtextextended(key, seed)`）を持つ（`granted`）か待つ接続の pid。
async fn lock_pid(pool: &PgPool, key: &str, seed: i64, granted: bool) -> Option<i32> {
    sqlx::query_scalar(
        "WITH k AS (SELECT hashtextextended($1, $2) AS v) \
         SELECT l.pid FROM pg_locks l, k \
          WHERE l.locktype = 'advisory' AND l.granted = $3 AND l.objsubid = 1 \
            AND l.classid::bigint = ((k.v >> 32) & 4294967295) \
            AND l.objid::bigint = (k.v & 4294967295) LIMIT 1",
    )
    .bind(key)
    .bind(seed)
    .bind(granted)
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// このノードの共有のロックを待っている接続が現れるまで待つ。
async fn share_lock_waiter(pool: &PgPool, node: Uuid) {
    let key = format!("node_share:{node}");
    eventually("共有のロックを待つ", || async {
        lock_pid(pool, &key, 0, false).await.is_some()
    })
    .await;
}

/// COMMIT に失敗した解除がタプルを戻し終えるまで、同じ相手への次の解除は待つ（成功した解除を、前の補償が取り消さない）。
#[tokio::test]
async fn commit_failure_compensation_does_not_undo_next_unshare() {
    let Some(c) = setup().await else { return };
    let owner = new_member(&c, &new_org()).await;
    let file = c
        .service
        .write_file_internal(&owner, None, "確定.txt", b"commit", "text/plain", None)
        .await
        .unwrap();
    let target = ShareTarget::User { id: peer(&owner) };
    c.service
        .share_node(&owner, file.id, &target, ShareRole::Viewer, None)
        .await
        .unwrap();
    let unshare = || {
        c.service
            .unshare_node(&owner, file.id, &target, ShareRole::Viewer, None)
    };

    // 遅延した制約トリガーは、文ではなく COMMIT を失敗させる。
    let name = format!("tc_commit_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN RAISE EXCEPTION 'commit refused by test'; END $$; \
         CREATE CONSTRAINT TRIGGER {name} AFTER DELETE ON node_direct_share \
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
           WHEN (OLD.node_id = '{}') EXECUTE FUNCTION {name}();",
        file.id
    ))
    .execute(&c.pool)
    .await
    .unwrap();

    // 補償の write_tuple の前で止める。
    let (reached, release) = c.gated.arm(Op::Write, Relation::Viewer, When::Before);
    let next = async {
        reached.await.unwrap();
        sqlx::raw_sql(&format!(
            "DROP TRIGGER {name} ON node_direct_share; DROP FUNCTION {name}();"
        ))
        .execute(&c.pool)
        .await
        .unwrap();
        let call = unshare();
        tokio::pin!(call);
        tokio::select! {
            r = &mut call => panic!("補償の途中で次の解除が終わった: {r:?}"),
            () = share_lock_waiter(&c.pool, file.id) => {}
        }
        let _ = release.send(Release::Go);
        call.await
    };
    let (failed, second) = tokio::join!(unshare(), next);
    assert!(
        matches!(&failed, Err(StorageError::Db(e)) if e.to_string().contains("commit refused")),
        "{failed:?}"
    );
    second.unwrap();

    let tuples = tuples_of(&c.fga, &owner.ns().file(&file.id.to_string())).await;
    assert!(
        !has(&tuples, &owner.ns().user(&peer(&owner)), Relation::Viewer),
        "成功した解除の後に権限が残らない: {tuples:?}"
    );
    assert!(mirror_of(&c.pool, &owner, file.id).await.is_empty());
}

/// `key` のロックを持つ接続を切り、ロックが外れるまで待つ。
async fn cut_lock_holder(pool: &PgPool, node: Uuid) {
    let key = format!("node_share:{node}");
    let pid = lock_pid(pool, &key, 0, true).await.expect("ロックの接続");
    let _: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .fetch_one(pool)
        .await
        .unwrap();
    eventually("切れた接続のロックが外れる", || async {
        lock_pid(pool, &key, 0, true).await.is_none()
    })
    .await;
}

async fn change(c: &Ctx, owner: &AuthContext, node: Uuid, grant: bool) -> Result<(), StorageError> {
    let target = ShareTarget::User { id: peer(owner) };
    if grant {
        c.service
            .share_node(owner, node, &target, ShareRole::Viewer, None)
            .await
    } else {
        c.service
            .unshare_node(owner, node, &target, ShareRole::Viewer, None)
            .await
    }
}

/// タプルを変えた後に DB の接続が切れても、変える前に戻る。切れた間に同じ操作がほかで成功していれば、その結果を残す。
#[tokio::test]
async fn lost_connection_restores_state_unless_another_change_succeeded() {
    let Some(c) = setup().await else { return };
    let owner = new_member(&c, &new_org()).await;
    for grant in [true, false] {
        for other_succeeds in [false, true] {
            let what = format!("grant={grant} other={other_succeeds}");
            let file = c
                .service
                .write_file_internal(
                    &owner,
                    None,
                    &format!("切断 {what}.txt"),
                    what.as_bytes(),
                    "text/plain",
                    None,
                )
                .await
                .unwrap();
            if !grant {
                change(&c, &owner, file.id, true).await.unwrap();
            }
            let op = if grant { Op::Write } else { Op::Delete };
            let (reached, release) = c.gated.arm(op, Relation::Viewer, When::After);
            let cut = async {
                reached.await.unwrap();
                cut_lock_holder(&c.pool, file.id).await;
                if other_succeeds {
                    change(&c, &owner, file.id, grant).await.unwrap();
                }
                let _ = release.send(Release::Go);
            };
            let (r, ()) = tokio::join!(change(&c, &owner, file.id, grant), cut);
            assert!(matches!(r, Err(StorageError::Db(_))), "{what}: {r:?}");

            // ほかが成功していればその結果（grant）、いなければ変える前（!grant）。
            let shared = if other_succeeds { grant } else { !grant };
            let tuples = tuples_of(&c.fga, &owner.ns().file(&file.id.to_string())).await;
            assert_eq!(
                has(&tuples, &owner.ns().user(&peer(&owner)), Relation::Viewer),
                shared,
                "{what}: {tuples:?}"
            );
            assert_eq!(
                mirror_of(&c.pool, &owner, file.id).await.len(),
                usize::from(shared),
                "{what}: 写しもそろう"
            );
        }
    }
}

/// 補償でタプルを戻している最中に接続が切れ、その間に別の解除が成功したら、戻した権限を外し直す。
#[tokio::test]
async fn connection_lost_during_undo_does_not_revive_access() {
    let Some(c) = setup().await else { return };
    let owner = new_member(&c, &new_org()).await;
    let file = c
        .service
        .write_file_internal(&owner, None, "復活.txt", b"revive", "text/plain", None)
        .await
        .unwrap();
    change(&c, &owner, file.id, true).await.unwrap();

    let cleanup = refuse_writes(&c.pool, "audit_log", "INSERT", "object_id", file.id).await;
    let (reached, release) = c.gated.arm(Op::Write, Relation::Viewer, When::Before);
    let next = async {
        reached.await.unwrap();
        sqlx::raw_sql(&cleanup.disarm)
            .execute(&c.pool)
            .await
            .unwrap();
        cut_lock_holder(&c.pool, file.id).await;
        change(&c, &owner, file.id, false).await.unwrap();
        let _ = release.send(Release::Go);
    };
    let (failed, ()) = tokio::join!(change(&c, &owner, file.id, false), next);
    sqlx::raw_sql(&cleanup.drop).execute(&c.pool).await.unwrap();
    assert!(matches!(failed, Err(StorageError::Db(_))), "{failed:?}");

    let tuples = tuples_of(&c.fga, &owner.ns().file(&file.id.to_string())).await;
    assert!(
        !has(&tuples, &owner.ns().user(&peer(&owner)), Relation::Viewer),
        "成功した解除の後に権限が復活しない: {tuples:?}"
    );
    assert!(mirror_of(&c.pool, &owner, file.id).await.is_empty());
}

/// DB に届かず、ほかの付け外しが成功したかを確かめられないときは、付与も解除も権限が無い側で終える。
#[tokio::test]
async fn unverifiable_undo_never_grants_access() {
    for grant in [true, false] {
        let Some(c) = setup().await else { return };
        let owner = new_member(&c, &new_org()).await;
        let file = c
            .service
            .write_file_internal(&owner, None, "不達.txt", b"unreachable", "text/plain", None)
            .await
            .unwrap();
        if !grant {
            change(&c, &owner, file.id, true).await.unwrap();
        }
        let op = if grant { Op::Write } else { Op::Delete };
        let (reached, release) = c.gated.arm(op, Relation::Viewer, When::After);
        let cut = async {
            reached.await.unwrap();
            cut_lock_holder(&c.pool, file.id).await;
            // 以後の接続の取得はすべて失敗する。
            let pool = c.pool.clone();
            tokio::spawn(async move { pool.close().await });
            while !c.pool.is_closed() {
                tokio::task::yield_now().await;
            }
            let _ = release.send(Release::Go);
        };
        let (r, ()) = tokio::join!(change(&c, &owner, file.id, grant), cut);
        assert!(
            matches!(r, Err(StorageError::Db(_))),
            "grant={grant}: {r:?}"
        );
        let tuples = tuples_of(&c.fga, &owner.ns().file(&file.id.to_string())).await;
        assert!(
            !has(&tuples, &owner.ns().user(&peer(&owner)), Relation::Viewer),
            "grant={grant}: {tuples:?}"
        );
    }
}

/// `node` の行ロックを待っている接続があるか（`pid` の接続か、`pid` に待たされている接続）。
async fn waits_on_node_row(pool: &PgPool, pid: i32, blocked_by_pid: bool) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pg_stat_activity \
          WHERE wait_event_type = 'Lock' AND query LIKE 'SELECT 1 FROM node WHERE%' \
            AND CASE WHEN $2 THEN $1 = ANY(pg_blocking_pids(pid)) ELSE pid = $1 END)",
    )
    .bind(pid)
    .bind(blocked_by_pid)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// 補償の文だけが失敗して接続（とロック）が生きていても、自分のロックを待たずにやり直して元に戻す。
///
/// 補償の `FOR KEY SHARE` をテストの `FOR UPDATE` で待たせて取り消す。付与の Tx が失敗した後にどちらが先に行を取るかは
/// 決められないので、補償が先に取った回は（何も取り消せないまま付け外しが終わる）、もう一度やる。
#[tokio::test]
async fn undo_retry_does_not_wait_for_its_own_lock() {
    let Some(c) = setup().await else { return };
    let owner = new_member(&c, &new_org()).await;
    let file = c
        .service
        .write_file_internal(&owner, None, "自己待ち.txt", b"self", "text/plain", None)
        .await
        .unwrap();
    let cleanup = refuse_writes(&c.pool, "node_direct_share", "INSERT", "node_id", file.id).await;

    let mut cancelled = false;
    let mut last = None;
    for _ in 0..50 {
        let (reached, release) = c.gated.arm(Op::Write, Relation::Viewer, When::After);
        let call = change(&c, &owner, file.id, true);
        tokio::pin!(call);
        tokio::select! {
            r = &mut call => panic!("付与の後で止まるはず: {r:?}"),
            _ = reached => {}
        }
        let key = format!("node_share:{}", file.id);
        let holder = lock_pid(&c.pool, &key, 0, true)
            .await
            .expect("ロックの接続");
        let mut tx = c.pool.begin().await.unwrap();
        let hold = async {
            sqlx::query("SELECT 1 FROM node WHERE tenant_id = $1 AND id = $2 FOR UPDATE")
                .bind(TENANT)
                .bind(file.id)
                .execute(&mut *tx)
                .await
                .unwrap();
            eventually("補償が行ロックを待つ", || {
                waits_on_node_row(&c.pool, holder, false)
            })
            .await;
        };
        let go = async {
            eventually("行ロックの順番を待つ", || {
                waits_on_node_row(&c.pool, holder, true)
            })
            .await;
            let _ = release.send(Release::Go);
            std::future::pending::<()>().await;
        };
        // 補償が行を待てば取り消す。先に付け外しが終われば、補償が先に行を取った回。
        let raced = tokio::select! {
            r = &mut call => Some(r),
            () = hold => None,
            () = go => None,
        };
        if let Some(r) = raced {
            assert!(matches!(r, Err(StorageError::Db(_))), "{r:?}");
            tx.rollback().await.unwrap();
            continue;
        }
        let _: bool = sqlx::query_scalar("SELECT pg_cancel_backend($1)")
            .bind(holder)
            .fetch_one(&c.pool)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        cancelled = true;
        last = tokio::time::timeout(Duration::from_secs(10), call)
            .await
            .ok();
        break;
    }
    sqlx::raw_sql(&cleanup.drop).execute(&c.pool).await.unwrap();
    assert!(cancelled, "補償の文を取り消せた回がある");
    let failed = last.expect("自分のロックを待って止まらない");
    assert!(matches!(failed, Err(StorageError::Db(_))), "{failed:?}");
    let tuples = tuples_of(&c.fga, &owner.ns().file(&file.id.to_string())).await;
    assert!(!has(
        &tuples,
        &owner.ns().user(&peer(&owner)),
        Relation::Viewer
    ));
}

/// テナント撤去は進行中の共有の終わりを待ち、写しもタプルも残さない。撤去の間に来た共有は断る。
#[tokio::test]
async fn tenant_purge_waits_for_inflight_share() {
    let Some(c) = setup().await else { return };
    let org = new_org();
    let tenant = format!("tcpurge{}", Uuid::new_v4().simple());
    let user = make_ctx(&org, "owner");
    let owner = AuthContext::new(
        user.principal().clone(),
        org.clone(),
        authz::TenantId::parse(tenant.as_str()).unwrap(),
    );
    c.fga
        .write_tuple(
            &owner.subject(),
            Relation::Member,
            &owner.ns().organization(&org),
        )
        .await
        .unwrap();
    seed_share_targets(&c, &owner).await;
    let file = c
        .service
        .write_file_internal(&owner, None, "撤去.txt", b"purge", "text/plain", None)
        .await
        .unwrap();
    let target = ShareTarget::User { id: peer(&owner) };
    let share = || {
        c.service
            .share_node(&owner, file.id, &target, ShareRole::Viewer, None)
    };

    let (reached, release) = c.gated.arm(Op::Write, Relation::Viewer, When::After);
    let purge = async {
        reached.await.unwrap();
        let call = c.service.purge_tenant(&tenant, &org, "provisioner:test");
        tokio::pin!(call);
        tokio::select! {
            r = &mut call => panic!("共有の途中で撤去が終わった: {r:?}"),
            () = eventually("撤去が共有を待つ", || async {
                lock_pid(&c.pool, &tenant, 118_488, false).await.is_some()
            }) => {}
        }
        // 撤去が待っている間の新しい共有は、待たずに断る。
        assert!(matches!(share().await, Err(StorageError::NotFound)));
        let _ = release.send(Release::Go);
        call.await
    };
    let (shared, purged) = tokio::join!(share(), purge);
    shared.unwrap();
    purged.unwrap();

    assert!(mirror_of(&c.pool, &owner, file.id).await.is_empty());
    let tuples = tuples_of(&c.fga, &owner.ns().file(&file.id.to_string())).await;
    assert!(tuples.is_empty(), "撤去後にタプルが残らない: {tuples:?}");
}

/// 共有がタプルを書いてから commit するまでの間に来た解除は、共有の終わりを待つ（写しだけが残らない）。
#[tokio::test]
async fn unshare_waits_for_inflight_share_of_same_node() {
    let Some(c) = setup().await else { return };
    let owner = new_member(&c, &new_org()).await;
    let file = c
        .service
        .write_file_internal(&owner, None, "競合.txt", b"race", "text/plain", None)
        .await
        .unwrap();
    let target = ShareTarget::User { id: peer(&owner) };

    let (reached, release) = c.gated.arm(Op::Write, Relation::Viewer, When::After);
    let share = c
        .service
        .share_node(&owner, file.id, &target, ShareRole::Viewer, None);
    let unshare = async {
        reached.await.unwrap();
        let call = c
            .service
            .unshare_node(&owner, file.id, &target, ShareRole::Viewer, None);
        tokio::pin!(call);
        // 解除がノードのロックを待つところまで進むのを見てから、共有を続けさせる。
        tokio::select! {
            r = &mut call => panic!("共有の途中で解除が終わった: {r:?}"),
            () = share_lock_waiter(&c.pool, file.id) => {}
        }
        let _ = release.send(Release::Go);
        call.await
    };
    let (shared, unshared) = tokio::join!(share, unshare);
    shared.unwrap();
    unshared.unwrap();

    let tuples = tuples_of(&c.fga, &owner.ns().file(&file.id.to_string())).await;
    assert!(!has(
        &tuples,
        &owner.ns().user(&peer(&owner)),
        Relation::Viewer
    ));
    assert!(mirror_of(&c.pool, &owner, file.id).await.is_empty());
}

/// move で旧親を外した後に呼ぶ側を捨てても、commit と新親の付与まで走る（親の行とタプルがそろう）。
#[tokio::test]
async fn dropped_move_runs_to_new_parent() {
    let Some(c) = setup().await else { return };
    let org = new_org();
    let ctx = new_member(&c, &org).await;
    let from = c
        .service
        .create_folder(&ctx, None, "前", None)
        .await
        .unwrap();
    let to = c
        .service
        .create_folder(&ctx, None, "後", None)
        .await
        .unwrap();
    let file = c
        .service
        .write_file_internal(&ctx, Some(from.id), "動く.txt", b"move", "text/plain", None)
        .await
        .unwrap();
    let obj = ctx.ns().file(&file.id.to_string());
    let from_subject = Subject::object(&ctx.ns().folder(&from.id.to_string()));
    let to_subject = Subject::object(&ctx.ns().folder(&to.id.to_string()));

    let (reached, release) = c.gated.arm(Op::Delete, Relation::Parent, When::After);
    let call = c.service.move_file(&ctx, file.id, Some(to.id), None);
    tokio::select! {
        r = call => panic!("旧親を外した後で止まるはず: {r:?}"),
        _ = reached => {}
    }
    let _ = release.send(Release::Go);

    eventually("新親の parent タプルが付く", || {
        let (fga, obj, to_subject) = (c.fga.clone(), obj.clone(), to_subject.clone());
        async move { has(&tuples_of(&fga, &obj).await, &to_subject, Relation::Parent) }
    })
    .await;
    assert_eq!(
        file_in(&c.pool, to.id, "動く.txt").await,
        Some(file.id),
        "行も新しい親の下にある"
    );
    assert!(
        !has(
            &tuples_of(&c.fga, &obj).await,
            &from_subject,
            Relation::Parent
        ),
        "旧親のタプルは外れている"
    );
}

/// 移動が確定した後の新親の付与が一度失敗しても、サーバがやり直して付ける。対象の editor を旧親からの継承だけで
/// 持つ人の移動でも、移動の後に移動先から継承した editor が残る。
#[tokio::test]
async fn move_regrants_new_parent_after_failure() {
    let Some(c) = setup().await else { return };
    let org = new_org();
    let owner = new_member(&c, &org).await;
    let editor = new_member(&c, &org).await;
    let mut dirs = Vec::new();
    for name in ["前", "後"] {
        let dir = c
            .service
            .create_folder(&owner, None, name, None)
            .await
            .unwrap();
        c.fga
            .write_tuple(
                &editor.subject(),
                Relation::Editor,
                &owner.ns().folder(&dir.id.to_string()),
            )
            .await
            .unwrap();
        dirs.push(dir.id);
    }
    let file = c
        .service
        .write_file_internal(&owner, Some(dirs[0]), "継承.txt", b"m", "text/plain", None)
        .await
        .unwrap();
    let obj = owner.ns().file(&file.id.to_string());
    let can_edit = || async {
        c.fga
            .check(
                &editor.subject(),
                Relation::Editor,
                &obj,
                Consistency::HigherConsistency,
            )
            .await
            .unwrap()
    };
    eventually("継承した editor が見える", can_edit).await;

    let (reached, release) = c.gated.arm(Op::Write, Relation::Parent, When::Before);
    let _ = release.send(Release::Fail);
    let moved = c
        .service
        .update_file_with_base(&editor, file.id, None, Some(Some(dirs[1])), Some(1), None)
        .await
        .expect("付与のやり直しで成功する");
    reached.await.expect("最初の付与は失敗した");
    assert_eq!(moved.parent_id, Some(dirs[1]));
    assert!(can_edit().await, "移動先から継承した editor が残る");
}

/// 移動が確定してから付与が終わるまでの間に、次の移動が来たとき、最後に残る parent のタプルは DB の今の親だけ。
/// 1 回目の付与が遅れて成功しても、失敗してやり直しても、もう親でないフォルダのタプルを残さない（ファイル・フォルダ）。
#[tokio::test]
async fn overlapping_moves_leave_only_current_parent() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c, &new_org()).await;
    let folder = |name: String| {
        let (c, ctx) = (&c, &ctx);
        async move {
            c.service
                .create_folder(ctx, None, &name, None)
                .await
                .unwrap()
                .id
        }
    };
    let dirs = [folder("一".into()).await, folder("二".into()).await];
    for (fail, is_file) in [(false, true), (true, true), (false, false), (true, false)] {
        let name = format!("次-{fail}-{is_file}");
        let (id, obj) = if is_file {
            let f = c
                .service
                .write_file_internal(&ctx, None, &name, b"m", "text/plain", None)
                .await
                .unwrap();
            (f.id, ctx.ns().file(&f.id.to_string()))
        } else {
            let id = folder(name).await;
            (id, ctx.ns().folder(&id.to_string()))
        };
        let mv = |to: Uuid| {
            let (c, ctx) = (&c, &ctx);
            async move {
                if is_file {
                    c.service.move_file(ctx, id, Some(to), None).await
                } else {
                    c.service.move_folder(ctx, id, Some(to), None).await
                }
            }
        };
        let (reached, release) = c.gated.arm(Op::Write, Relation::Parent, When::Before);
        let second = async {
            // 1 回目は確定して、付与の前で止まっている。次の移動は、その付与が終わるのを行のロックで待つ。
            reached.await.unwrap();
            let call = mv(dirs[1]);
            tokio::pin!(call);
            tokio::select! {
                r = &mut call => panic!("前の移動の付与の途中で次の移動が終わった: {r:?}"),
                () = eventually("次の移動が行を待つ", || waits_on_move(&c.pool, id)) => {}
            }
            let _ = release.send(if fail { Release::Fail } else { Release::Go });
            call.await
        };
        let (first, second) = tokio::join!(mv(dirs[0]), second);
        first.expect("1 回目の移動は確定している");
        second.expect("次の移動");
        let parents: Vec<String> = tuples_of(&c.fga, &obj)
            .await
            .into_iter()
            .filter(|(_, r)| r == Relation::Parent.as_str())
            .map(|(u, _)| u)
            .collect();
        let want = Subject::object(&ctx.ns().folder(&dirs[1].to_string()));
        assert_eq!(parents, [want.as_str()], "fail={fail} is_file={is_file}");
    }
}

/// `node` の行を `FOR SHARE` で押さえている接続（親の付与の途中）に待たされている、移動のロックの文があるか。
async fn waits_on_move(pool: &PgPool, node: Uuid) -> bool {
    // `node` の行が押さえられていること（`FOR UPDATE` で取れないこと）も見て、ほかのテストの待ちと取り違えない。
    let free: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM node WHERE id = $1 AND tenant_id = $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(node)
    .bind(TENANT)
    .fetch_optional(pool)
    .await
    .unwrap();
    let waiting: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pg_stat_activity w \
           JOIN pg_stat_activity h ON h.pid = ANY(pg_blocking_pids(w.pid)) \
          WHERE w.wait_event_type = 'Lock' \
            AND w.query LIKE 'SELECT id, kind, deleted_at FROM node%FOR UPDATE' \
            AND h.query LIKE 'SELECT parent_id FROM node%FOR SHARE')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    free.is_none() && waiting
}

/// `node` の行を押さえている接続を切る（別の接続でその行を待ち、待たされている相手を引く）。
async fn cut_row_holder(pool: &PgPool, node: Uuid) {
    let mut probe = pool.acquire().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *probe)
        .await
        .unwrap();
    let wait = async {
        sqlx::query("SELECT id FROM node WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
            .bind(node)
            .bind(TENANT)
            .execute(&mut *probe)
            .await
            .unwrap();
    };
    let cut = eventually("行を押さえている接続を切る", || async {
        sqlx::query_scalar::<_, bool>(
            "SELECT coalesce(bool_or(pg_terminate_backend(h)), false) \
             FROM unnest(pg_blocking_pids($1)) AS h",
        )
        .bind(pid)
        .fetch_one(pool)
        .await
        .unwrap()
    });
    tokio::join!(wait, cut);
}

/// 移動の COMMIT が失敗したら、外した旧親のタプルを付け直す（移動していないので、継承した権限も元のまま）。
#[tokio::test]
async fn failed_move_commit_restores_old_parent() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c, &new_org()).await;
    let mut dirs = Vec::new();
    for name in ["元", "先"] {
        let d = c
            .service
            .create_folder(&ctx, None, name, None)
            .await
            .unwrap();
        dirs.push(d.id);
    }
    let file = c
        .service
        .write_file_internal(&ctx, Some(dirs[0]), "戻る.txt", b"m", "text/plain", None)
        .await
        .unwrap();
    // 旧親を外した後・COMMIT の前で止め、その間に移動の接続を切って COMMIT を失敗させる（表のトリガーを張り替えると、
    // 並行のほかのテストと待ち合うので使わない）。
    let (reached, release) = c.gated.arm(Op::Delete, Relation::Parent, When::After);
    let cut = async {
        reached.await.unwrap();
        cut_row_holder(&c.pool, file.id).await;
        let _ = release.send(Release::Go);
    };
    let (moved, ()) = tokio::join!(c.service.move_file(&ctx, file.id, Some(dirs[1]), None), cut);
    assert!(matches!(&moved, Err(StorageError::Db(_))), "{moved:?}");
    assert_eq!(
        file_in(&c.pool, dirs[0], "戻る.txt").await,
        Some(file.id),
        "移動は確定していない"
    );
    let tuples = tuples_of(&c.fga, &ctx.ns().file(&file.id.to_string())).await;
    let parent = |id: Uuid| Subject::object(&ctx.ns().folder(&id.to_string()));
    assert!(
        has(&tuples, &parent(dirs[0]), Relation::Parent),
        "{tuples:?}"
    );
    assert!(
        !has(&tuples, &parent(dirs[1]), Relation::Parent),
        "{tuples:?}"
    );
}

/// 付与のやり直しを使い切ったら、移動は確定したままエラーを返す。今の版で同じ移動先へ送り直すと付与が直る。送り直せる
/// のは、対象と移動先の両方を編集できる人だけ。
#[tokio::test]
async fn exhausted_grant_is_repaired_by_resending_the_move() {
    let Some(c) = setup().await else { return };
    let org = new_org();
    let owner = new_member(&c, &org).await;
    let editor = new_member(&c, &org).await;
    let mut dirs = Vec::new();
    for name in ["前", "後"] {
        let d = c
            .service
            .create_folder(&owner, None, name, None)
            .await
            .unwrap();
        c.fga
            .write_tuple(
                &editor.subject(),
                Relation::Editor,
                &owner.ns().folder(&d.id.to_string()),
            )
            .await
            .unwrap();
        dirs.push(d.id);
    }
    let file = c
        .service
        .write_file_internal(&owner, Some(dirs[0]), "直す.txt", b"m", "text/plain", None)
        .await
        .unwrap();
    let obj = owner.ns().file(&file.id.to_string());
    let to = Subject::object(&owner.ns().folder(&dirs[1].to_string()));
    c.gated.fail_writes.store(true, Ordering::SeqCst);
    let failed = c
        .service
        .update_file_with_base(&editor, file.id, None, Some(Some(dirs[1])), Some(1), None)
        .await;
    c.gated.fail_writes.store(false, Ordering::SeqCst);
    assert!(matches!(failed, Err(StorageError::Authz(_))), "{failed:?}");
    let (parent, version): (Option<Uuid>, i64) =
        sqlx::query_as("SELECT parent_id, version FROM node WHERE id = $1 AND tenant_id = $2")
            .bind(file.id)
            .bind(TENANT)
            .fetch_one(&c.pool)
            .await
            .unwrap();
    assert_eq!(parent, Some(dirs[1]), "移動は確定している");
    assert!(!has(&tuples_of(&c.fga, &obj).await, &to, Relation::Parent));

    let dest = dirs[1];
    let resend = |ctx: AuthContext| {
        let c = &c;
        async move {
            c.service
                .update_file_with_base(&ctx, file.id, None, Some(Some(dest)), Some(version), None)
                .await
        }
    };
    let r = resend(editor.clone()).await;
    assert!(
        matches!(r, Err(StorageError::Forbidden)),
        "継承だけの人: {r:?}"
    );
    resend(owner.clone())
        .await
        .expect("対象と移動先を編集できる人");
    assert!(has(&tuples_of(&c.fga, &obj).await, &to, Relation::Parent));
}

/// 認可を待っている間に改名で版が上がったら、早い断りも、認可の前に読んだ版でなく今の版を返す。
#[tokio::test]
async fn stale_base_version_reports_version_read_after_authorization() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c, &new_org()).await;
    let dir = c
        .service
        .create_folder(&ctx, None, "版", None)
        .await
        .unwrap()
        .id;
    c.service
        .update_folder(&ctx, dir, Some("版2"), None, None)
        .await
        .unwrap();
    for case in ["delete", "rename"] {
        let (reached, release) = c.gated.arm_check();
        let stale = async {
            match case {
                "delete" => {
                    c.service
                        .soft_delete_folder_if(
                            &ctx,
                            dir,
                            storage::service::FolderDeleteCondition {
                                base_version: Some(1),
                                only_if_empty: false,
                            },
                            None,
                        )
                        .await
                }
                _ => c
                    .service
                    .update_folder_with_base(&ctx, dir, Some("x"), None, Some(1), None)
                    .await
                    .map(drop),
            }
        };
        let rename = async {
            reached.await.unwrap();
            let node = c
                .service
                .update_folder(&ctx, dir, Some(&format!("版-{case}")), None, None)
                .await
                .unwrap();
            let _ = release.send(Release::Go);
            node.version
        };
        let (r, now) = tokio::join!(stale, rename);
        assert!(
            matches!(r, Err(StorageError::VersionConflict { current }) if current == now),
            "{case}: {r:?} 今の版 {now}"
        );
    }
}

/// `obj` の parent のタプルの相手（並べ替え済み）。
async fn parents_of(c: &Ctx, obj: &FgaObject) -> Vec<String> {
    let mut parents: Vec<String> = tuples_of(&c.fga, obj)
        .await
        .into_iter()
        .filter(|(_, r)| r == Relation::Parent.as_str())
        .map(|(u, _)| u)
        .collect();
    parents.sort();
    parents
}

/// 親のタプルを付けている途中で DB の接続（と行のロック）を失い、その間に次の移動が確定した後で、先の付与が成立しても、
/// もう親でないフォルダのタプルを残さない（初回の付与・やり直し・コミット失敗時の付け直しのどれでも）。
#[tokio::test]
async fn lost_lock_during_grant_leaves_only_current_parent() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c, &new_org()).await;
    let mut dirs = Vec::new();
    for name in ["元", "一", "二"] {
        let d = c
            .service
            .create_folder(&ctx, None, name, None)
            .await
            .unwrap();
        dirs.push(d.id);
    }
    for case in ["first", "retry", "compensate"] {
        let file = c
            .service
            .write_file_internal(
                &ctx,
                Some(dirs[0]),
                &format!("{case}.txt"),
                b"m",
                "text/plain",
                None,
            )
            .await
            .unwrap();
        let obj = ctx.ns().file(&file.id.to_string());
        // 先の移動（元 → 一）を、親のタプルを付ける直前（行を押さえている間）で止める。
        let (mut reached, mut release) = if case == "compensate" {
            c.gated.arm(Op::Delete, Relation::Parent, When::After)
        } else {
            c.gated.arm(Op::Write, Relation::Parent, When::Before)
        };
        let next = async {
            reached.await.unwrap();
            if case != "first" {
                if case == "compensate" {
                    // 旧親を外した後の接続を切って COMMIT を失敗させる。次に止まるのは旧親の付け直し。
                    cut_row_holder(&c.pool, file.id).await;
                }
                let (r, rel) = c.gated.arm(Op::Write, Relation::Parent, When::Before);
                let go = if case == "retry" {
                    Release::Fail
                } else {
                    Release::Go
                };
                let _ = release.send(go);
                (reached, release) = (r, rel);
                reached.await.unwrap();
            }
            cut_row_holder(&c.pool, file.id).await;
            // 次の移動は、外れたロックを待たずに確定する（親の付与は、先の付与が枠を返すまで待つ）。
            let second = c.service.move_file(&ctx, file.id, Some(dirs[2]), None);
            let late_grant = async {
                eventually("次の移動が確定する", || async {
                    file_in(&c.pool, dirs[2], &format!("{case}.txt"))
                        .await
                        .is_some()
                })
                .await;
                let _ = release.send(Release::Go);
            };
            let (second, ()) = tokio::join!(second, late_grant);
            second.expect("次の移動");
        };
        let (first, ()) = tokio::join!(
            c.service.move_file(&ctx, file.id, Some(dirs[1]), None),
            next
        );
        assert_eq!(first.is_ok(), case != "compensate", "{case}: {first:?}");
        let want = Subject::object(&ctx.ns().folder(&dirs[2].to_string()));
        assert_eq!(parents_of(&c, &obj).await, [want.as_str()], "{case}");
    }
}

/// 前の移動が残した余分な親のタプルは、同じ移動先への送り直し・改名・次の移動のどれでも、1 回目の付与で外れる
/// （ファイル・フォルダ、フォルダの中・ルートの直下）。
#[tokio::test]
async fn leftover_parent_is_removed_by_next_operation() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c, &new_org()).await;
    let mk = |name: String| {
        let (c, ctx) = (&c, &ctx);
        async move {
            c.service
                .create_folder(ctx, None, &name, None)
                .await
                .unwrap()
                .id
        }
    };
    let (home, other, stale) = (
        mk("家".into()).await,
        mk("別".into()).await,
        mk("元".into()).await,
    );
    let subject = |id: Uuid| Subject::object(&ctx.ns().folder(&id.to_string()));
    for at in [Some(home), None] {
        for is_file in [true, false] {
            for op in ["resend", "rename", "move"] {
                let name = format!("{op}-{is_file}-{}", at.is_some());
                let (id, obj) = if is_file {
                    let f = c
                        .service
                        .write_file_internal(&ctx, at, &name, b"m", "text/plain", None)
                        .await
                        .unwrap();
                    (f.id, ctx.ns().file(&f.id.to_string()))
                } else {
                    let d = c
                        .service
                        .create_folder(&ctx, at, &name, None)
                        .await
                        .unwrap();
                    (d.id, ctx.ns().folder(&d.id.to_string()))
                };
                // 遅れて成立した付与に見立てて、もう親でないフォルダのタプルを直接置く。
                c.fga
                    .write_tuple(&subject(stale), Relation::Parent, &obj)
                    .await
                    .unwrap();
                let renamed = format!("{name}-2");
                let (new_name, to, want) = match op {
                    "resend" => (None, Some(at), at),
                    "rename" => (Some(renamed.as_str()), None, at),
                    _ => (None, Some(Some(other)), Some(other)),
                };
                if is_file {
                    c.service.update_file(&ctx, id, new_name, to, None).await
                } else {
                    c.service.update_folder(&ctx, id, new_name, to, None).await
                }
                .expect("操作");
                let want: Vec<String> = want
                    .map(|w| subject(w).as_str().to_string())
                    .into_iter()
                    .collect();
                assert_eq!(parents_of(&c, &obj).await, want, "{name}");
            }
        }
    }
}

/// 認可のサーバが遅く、親のタプルの付け替えが溜まっても、DB の接続を持って待つのは枠の数だけで、ほかの処理の接続が
/// 残る（commit の前の旧親の剥奪と、commit の後の付与のどちらで溜まっても）。
#[tokio::test]
async fn slow_grants_do_not_exhaust_db_connections() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c, &new_org()).await;
    let mut dirs = Vec::new();
    for name in ["元", "先"] {
        let d = c
            .service
            .create_folder(&ctx, None, name, None)
            .await
            .unwrap();
        dirs.push(d.id);
    }
    for (from, what) in [(None, "付与"), (Some(dirs[0]), "剥奪")] {
        let mut files = Vec::new();
        for i in 0..8 {
            let name = format!("{what}{i}.txt");
            let f = c
                .service
                .write_file_internal(&ctx, from, &name, b"m", "text/plain", None)
                .await
                .unwrap();
            files.push(f.id);
        }
        c.gated.stall_writes.store(true, Ordering::SeqCst);
        let moves = futures::future::join_all(
            files
                .iter()
                .map(|f| c.service.move_file(&ctx, *f, Some(dirs[1]), None)),
        );
        let other = async {
            eventually("付け替えが溜まる", || async {
                c.gated.stalled.load(Ordering::SeqCst) >= 1
            })
            .await;
            // 絞れていなければ、この間に残りも溜まって、上限 5 のプールを使い切る。
            tokio::time::sleep(Duration::from_millis(500)).await;
            let stalled = c.gated.stalled.load(Ordering::SeqCst);
            let read = tokio::time::timeout(
                Duration::from_secs(5),
                c.service.get_metadata(&ctx, files[0], None),
            )
            .await;
            c.gated.stall_writes.store(false, Ordering::SeqCst);
            // 剥奪は移動先の行も押さえているので、枠を取った残りは行のロックで（接続を持って）待つ。
            assert!(stalled <= 2, "{what}: プールの半分まで: {stalled}");
            read.expect("ほかの処理が接続を取れる").expect("読み取り");
        };
        let (moved, ()) = tokio::join!(moves, other);
        for (f, r) in files.iter().zip(moved) {
            r.expect("移動");
            let want = Subject::object(&ctx.ns().folder(&dirs[1].to_string()));
            let parents = parents_of(&c, &ctx.ns().file(&f.to_string())).await;
            assert_eq!(parents, [want.as_str()], "{what}");
        }
    }
}

/// 旧い親から継承した editor で認可した後、行を押さえるまでの間に、対象か祖先が動いて権限を失ったら、認可を取り直して
/// Forbidden にする。版・空でないという答えも返さず、何も変えない（移動・改名・削除、ファイルとフォルダ）。
#[tokio::test]
async fn placement_change_after_authorization_is_reauthorized() {
    let Some(c) = setup().await else { return };
    let org = new_org();
    let owner = new_member(&c, &org).await;
    let editor = new_member(&c, &org).await;
    let mk = |parent: Option<Uuid>, name: String| {
        let (c, owner) = (&c, &owner);
        async move {
            c.service
                .create_folder(owner, parent, &name, None)
                .await
                .unwrap()
                .id
        }
    };
    let away = mk(None, "外".into()).await;
    let cases = [
        "rename-file",
        "move-file",
        "delete-file",
        "rename-folder",
        "delete-folder",
        "delete-empty",
    ];
    for (n, case) in cases.iter().enumerate() {
        for ancestor_moves in [false, true] {
            for base in [None, Some(1), Some(99)] {
                let tag = format!("{n}-{ancestor_moves}-{base:?}");
                // 共有（editor に編集を許す）/ 中 / 対象。動かすのは「中」か対象。
                let shared = mk(None, format!("共有{tag}")).await;
                c.fga
                    .write_tuple(
                        &editor.subject(),
                        Relation::Editor,
                        &owner.ns().folder(&shared.to_string()),
                    )
                    .await
                    .unwrap();
                let mid = mk(Some(shared), "中".into()).await;
                let is_file = case.ends_with("file");
                let (id, obj) = if is_file {
                    let f = c
                        .service
                        .write_file_internal(
                            &owner,
                            Some(mid),
                            &format!("{tag}.txt"),
                            b"m",
                            "text/plain",
                            None,
                        )
                        .await
                        .unwrap();
                    (f.id, owner.ns().file(&f.id.to_string()))
                } else {
                    let d = mk(Some(mid), format!("対象{tag}")).await;
                    // 中身があるので、認可が通っていれば「空でない」と答えてしまう。
                    mk(Some(d), "子".into()).await;
                    (d, owner.ns().folder(&d.to_string()))
                };
                let allowed = || async {
                    c.fga
                        .check(
                            &editor.subject(),
                            Relation::Editor,
                            &obj,
                            Consistency::HigherConsistency,
                        )
                        .await
                        .unwrap()
                };
                eventually("継承した editor が見える", allowed).await;

                let (reached, release) = c.gated.arm_check();
                let act = async {
                    let s = &c.service;
                    match *case {
                        "rename-file" => s
                            .update_file_with_base(&editor, id, Some("x.txt"), None, base, None)
                            .await
                            .map(drop),
                        "move-file" => s
                            .update_file_with_base(
                                &editor,
                                id,
                                None,
                                Some(Some(shared)),
                                base,
                                None,
                            )
                            .await
                            .map(drop),
                        "delete-file" => {
                            s.soft_delete_file_with_base(&editor, id, base, None).await
                        }
                        "rename-folder" => s
                            .update_folder_with_base(&editor, id, Some("x"), None, base, None)
                            .await
                            .map(drop),
                        _ => {
                            let condition = storage::service::FolderDeleteCondition {
                                base_version: base,
                                only_if_empty: *case == "delete-empty",
                            };
                            s.soft_delete_folder_if(&editor, id, condition, None).await
                        }
                    }
                };
                let relocate = async {
                    // 対象の認可は、まだ継承している時に通った。その後に動かす。
                    reached.await.unwrap();
                    let name = format!("動いた{tag}.txt");
                    if ancestor_moves {
                        c.service
                            .update_folder(&owner, mid, Some(&name), Some(Some(away)), None)
                            .await
                            .unwrap();
                    } else if is_file {
                        c.service
                            .update_file(&owner, id, Some(&name), Some(Some(away)), None)
                            .await
                            .unwrap();
                    } else {
                        c.service
                            .update_folder(&owner, id, Some(&name), Some(Some(away)), None)
                            .await
                            .unwrap();
                    }
                    let _ = release.send(Release::Go);
                };
                let row = || async {
                    sqlx::query_as::<_, (String, Option<Uuid>, i64, bool)>(
                        "SELECT name, parent_id, version, deleted_at IS NOT NULL FROM node \
                         WHERE id = $1 AND tenant_id = $2",
                    )
                    .bind(id)
                    .bind(TENANT)
                    .fetch_one(&c.pool)
                    .await
                    .unwrap()
                };
                let (r, ()) = tokio::join!(act, relocate);
                assert!(
                    matches!(r, Err(StorageError::Forbidden)),
                    "{case} {tag}: {r:?}"
                );
                let now = row().await;
                assert_eq!(now.2, if ancestor_moves { 1 } else { 2 }, "{case} {tag}");
                assert!(!now.3, "{case} {tag}: 消えていない");
            }
        }
    }
}

/// 認可した後に対象が動いても、動いた先でも編集できる人の操作は、認可を取り直して通る（断らない）。
#[tokio::test]
async fn placement_change_keeps_authorized_callers() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c, &new_org()).await;
    let to = c
        .service
        .create_folder(&ctx, None, "先", None)
        .await
        .unwrap()
        .id;
    let file = c
        .service
        .write_file_internal(&ctx, None, "a.txt", b"m", "text/plain", None)
        .await
        .unwrap();
    let (reached, release) = c.gated.arm_check();
    let relocate = async {
        reached.await.unwrap();
        c.service
            .move_file(&ctx, file.id, Some(to), None)
            .await
            .unwrap();
        let _ = release.send(Release::Go);
    };
    let (renamed, ()) = tokio::join!(
        c.service.rename_file(&ctx, file.id, "b.txt", None),
        relocate
    );
    let renamed = renamed.expect("取り直した認可で通る");
    assert_eq!(
        (renamed.name.as_str(), renamed.parent_id, renamed.version),
        ("b.txt", Some(to), 3)
    );
}
