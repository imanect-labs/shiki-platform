//! 自分に共有された会話の一覧（shiki-platform#649）の結合テスト（実 Postgres ＋実 OpenFGA）。
//!
//! - 人・ロールへの共有が、自分の権限つきで新しい順に出る。外すと消える
//! - 自分の会話・消した会話・ほかの組織とテナントの会話は出ない（タプルが残っていても DB の条件で落ちる）
//! - ListObjects の応答に入っていても、返す直前の確かめで見られないものは出ない
//! - 見られる会話が ListObjects の上限を超えても欠けない。見えない会話ばかりなら、空のページでも続きの位置を返す
//! - 1 ページの取得で、OpenFGA の口の呼び出しは会話の数によらず 1 回ずつにまとまる（50 問ごとの送信の分割は数えない）
//!
//! 各テストは自分のテナント（`t-<uuid>`）と OpenFGA のストアに閉じ、最後に行とストアを消す（落ちても消す）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use authz::client::{CheckTuple, OpenFgaClient, OpenFgaConfig};
use authz::visible::LIST_OBJECTS_MAX_RESULTS;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::{ChatStore, SharedThread, ThreadRole};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use storage::model::ShareTarget;
use storage::{SharedPosition, SHARED_SCAN_CHUNK, SHARED_SCAN_MAX_CHECKS};
use uuid::Uuid;

const ORG: &str = "acme";

/// 実 OpenFGA への問いの回数を数える。`stale` は ListObjects の応答にだけ足す（剥奪の直後の古い応答の再現）。
struct Counting {
    inner: OpenFgaClient,
    checks: AtomicUsize,
    batches: AtomicUsize,
    lists: AtomicUsize,
    stale: Mutex<Vec<String>>,
}

#[async_trait]
impl AuthzClient for Counting {
    async fn check(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
        c: Consistency,
    ) -> Result<bool, AuthzError> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        self.inner.check(s, r, o, c).await
    }
    async fn batch_check(
        &self,
        items: &[CheckTuple],
        c: Consistency,
    ) -> Result<Vec<bool>, AuthzError> {
        self.batches.fetch_add(1, Ordering::SeqCst);
        self.inner.batch_check(items, c).await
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
        self.inner.read_tuples(o, r).await
    }
    async fn list_objects(
        &self,
        s: &Subject,
        r: Relation,
        t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        let mut got = self.inner.list_objects(s, r, t).await?;
        got.extend(self.stale.lock().unwrap().iter().cloned());
        Ok(got)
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
    store: ChatStore,
    authz: Arc<Counting>,
    pool: PgPool,
    http: reqwest::Client,
    base_url: String,
    store_id: String,
    model_id: String,
    tenant: String,
    alice: AuthContext,
    bob: AuthContext,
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
            base_url: base_url.clone(),
            store_name: format!("shiki-chat-shared-{}", Uuid::new_v4()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA 接続");
    let (store_id, model_id) = (client.store_id().to_string(), client.model_id().to_string());
    let authz = Arc::new(Counting {
        inner: client,
        checks: AtomicUsize::new(0),
        batches: AtomicUsize::new(0),
        lists: AtomicUsize::new(0),
        stale: Mutex::new(vec![]),
    });
    let store = ChatStore::connect(
        pool.clone(),
        Arc::clone(&authz) as Arc<dyn AuthzClient>,
        None,
    )
    .await
    .expect("ChatStore");
    let tenant = format!("t-{}", Uuid::new_v4());
    Some(Env {
        store,
        authz,
        pool,
        http: reqwest::Client::new(),
        base_url,
        store_id,
        model_id,
        alice: ctx(&tenant, ORG, "alice"),
        bob: ctx(&tenant, ORG, "bob"),
        tenant,
    })
}

/// テストの本体を走らせ、落ちても行とストアを消してから結果を返す。
async fn run<F, Fut>(body: F)
where
    F: FnOnce(Arc<Env>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let Some(env) = setup().await else { return };
    let env = Arc::new(env);
    let outcome = tokio::spawn(body(Arc::clone(&env))).await;
    let rows = sqlx::query("DELETE FROM thread WHERE tenant_id = $1 OR tenant_id = $1 || '-other'")
        .bind(&env.tenant)
        .execute(&env.pool)
        .await;
    let store = env
        .http
        .delete(format!("{}/stores/{}", env.base_url, env.store_id))
        .send()
        .await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
    rows.expect("行の片付け");
    assert!(store.expect("ストアの片付け").status().is_success());
}

impl Env {
    async fn thread(&self, by: &AuthContext, title: &str) -> Uuid {
        self.store
            .create_thread(by, title, false, None, None)
            .await
            .unwrap()
            .id
    }

    async fn share(&self, id: Uuid, target: &ShareTarget, role: ThreadRole) {
        self.store
            .share_thread(&self.alice, id, target, role, None)
            .await
            .unwrap();
    }

    async fn unshare(&self, id: Uuid, target: &ShareTarget, role: ThreadRole) {
        self.store
            .unshare_thread(&self.alice, id, target, role, None)
            .await
            .unwrap();
    }

    async fn first_page(&self, who: &AuthContext) -> Vec<SharedThread> {
        self.store
            .list_shared_with_me(who, None, 50, None)
            .await
            .unwrap()
            .items
    }

    /// 続きがなくなるまで読む（ページごとの件数も返す）。
    async fn read_all(&self, limit: usize) -> (Vec<Uuid>, Vec<usize>) {
        let (mut ids, mut sizes) = (Vec::new(), Vec::new());
        let mut after: Option<SharedPosition> = None;
        for _ in 0..50 {
            let page = self
                .store
                .list_shared_with_me(&self.bob, after, limit, None)
                .await
                .unwrap();
            sizes.push(page.items.len());
            ids.extend(page.items.iter().map(|t| t.id));
            match page.next {
                Some(p) => after = Some(p),
                None => return (ids, sizes),
            }
        }
        panic!("続きの位置が終わらない");
    }

    /// bob を viewer にした、DB に無い会話のタプルを直接書く（実効集合を上限の外へ押し出す詰め物）。
    async fn fill_beyond_cap(&self) {
        let keys: Vec<serde_json::Value> = (0..LIST_OBJECTS_MAX_RESULTS + 100)
            .map(|_| {
                let object = self.bob.ns().thread(&Uuid::new_v4().to_string());
                serde_json::json!({
                    "user": self.bob.subject().as_str(), "relation": "viewer", "object": object.as_str(),
                })
            })
            .collect();
        for chunk in keys.chunks(100) {
            let resp = self
                .http
                .post(format!("{}/stores/{}/write", self.base_url, self.store_id))
                .json(&serde_json::json!({
                    "writes": { "tuple_keys": chunk }, "authorization_model_id": self.model_id,
                }))
                .send()
                .await
                .unwrap();
            assert!(resp.status().is_success(), "{}", resp.text().await.unwrap());
        }
    }

    /// タプルの無い会話の行を直接入れる（`later` なら、ほかの会話より新しい）。
    async fn rows(&self, owner: &str, n: usize, later: bool) {
        sqlx::query(
            "INSERT INTO thread (org, tenant_id, owner, title, updated_at) \
             SELECT $1, $2, $3, '見えない-' || g, now() + make_interval(hours => $5) \
             FROM generate_series(1, $4) AS g",
        )
        .bind(ORG)
        .bind(&self.tenant)
        .bind(owner)
        .bind(i32::try_from(n).unwrap())
        .bind(i32::from(later) * 2 - 1)
        .execute(&self.pool)
        .await
        .unwrap();
    }
}

fn bob() -> ShareTarget {
    ShareTarget::User { id: "bob".into() }
}

#[tokio::test]
async fn shares_to_a_person_and_a_role_appear_with_my_role_and_disappear_when_revoked() {
    run(|env| async move {
        let sales = ShareTarget::Role { id: "sales".into() };
        // bob は営業1課のメンバーで、営業1課は sales の配下（上のロールへの共有も届く）。
        let ns = env.bob.ns();
        env.authz
            .write_tuple(&env.bob.subject(), Relation::Member, &ns.role("sales-1"))
            .await
            .unwrap();
        env.authz
            .write_tuple(
                &ShareTarget::Role {
                    id: "sales-1".into(),
                }
                .subject(&ns),
                Relation::Member,
                &ns.role("sales"),
            )
            .await
            .unwrap();

        let direct = env.thread(&env.alice, "人への共有").await;
        env.share(direct, &bob(), ThreadRole::Viewer).await;
        let commented = env.thread(&env.alice, "コメント").await;
        env.share(commented, &bob(), ThreadRole::Commenter).await;
        let by_role = env.thread(&env.alice, "ロールへの共有").await;
        env.share(by_role, &sales, ThreadRole::Editor).await;
        env.share(by_role, &bob(), ThreadRole::Viewer).await;
        let private = env.thread(&env.alice, "共有しない").await;

        let got = env.first_page(&env.bob).await;
        // 新しい順。人とロールの両方で共有されていれば、強いほうの権限になる。
        assert_eq!(
            got.iter().map(|t| (t.id, t.my_role)).collect::<Vec<_>>(),
            vec![
                (by_role, ThreadRole::Editor),
                (commented, ThreadRole::Commenter),
                (direct, ThreadRole::Viewer),
            ]
        );
        assert!(got.iter().all(|t| t.owner == "alice" && t.id != private));
        assert_eq!(got[2].title, "人への共有");
        // 持ち主の一覧と、共有されていない人の一覧には出ない。
        assert!(env.first_page(&env.alice).await.is_empty());
        assert!(env
            .first_page(&ctx(&env.tenant, ORG, "carol"))
            .await
            .is_empty());

        env.unshare(direct, &bob(), ThreadRole::Viewer).await;
        env.unshare(by_role, &sales, ThreadRole::Editor).await;
        let got = env.first_page(&env.bob).await;
        assert_eq!(
            got.iter().map(|t| (t.id, t.my_role)).collect::<Vec<_>>(),
            vec![
                (by_role, ThreadRole::Viewer),
                (commented, ThreadRole::Commenter)
            ],
            "外した分だけ消え、残った共有の権限になる"
        );
        // ロールから外れると、ロールへの共有は出ない。
        env.unshare(by_role, &bob(), ThreadRole::Viewer).await;
        env.share(by_role, &sales, ThreadRole::Viewer).await;
        assert_eq!(env.first_page(&env.bob).await.len(), 2);
        env.authz
            .delete_tuple(&env.bob.subject(), Relation::Member, &ns.role("sales-1"))
            .await
            .unwrap();
        assert_eq!(env.first_page(&env.bob).await.len(), 1);
    })
    .await;
}

#[tokio::test]
async fn own_deleted_other_org_and_other_tenant_threads_never_appear() {
    run(|env| async move {
        let shared = env.thread(&env.alice, "共有").await;
        env.share(shared, &bob(), ThreadRole::Viewer).await;
        // 自分の会話（自分への閲覧のタプルがあっても出ない）。
        let own = env.thread(&env.bob, "bob の会話").await;
        // 消した会話・別の組織の会話・別のテナントの会話。どれも bob の閲覧のタプルを残す。
        let deleted = env.thread(&env.alice, "消した会話").await;
        sqlx::query("UPDATE thread SET deleted_at = now() WHERE id = $1 AND tenant_id = $2")
            .bind(deleted)
            .bind(&env.tenant)
            .execute(&env.pool)
            .await
            .unwrap();
        let other_org = env
            .thread(&ctx(&env.tenant, "globex", "dave"), "別の組織")
            .await;
        let other = format!("{}-other", env.tenant);
        let other_tenant = env.thread(&ctx(&other, ORG, "erin"), "別のテナント").await;
        for id in [own, deleted, other_org, other_tenant] {
            env.authz
                .write_tuple(
                    &env.bob.subject(),
                    Relation::Viewer,
                    &env.bob.ns().thread(&id.to_string()),
                )
                .await
                .unwrap();
        }
        let ids = |v: Vec<SharedThread>| v.into_iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(ids(env.first_page(&env.bob).await), vec![shared]);
        // 上限に届いた経路（DB の候補を絞る）でも同じ。
        env.fill_beyond_cap().await;
        assert_eq!(ids(env.first_page(&env.bob).await), vec![shared]);

        // API で消した会話も出ない。
        env.store
            .delete_thread(&env.alice, shared, None)
            .await
            .unwrap();
        assert!(env.first_page(&env.bob).await.is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_page_is_rechecked_and_asks_openfga_a_fixed_number_of_times() {
    run(|env| async move {
        let mut shared = Vec::new();
        for i in 0..8 {
            let id = env.thread(&env.alice, &format!("共有-{i}")).await;
            env.share(id, &bob(), ThreadRole::Viewer).await;
            shared.push(id);
        }
        // ListObjects だけが古く、共有を外した会話をまだ返す。
        let revoked = env.thread(&env.alice, "外した会話").await;
        env.authz.stale.lock().unwrap().push(
            env.bob
                .ns()
                .thread(&revoked.to_string())
                .as_str()
                .to_string(),
        );
        for c in [&env.authz.checks, &env.authz.batches, &env.authz.lists] {
            c.store(0, Ordering::SeqCst);
        }
        let got = env.first_page(&env.bob).await;
        shared.reverse();
        assert_eq!(
            got.iter().map(|t| t.id).collect::<Vec<_>>(),
            shared,
            "返す直前の確かめで落ちる"
        );
        let count = |c: &AtomicUsize| c.load(Ordering::SeqCst);
        assert_eq!(
            (
                count(&env.authz.lists),
                count(&env.authz.batches),
                count(&env.authz.checks)
            ),
            (1, 1, 0),
            "一覧 1 回とまとめた確かめの呼び出し 1 回だけで、会話ごとには問わない（8 件 × 3 問なので送信も 1 回）"
        );
        // ページに落ちた会話があっても、続きは重ならず漏れない。
        let (ids, _) = env.read_all(3).await;
        assert_eq!(ids, shared);
    })
    .await;
}

#[tokio::test]
async fn threads_beyond_the_list_objects_cap_are_listed() {
    run(|env| async move {
        // 詰め物を先に積み、本物の共有は後から張る（ListObjects が返す 1,000 件に入らない位置）。
        env.fill_beyond_cap().await;
        let mut shared = Vec::new();
        for i in 0..5 {
            let id = env.thread(&env.alice, &format!("共有-{i}")).await;
            env.share(id, &bob(), ThreadRole::Viewer).await;
            shared.push(id);
        }
        env.thread(&env.alice, "共有しない").await;
        // 候補の 1 回分より古い側にも見えない会話を置く（候補を何回かに分けて引く）。
        env.rows(
            "carol",
            usize::try_from(SHARED_SCAN_CHUNK).unwrap() + 50,
            false,
        )
        .await;

        let (ids, _) = env.read_all(2).await;
        let got: HashSet<Uuid> = ids.iter().copied().collect();
        assert_eq!(got.len(), ids.len(), "ページが重ならない");
        shared.reverse();
        assert_eq!(ids, shared, "共有したものだけが漏れなく新しい順に出る");
    })
    .await;
}

#[tokio::test]
async fn invisible_threads_stop_at_the_check_budget_and_the_rest_follows() {
    run(|env| async move {
        env.fill_beyond_cap().await;
        let shared = env.thread(&env.alice, "共有-古い").await;
        env.share(shared, &bob(), ThreadRole::Viewer).await;
        env.rows("carol", SHARED_SCAN_MAX_CHECKS + 300, true).await;

        let (ids, sizes) = env.read_all(50).await;
        assert_eq!(ids, vec![shared], "読み進めると残りが出る");
        assert_eq!(sizes[0], 0, "見えないものばかりのページは空でも続きがある");
    })
    .await;
}

/// 上限に届いた経路で候補を引く文は、並びの索引（migration 0182）を逆にたどって打ち切り、並べ直さない。続きの文は、値を
/// 見ない汎用の計画でも、続きの位置が索引の条件に入る（入らないと、ページが進むほど手前の行を読み直す）。
#[tokio::test]
async fn the_candidate_scan_walks_the_order_index_from_the_position() {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    let position = "'2026-01-01T00:00:00Z', '00000000-0000-4000-8000-000000000001'";
    for (name, types, sql, args) in [
        (
            "scan_first",
            "",
            chat::SHARED_THREAD_SCAN_FIRST_SQL,
            String::new(),
        ),
        (
            "scan_after",
            ", timestamptz, uuid",
            chat::SHARED_THREAD_SCAN_AFTER_SQL,
            format!(", {position}"),
        ),
    ] {
        let mut tx = pool.begin().await.unwrap();
        // 空に近い表でも索引を選べるかだけを見る（索引で並びを満たせないと Sort が残る）。
        sqlx::raw_sql(&format!(
            "SET LOCAL enable_seqscan = off; SET LOCAL enable_sort = off; \
             SET LOCAL plan_cache_mode = force_generic_plan; \
             PREPARE {name} (text, text, text, bigint{types}) AS {sql}"
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
        let rows = sqlx::raw_sql(&format!(
            "EXPLAIN EXECUTE {name} ('t-plan', 'acme', 'alice', 200{args})"
        ))
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        sqlx::raw_sql(&format!("DEALLOCATE {name}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        let plan: Vec<String> = rows
            .iter()
            .map(|r| sqlx::Row::get::<String, _>(r, 0))
            .collect();
        let text = plan.join("\n");
        assert!(text.contains("thread_shared_scan_idx"), "{text}");
        assert!(!text.contains("Sort"), "{text}");
        let cond = plan.iter().find(|l| l.contains("Index Cond")).unwrap();
        assert!(cond.contains("$1"), "汎用の計画になっていない: {text}");
        assert_eq!(cond.contains("updated_at"), name == "scan_after", "{text}");
    }
}
