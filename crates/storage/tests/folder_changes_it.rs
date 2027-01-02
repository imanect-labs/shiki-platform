//! フォルダの中の変更を続きから取る（`StorageService::folder_changes`）の結合テスト（実 Postgres ＋実 OpenFGA ＋ RustFS）。
//!
//! - でたらめな順の操作（作成・更新・改名・範囲の中と外への移動・ゴミ箱・復元・完全な削除・共有と共有リンクとロール）を
//!   続けても、「全件一覧＋続き」から作った状態が今の状態と同じになる
//! - 並行する書き込みの間に読んでも取りこぼさない。番号を振った後にコミットされた書き込みも届く
//! - 見えなくなったら 404・移った先やシステム領域や、ほかの人の共有を明かさない・使えない位置は取り直し
//! - 期限を過ぎた記録の掃除と、テナントの撤去・RLS
//!
//! 各テストは自分のテナント（`t-<uuid>`）と OpenFGA のストアに閉じ、最後に消す（落ちても消す）。
//! 1 万件の計測は `FOLDER_CHANGES_BENCH=1` のときだけ走る。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Consistency, Principal, Relation};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use storage::{
    object_store::S3Config, ChangesFrom, FolderChangeKind, FolderChangesPage, GeneralAccessLevel,
    ObjectStore, S3ObjectStore, ShareRole, ShareTarget, StorageError, StorageService,
};
use uuid::Uuid;

const ORG: &str = "acme";

struct Env {
    service: StorageService,
    pool: PgPool,
    authz: Arc<dyn AuthzClient>,
    http: reqwest::Client,
    store_url: String,
    tenant: String,
    alice: AuthContext,
    bob: AuthContext,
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
        .max_connections(16)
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
            store_name: format!("shiki-folder-changes-{}", Uuid::new_v4()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA 接続");
    let store_url = format!("{base_url}/stores/{}", client.store_id());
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
    )
    .with_folder_changes_per_minute(1_000_000);
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = ctx(&tenant, "alice");
    let bob = ctx(&tenant, "bob");
    for u in [&alice, &bob] {
        authz
            .write_tuple(&u.subject(), Relation::Member, &u.ns().organization(ORG))
            .await
            .unwrap();
    }
    Some(Env {
        service,
        pool,
        authz,
        http: reqwest::Client::new(),
        store_url,
        tenant,
        alice,
        bob,
    })
}

/// 本体を走らせ、落ちても片付け（テナントの撤去・ストア）をしてから結果を返す。撤去の後に記録が残らないことも見る。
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
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM folder_change WHERE tenant_id = $1")
        .bind(&env.tenant)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    env.http.delete(&env.store_url).send().await.unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
    purged.expect("テナントの撤去");
    assert_eq!(left, 0, "撤去したテナントの記録が残らない");
}

/// 受け取る側が持つ 1 件（親・名前・版・digest・大きさ・編集できるか）。
type Item = (Option<Uuid>, String, i64, Option<String>, Option<i64>, bool);

/// 変更を当てて手元の状態を作る受け取り側。
#[derive(Default)]
struct Client {
    cursor: Option<String>,
    items: BTreeMap<Uuid, Item>,
    /// 届いたことのある id。
    seen: BTreeSet<Uuid>,
}

impl Client {
    fn apply(&mut self, page: &FolderChangesPage) {
        for e in &page.entries {
            self.seen.insert(e.id);
            match (&e.change, &e.current) {
                (FolderChangeKind::Changed, Some((n, can_edit))) => {
                    self.items.insert(
                        e.id,
                        (
                            n.parent_id,
                            n.name.clone(),
                            n.version,
                            n.blob_sha256.clone(),
                            n.size_bytes,
                            *can_edit,
                        ),
                    );
                }
                (FolderChangeKind::Changed, None) => panic!("changed には状態が要る"),
                (_, None) => {
                    self.items.remove(&e.id);
                }
                (_, Some(_)) => panic!("無くなったものの状態は返さない"),
            }
        }
        self.cursor = Some(page.next.clone());
    }

    /// 1 ページ読んで当てる。
    async fn step(
        &mut self,
        env: &Env,
        who: &AuthContext,
        folder: Uuid,
        limit: usize,
    ) -> Result<FolderChangesPage, StorageError> {
        let from = self
            .cursor
            .as_deref()
            .map_or(ChangesFrom::Start, ChangesFrom::Position);
        let page = env
            .service
            .folder_changes(who, folder, from, limit, None)
            .await?;
        self.apply(&page);
        Ok(page)
    }

    /// 続きが無くなるまで読む。届いた件数を返す。
    async fn drain(&mut self, env: &Env, who: &AuthContext, folder: Uuid, limit: usize) -> usize {
        let mut got = 0;
        for _ in 0..5_000 {
            let page = self.step(env, who, folder, limit).await.unwrap();
            assert!(page.entries.len() <= limit);
            got += page.entries.len();
            if !page.has_more {
                return got;
            }
        }
        panic!("読み終わらない");
    }
}

/// id・種類・親・名前・版・digest・大きさ。
type TruthRow = (
    Uuid,
    String,
    Option<Uuid>,
    String,
    i64,
    Option<String>,
    Option<i64>,
);

/// 今の状態（DB の木と、1 件ずつの OpenFGA の判定）。
async fn truth(env: &Env, who: &AuthContext, folder: Uuid) -> BTreeMap<Uuid, Item> {
    let rows: Vec<TruthRow> = sqlx::query_as(
        "SELECT n.id, n.kind, n.parent_id, n.name, n.version, n.blob_sha256, n.size_bytes \
         FROM node n JOIN node_closure c ON c.descendant = n.id AND c.tenant_id = $1 \
         WHERE n.tenant_id = $1 AND c.ancestor = $2 AND c.depth > 0 \
           AND n.deleted_at IS NULL AND NOT n.system",
    )
    .bind(&env.tenant)
    .bind(folder)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    let mut out = BTreeMap::new();
    for (id, kind, parent, name, version, sha, size) in rows {
        let ns = who.ns();
        let obj = if kind == "folder" {
            ns.folder(&id.to_string())
        } else {
            ns.file(&id.to_string())
        };
        let edit = env
            .authz
            .check(
                &who.subject(),
                Relation::Editor,
                &obj,
                Consistency::HigherConsistency,
            )
            .await
            .unwrap();
        out.insert(id, (parent, name, version, sha, size, edit));
    }
    out
}

fn user(id: &str) -> ShareTarget {
    ShareTarget::User { id: id.into() }
}

impl Env {
    async fn folder(&self, parent: Option<Uuid>, name: &str) -> Uuid {
        self.service
            .create_folder(&self.alice, parent, name, None)
            .await
            .unwrap()
            .id
    }

    async fn file(&self, parent: Uuid, name: &str) -> Uuid {
        self.service
            .write_file_internal(
                &self.alice,
                Some(parent),
                name,
                name.as_bytes(),
                "text/plain",
                None,
            )
            .await
            .unwrap()
            .id
    }

    async fn share(&self, node: Uuid, to: &ShareTarget, role: ShareRole) {
        self.service
            .share_node(&self.alice, node, to, role, None)
            .await
            .unwrap();
    }

    async fn unshare(&self, node: Uuid, to: &ShareTarget, role: ShareRole) {
        self.service
            .unshare_node(&self.alice, node, to, role, None)
            .await
            .unwrap();
    }

    /// bob に閲覧で共有した範囲のフォルダと、共有していない外のフォルダ。
    async fn scope(&self) -> (Uuid, Uuid) {
        let inside = self.folder(None, "範囲").await;
        let outside = self.folder(None, "外").await;
        self.share(inside, &user("bob"), ShareRole::Viewer).await;
        (inside, outside)
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % n as u64).unwrap()
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> Option<T> {
        (!from.is_empty()).then(|| from[self.below(from.len())])
    }
}

/// `under` の下の（自身を除く）生きている・ゴミ箱にあるノード。
async fn nodes(env: &Env, under: &[Uuid], kind: &str, trashed: bool) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT DISTINCT n.id FROM node n JOIN node_closure c ON c.descendant = n.id \
         WHERE n.tenant_id = $1 AND c.ancestor = ANY($2) AND c.depth > 0 AND n.kind LIKE $3 \
           AND (n.deleted_at IS NOT NULL) = $4 ORDER BY n.id",
    )
    .bind(&env.tenant)
    .bind(under)
    .bind(kind)
    .bind(trashed)
    .fetch_all(&env.pool)
    .await
    .unwrap()
}

/// でたらめな操作を 1 つする（名前の衝突・循環などで断られるのは、何も起きなかった操作として数える）。
async fn random_op(env: &Env, rng: &mut Rng, inside: Uuid, outside: Uuid, n: usize) {
    let s = &env.service;
    let a = &env.alice;
    let roots = [inside, outside];
    let folders = nodes(env, &roots, "folder", false).await;
    let files = nodes(env, &roots, "file", false).await;
    let mut parents = folders.clone();
    parents.extend([inside, inside, outside]);
    let parent = rng.pick(&parents).unwrap();
    let name = format!("n{n}");
    let role = ShareTarget::Role { id: "sales".into() };
    let sales = env.bob.ns().role("sales");
    match rng.below(20) {
        0..=2 => drop(s.create_folder(a, Some(parent), &name, None).await),
        3..=6 => drop(env.file(parent, &name).await),
        7 | 8 => {
            if let Some(f) = rng.pick(&files) {
                s.update_file_content_internal(a, f, name.as_bytes(), "text/plain", None)
                    .await
                    .unwrap();
            }
        }
        9 => {
            if let Some(f) = rng.pick(&files) {
                s.rename_file(a, f, &name, None).await.unwrap();
            }
            if let Some(f) = rng.pick(&folders) {
                s.update_folder(a, f, Some(&format!("d{n}")), None, None)
                    .await
                    .unwrap();
            }
        }
        10 | 11 => {
            if let Some(f) = rng.pick(&files) {
                drop(s.move_file(a, f, Some(parent), None).await);
            }
        }
        12 | 13 => {
            if let Some(f) = rng.pick(&folders) {
                drop(s.move_folder(a, f, Some(parent), None).await);
            }
        }
        14 => {
            if let Some(f) = rng.pick(&files) {
                s.soft_delete_file(a, f, None).await.unwrap();
            }
            if rng.below(2) == 0 {
                if let Some(f) = rng.pick(&folders) {
                    drop(s.soft_delete_folder(a, f, None).await);
                }
            }
        }
        15 => {
            for _ in 0..2 {
                if let Some(f) = rng.pick(&nodes(env, &roots, "folder", true).await) {
                    drop(s.restore_folder(a, f, None).await);
                }
                if let Some(f) = rng.pick(&nodes(env, &roots, "file", true).await) {
                    drop(s.restore_file(a, f, None).await);
                }
            }
        }
        16 => {
            if let Some(f) = rng.pick(&nodes(env, &roots, "%", true).await) {
                drop(s.purge_node(a, f, None).await);
            }
        }
        17 => {
            let mut all = folders.clone();
            all.extend(&files);
            all.push(inside);
            let target = rng.pick(&all).unwrap();
            let to = if rng.below(2) == 0 { user("bob") } else { role };
            if rng.below(2) == 0 {
                env.share(target, &to, ShareRole::Editor).await;
            } else {
                env.unshare(target, &to, ShareRole::Editor).await;
            }
        }
        18 => {
            // ロールへの所属が変わる（ドライブの書き込みは起きない）。
            let bob = env.bob.subject();
            if rng.below(2) == 0 {
                env.authz
                    .write_tuple(&bob, Relation::Member, &sales)
                    .await
                    .unwrap();
            } else {
                env.authz
                    .delete_tuple(&bob, Relation::Member, &sales)
                    .await
                    .unwrap();
            }
        }
        _ => {
            if let Some(f) = rng.pick(&folders) {
                let links = s.list_share_links(a, f, None).await.unwrap();
                match links.first() {
                    Some(l) => s.revoke_share_link(a, l.link_id, None).await.unwrap(),
                    None => {
                        let level = GeneralAccessLevel::Organization;
                        s.create_share_link(a, f, level, ShareRole::Editor, None, None, None, None)
                            .await
                            .unwrap();
                    }
                }
            }
        }
    }
}

async fn random_run(seed: u64) {
    run(move |env| async move {
        let mut rng = Rng(seed);
        let (inside, outside) = env.scope().await;
        for n in 0..15 {
            random_op(&env, &mut rng, inside, outside, n).await;
        }
        let mut viewer = Client::default();
        let mut owner = Client::default();
        for n in 100..260 {
            random_op(&env, &mut rng, inside, outside, n).await;
            // 全件一覧・出し直しの途中にも操作が挟まるよう、ときどき 1 ページだけ読む。
            let limit = 1 + rng.below(7);
            viewer.step(&env, &env.bob, inside, limit).await.unwrap();
            if rng.below(8) == 0 {
                viewer.drain(&env, &env.bob, inside, limit).await;
                let now = truth(&env, &env.bob, inside).await;
                assert_eq!(viewer.items, now, "bob・seed {seed}・操作 {n}");
                owner.drain(&env, &env.alice, inside, 500).await;
                let now = truth(&env, &env.alice, inside).await;
                assert_eq!(owner.items, now, "alice・seed {seed}・操作 {n}");
            }
        }
        viewer.drain(&env, &env.bob, inside, 3).await;
        assert_eq!(viewer.items, truth(&env, &env.bob, inside).await);
        let mut fresh = Client::default();
        fresh.drain(&env, &env.bob, inside, 500).await;
        assert_eq!(viewer.items, fresh.items, "はじめからの一覧とも同じ");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn random_operations_converge_seed_1() {
    random_run(0x9E37_79B9_7F4A_7C15).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn random_operations_converge_seed_2() {
    random_run(0xD1B5_4A32_D192_ED03).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn random_operations_converge_seed_3() {
    random_run(0x2545_F491_4F6C_DD1D).await;
}

/// 何本も同時に書いている間に読み続けても、終わったときに 1 件も欠けない。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_are_never_missed() {
    run(|env| async move {
        let (inside, outside) = env.scope().await;
        let sub = env.folder(Some(inside), "中").await;
        let stop = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        for limit in [3, 50] {
            let (env, stop) = (Arc::clone(&env), Arc::clone(&stop));
            readers.push(tokio::spawn(async move {
                let mut c = Client::default();
                while !stop.load(Ordering::Relaxed) {
                    c.step(&env, &env.bob, inside, limit).await.unwrap();
                }
                c.drain(&env, &env.bob, inside, limit).await;
                c.items
            }));
        }
        let mut writers = Vec::new();
        for w in 0..6 {
            let env = Arc::clone(&env);
            writers.push(tokio::spawn(async move {
                for i in 0..25 {
                    let home = if i % 2 == 0 { inside } else { sub };
                    let f = env.file(home, &format!("w{w}-{i}")).await;
                    match i % 5 {
                        0 => drop(
                            env.service
                                .move_file(&env.alice, f, Some(outside), None)
                                .await
                                .unwrap(),
                        ),
                        1 => drop(
                            env.service
                                .rename_file(&env.alice, f, &format!("r{w}-{i}"), None)
                                .await
                                .unwrap(),
                        ),
                        2 => env
                            .service
                            .soft_delete_file(&env.alice, f, None)
                            .await
                            .unwrap(),
                        3 => drop(
                            env.service
                                .move_file(&env.alice, f, Some(inside), None)
                                .await
                                .unwrap(),
                        ),
                        _ => {}
                    }
                }
            }));
        }
        for w in writers {
            w.await.unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        let now = truth(&env, &env.bob, inside).await;
        assert_eq!(
            now.len(),
            1 + 6 * 15,
            "消したもの・外へ出したものを除いた数"
        );
        for r in readers {
            assert_eq!(r.await.unwrap(), now);
        }
    })
    .await;
}

/// 先に書き始めて後からコミットした変更が、間に読んだ位置より後で届く（番号の順とコミットの順の入れ替わり）。
#[tokio::test(flavor = "multi_thread")]
async fn a_write_committed_after_a_later_one_is_delivered() {
    run(|env| async move {
        let (inside, _) = env.scope().await;
        let slow = env.file(inside, "slow").await;
        let mut c = Client::default();
        c.drain(&env, &env.bob, inside, 100).await;
        let mut tx = env.pool.begin().await.unwrap();
        sqlx::query("UPDATE node SET name = 'slow2', version = version + 1 WHERE id = $1")
            .bind(slow)
            .execute(&mut *tx)
            .await
            .unwrap();
        let fast = env.file(inside, "fast").await;
        assert_eq!(
            c.drain(&env, &env.bob, inside, 100).await,
            1,
            "確定した分だけ"
        );
        assert!(c.items.contains_key(&fast));
        tx.commit().await.unwrap();
        assert_eq!(c.drain(&env, &env.bob, inside, 100).await, 1);
        assert_eq!(c.items[&slow].1, "slow2");
        assert_eq!(
            c.drain(&env, &env.bob, inside, 100).await,
            0,
            "変更が無ければ空"
        );
    })
    .await;
}

/// 初めて読むときに、登録を見ずに書き始めていた変更があれば、終わるのを待ってから一覧を始める。
#[tokio::test(flavor = "multi_thread")]
async fn the_first_listing_waits_for_writes_that_missed_the_registration() {
    run(|env| async move {
        let (inside, outside) = env.scope().await;
        let slow = env.file(inside, "slow").await;
        // 登録の直前に確定した移動で、親のタプルがまだ付いていないもの。
        let moved = env.file(outside, "moved").await;
        env.service
            .move_file(&env.alice, moved, Some(inside), None)
            .await
            .unwrap();
        let ns = env.alice.ns();
        let parent = authz::Subject::object(&ns.folder(&inside.to_string()));
        let obj = ns.file(&moved.to_string());
        env.authz
            .delete_tuple(&parent, Relation::Parent, &obj)
            .await
            .unwrap();

        // ドライブに書いていない長いトランザクションは待たない（待つと、下の一覧が終わらない）。
        let mut other = env.pool.begin().await.unwrap();
        sqlx::query("CREATE TEMP TABLE unrelated AS SELECT pg_current_xact_id()")
            .execute(&mut *other)
            .await
            .unwrap();
        let mut tx = env.pool.begin().await.unwrap();
        sqlx::query("UPDATE node SET name = 'slow2', version = version + 1 WHERE id = $1")
            .bind(slow)
            .execute(&mut *tx)
            .await
            .unwrap();
        let mut c = Client::default();
        for _ in 0..2 {
            let page = c.step(&env, &env.bob, inside, 100).await.unwrap();
            assert!(page.entries.is_empty() && page.has_more && page.listing && page.waiting);
        }
        tx.commit().await.unwrap();
        // ほかのテストの書き込みも待つので、一覧が始まるまで読む。
        while c.items.is_empty() {
            c.step(&env, &env.bob, inside, 100).await.unwrap();
        }
        assert_eq!(c.items[&slow].1, "slow2");
        let page = c.step(&env, &env.bob, inside, 100).await.unwrap();
        assert!(page.has_more && page.waiting, "親のタプルを待つ");
        env.authz
            .write_tuple(&parent, Relation::Parent, &obj)
            .await
            .unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert_eq!(c.items, truth(&env, &env.bob, inside).await);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_moved_in_arrives_with_its_contents_and_leaves_without_a_trace() {
    run(|env| async move {
        let (inside, outside) = env.scope().await;
        let top = env.folder(Some(outside), "丸ごと").await;
        let deep = env.folder(Some(top), "奥").await;
        for i in 0..12 {
            env.file(deep, &format!("f{i}")).await;
        }
        let mut c = Client::default();
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(c.items.is_empty());
        let a = &env.alice;
        env.service
            .move_folder(a, top, Some(inside), None)
            .await
            .unwrap();
        assert_eq!(c.drain(&env, &env.bob, inside, 5).await, 14);
        let mut fresh = Client::default();
        env.service
            .update_folder(a, top, Some("改名"), None, None)
            .await
            .unwrap();
        // 移動の直後だけは、親のタプルを待つために重ねて届ける。
        age(&env, "10 minutes").await;
        assert_eq!(
            fresh.drain(&env, &env.bob, inside, 5).await,
            14,
            "全件一覧の前の変更が、一覧の後にもう一度届かない"
        );
        c.drain(&env, &env.bob, inside, 5).await;
        assert_eq!(c.items, truth(&env, &env.bob, inside).await);

        env.service
            .move_folder(a, top, Some(outside), None)
            .await
            .unwrap();
        env.service
            .update_folder(a, deep, Some("秘密の名前"), None, None)
            .await
            .unwrap();
        let page = c.step(&env, &env.bob, inside, 100).await.unwrap();
        assert_eq!(page.entries.len(), 14);
        for e in &page.entries {
            assert_eq!(e.change, FolderChangeKind::Removed);
            assert!(e.current.is_none());
        }
        let shown = format!("{page:?}");
        assert!(!shown.contains(&outside.to_string()) && !shown.contains("秘密の名前"));
        assert_eq!(
            c.drain(&env, &env.bob, inside, 100).await,
            0,
            "外での変更は届かない"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn losing_the_folder_is_the_same_not_found_as_a_missing_one() {
    run(|env| async move {
        let (inside, outside) = env.scope().await;
        let file = env.file(inside, "a").await;
        let mut c = Client::default();
        c.drain(&env, &env.bob, inside, 100).await;
        env.unshare(inside, &user("bob"), ShareRole::Viewer).await;
        env.file(inside, "b").await;
        let system = env
            .service
            .create_system_folder(&env.alice, None, "作業", None)
            .await
            .unwrap()
            .id;
        let kept = c.cursor.clone().unwrap();
        for (id, who) in [
            (inside, &env.bob),
            (outside, &env.bob),
            (Uuid::new_v4(), &env.bob),
            (file, &env.alice),
            (system, &env.alice),
        ] {
            for from in [
                ChangesFrom::Start,
                ChangesFrom::Position(&kept),
                ChangesFrom::Unreadable,
            ] {
                assert!(matches!(
                    env.service.folder_changes(who, id, from, 10, None).await,
                    Err(StorageError::NotFound)
                ));
            }
        }
        // 見えるフォルダで読めない位置は、やり直し。
        assert!(matches!(
            env.service
                .folder_changes(&env.alice, inside, ChangesFrom::Unreadable, 10, None)
                .await,
            Err(StorageError::ResyncRequired)
        ));
        // もう一度共有されたら、続きから今の状態に追いつく。
        env.share(inside, &user("bob"), ShareRole::Viewer).await;
        c.drain(&env, &env.bob, inside, 100).await;
        assert_eq!(c.items, truth(&env, &env.bob, inside).await);
    })
    .await;
}

/// 移動の DB の確定から新しい親のタプルが付くまでの間に読んでも、読み飛ばさずに後で届ける。
#[tokio::test(flavor = "multi_thread")]
async fn an_item_whose_permission_is_not_there_yet_is_held_back() {
    run(|env| async move {
        let (inside, _) = env.scope().await;
        Client::default().drain(&env, &env.bob, inside, 100).await;
        let file = env.file(inside, "a").await;
        let ns = env.alice.ns();
        let parent = authz::Subject::object(&ns.folder(&inside.to_string()));
        let obj = ns.file(&file.to_string());
        env.authz
            .delete_tuple(&parent, Relation::Parent, &obj)
            .await
            .unwrap();
        // 全件一覧の途中。
        let mut c = Client::default();
        let page = c.step(&env, &env.bob, inside, 100).await.unwrap();
        assert!(page.entries.is_empty() && page.has_more);
        env.authz
            .write_tuple(&parent, Relation::Parent, &obj)
            .await
            .unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert_eq!(c.items.len(), 1);
        // 続きの途中。
        env.service
            .rename_file(&env.alice, file, "b", None)
            .await
            .unwrap();
        env.authz
            .delete_tuple(&parent, Relation::Parent, &obj)
            .await
            .unwrap();
        let page = c.step(&env, &env.bob, inside, 100).await.unwrap();
        assert!(page.entries.is_empty() && page.has_more);
        env.authz
            .write_tuple(&parent, Relation::Parent, &obj)
            .await
            .unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert_eq!(c.items[&file].1, "b");
        // 長く付かないままなら、見えないものとして先へ進む。
        env.service
            .rename_file(&env.alice, file, "c", None)
            .await
            .unwrap();
        env.authz
            .delete_tuple(&parent, Relation::Parent, &obj)
            .await
            .unwrap();
        age(&env, "10 minutes").await;
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(c.items.is_empty());
    })
    .await;
}

/// 直接の共有で先に見えているものを移したとき、新しい親の権限が付く前に読んでも、付いた後の「編集できるか」が届く。
#[tokio::test(flavor = "multi_thread")]
async fn edit_rights_inherited_after_a_move_are_delivered() {
    run(|env| async move {
        let (inside, outside) = env.scope().await;
        env.share(inside, &user("bob"), ShareRole::Editor).await;
        let top = env.folder(Some(outside), "移す").await;
        let file = env.file(top, "a").await;
        env.share(top, &user("bob"), ShareRole::Viewer).await;
        let mut c = Client::default();
        c.drain(&env, &env.bob, inside, 100).await;
        // 移動の途中（DB は確定・親のタプルはまだ）を作る: 移した後でタプルを外し、読んでから、同じ移動でやり直す。
        let a = &env.alice;
        env.service
            .move_folder(a, top, Some(inside), None)
            .await
            .unwrap();
        let ns = a.ns();
        let parent = authz::Subject::object(&ns.folder(&inside.to_string()));
        let obj = ns.folder(&top.to_string());
        env.authz
            .delete_tuple(&parent, Relation::Parent, &obj)
            .await
            .unwrap();
        let page = c.step(&env, &env.bob, inside, 100).await.unwrap();
        assert!(page.entries.is_empty() && page.has_more, "付くまで待つ");
        // 長く付かなければ、今の権限で先へ進む。
        age(&env, "10 minutes").await;
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(!c.items[&file].5, "まだ継承していない");
        // 同じ移動のやり直しで付いたら、中も出し直す。
        env.service
            .move_folder(a, top, Some(inside), None)
            .await
            .unwrap();
        c.drain(&env, &env.bob, inside, 1).await;
        assert!(c.items[&file].5, "中のファイルにも届く");
        // 改名でも、失われた親のタプルは付け直される。直ったことが中のファイルにも届く。
        env.authz
            .delete_tuple(&parent, Relation::Parent, &obj)
            .await
            .unwrap();
        env.service.rename_file(a, file, "a2", None).await.unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(!c.items[&file].5, "タプルが欠けている間の権限");
        env.service
            .update_folder(a, top, Some("改名"), None, None)
            .await
            .unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(c.items[&file].5, "直った後の権限");
        // タプルが欠けていない改名では、中を出し直さない。
        env.service
            .update_folder(a, top, Some("改名2"), None, None)
            .await
            .unwrap();
        assert_eq!(c.drain(&env, &env.bob, inside, 100).await, 1);
        assert_eq!(c.items, truth(&env, &env.bob, inside).await);
    })
    .await;
}

/// 見えていなかったゴミ箱の中身は、移しても、完全に消しても、id も件数も届かない。
#[tokio::test(flavor = "multi_thread")]
async fn trash_the_reader_never_saw_is_not_disclosed() {
    run(|env| async move {
        let (inside, outside) = env.scope().await;
        let s = &env.service;
        let a = &env.alice;
        let old = env.file(inside, "前に消した").await;
        s.soft_delete_file(a, old, None).await.unwrap();
        let mut c = Client::default();
        assert_eq!(c.drain(&env, &env.bob, inside, 100).await, 0);
        let dir = env.folder(Some(outside), "移す").await;
        let trashed = env.file(dir, "中で消した").await;
        s.soft_delete_file(a, trashed, None).await.unwrap();
        s.move_folder(a, dir, Some(inside), None).await.unwrap();
        s.purge_node(a, old, None).await.unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert_eq!(c.items.keys().collect::<Vec<_>>(), [&dir]);
        assert_eq!(
            c.seen.iter().collect::<Vec<_>>(),
            [&dir],
            "ほかの id は届かない"
        );
        // 復元されたら届く。見えていたものは、ゴミ箱に入ってすぐ完全に消えても、無くなったことが届く。
        s.restore_file(a, trashed, None).await.unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(c.items.contains_key(&trashed));
        s.soft_delete_file(a, trashed, None).await.unwrap();
        s.purge_node(a, trashed, None).await.unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert_eq!(c.items, truth(&env, &env.bob, inside).await);
    })
    .await;
}

/// 記録の時刻を過去にずらす。
async fn age(env: &Env, by: &str) {
    sqlx::query(
        "UPDATE folder_change SET changed_at = changed_at - $2::interval WHERE tenant_id = $1",
    )
    .bind(&env.tenant)
    .bind(by)
    .execute(&env.pool)
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn sharing_with_others_is_not_disclosed_and_own_edit_rights_are() {
    run(|env| async move {
        let (inside, _) = env.scope().await;
        let sub = env.folder(Some(inside), "中").await;
        let file = env.file(sub, "a").await;
        let mut c = Client::default();
        c.drain(&env, &env.bob, inside, 100).await;
        env.share(sub, &user("carol"), ShareRole::Editor).await;
        env.share(
            sub,
            &ShareTarget::Role { id: "hr".into() },
            ShareRole::Editor,
        )
        .await;
        assert_eq!(c.drain(&env, &env.bob, inside, 100).await, 0);
        env.share(sub, &user("bob"), ShareRole::Editor).await;
        assert_eq!(
            c.drain(&env, &env.bob, inside, 100).await,
            2,
            "フォルダと中のファイル"
        );
        assert!(c.items[&file].5);
        env.unshare(sub, &user("bob"), ShareRole::Editor).await;
        assert_eq!(c.drain(&env, &env.bob, inside, 1).await, 2);
        assert!(!c.items[&file].5);
        // 広い編集のリンクの失効。タプルだけが消えて確定に失敗した後のやり直しでも、変化が届く。
        let level = GeneralAccessLevel::Organization;
        let s = &env.service;
        let open = s
            .create_share_link(
                &env.alice,
                sub,
                level,
                ShareRole::Editor,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(c.items[&file].5);
        let ns = env.alice.ns();
        env.authz
            .delete_tuple(
                &ns.organization_member(ORG),
                Relation::Editor,
                &ns.folder(&sub.to_string()),
            )
            .await
            .unwrap();
        s.revoke_share_link(&env.alice, open.link_id, None)
            .await
            .unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(!c.items[&file].5);
        // 解錠して付いた編集権限（パスワード付きの共有リンク）と、その取り消し。
        let link = s
            .create_share_link(
                &env.alice,
                file,
                level,
                ShareRole::Editor,
                None,
                Some("pw"),
                None,
                None,
            )
            .await
            .unwrap();
        s.redeem_share_link(&env.bob, &link.token, Some("pw"), None)
            .await
            .unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(c.items[&file].5);
        s.revoke_share_link_grant(&env.alice, link.link_id, "bob", None)
            .await
            .unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(!c.items[&file].5);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn system_areas_never_appear() {
    run(|env| async move {
        let (inside, outside) = env.scope().await;
        let mut c = Client::default();
        c.drain(&env, &env.bob, inside, 100).await;
        let s = &env.service;
        let a = &env.alice;
        let system = s
            .create_system_folder(a, Some(inside), "作業", None)
            .await
            .unwrap()
            .id;
        let hidden = env.file(system, "下書き").await;
        s.rename_file(a, hidden, "下書き2", None).await.unwrap();
        // 外のファイルを、範囲の中のシステム領域へ直接入れる。
        let moved = env.file(outside, "外から").await;
        s.move_file(a, moved, Some(system), None).await.unwrap();
        assert_eq!(
            c.drain(&env, &env.bob, inside, 100).await,
            0,
            "id も届かない"
        );
        // 見えていたものがシステム領域に入ったら無くなり、出たら現れる。
        let seen = env.file(inside, "見える").await;
        c.drain(&env, &env.bob, inside, 100).await;
        s.move_file(a, seen, Some(system), None).await.unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(c.items.is_empty());
        // フォルダごとシステム領域へ入ると、中のファイルも無くなる。
        let dir = env.folder(Some(inside), "丸ごと").await;
        env.file(dir, "中").await;
        c.drain(&env, &env.bob, inside, 100).await;
        assert_eq!(c.items.len(), 2);
        s.move_folder(a, dir, Some(system), None).await.unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert!(c.items.is_empty());
        s.move_file(a, seen, Some(inside), None).await.unwrap();
        s.move_file(a, hidden, Some(inside), None).await.unwrap();
        c.drain(&env, &env.bob, inside, 100).await;
        assert_eq!(c.items.len(), 2);
        assert_eq!(c.items, truth(&env, &env.bob, inside).await);
    })
    .await;
}

/// 監査には、何かを返した取得と拒否だけが残る。
#[tokio::test(flavor = "multi_thread")]
async fn only_reads_that_return_something_are_audited() {
    run(|env| async move {
        let (inside, _) = env.scope().await;
        env.file(inside, "a").await;
        let audited = || async {
            sqlx::query_as::<_, (String, Option<i64>)>(
                "SELECT decision, (metadata ->> 'returned')::int8 FROM audit_log \
                 WHERE tenant_id = $1 AND action = 'folder.changes.list' AND actor = 'bob' \
                 ORDER BY id",
            )
            .bind(&env.tenant)
            .fetch_all(&env.pool)
            .await
            .unwrap()
        };
        let allow = |n| ("allow".to_owned(), Some(n));
        let mut c = Client::default();
        c.drain(&env, &env.bob, inside, 100).await;
        for _ in 0..3 {
            assert_eq!(c.drain(&env, &env.bob, inside, 100).await, 0);
        }
        assert_eq!(audited().await, [allow(1)], "空の取得は残らない");
        env.file(inside, "b").await;
        env.file(inside, "c").await;
        c.drain(&env, &env.bob, inside, 100).await;
        assert_eq!(audited().await, [allow(1), allow(2)]);
        env.unshare(inside, &user("bob"), ShareRole::Viewer).await;
        let from = ChangesFrom::Position(c.cursor.as_deref().unwrap());
        assert!(env
            .service
            .folder_changes(&env.bob, inside, from, 100, None)
            .await
            .is_err());
        assert_eq!(
            audited().await,
            [allow(1), allow(2), ("deny".to_owned(), None)],
            "拒否は残る"
        );
    })
    .await;
}

/// 期限を過ぎた記録だけを消す。位置の期限切れは単体テストが見る。
#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_keeps_everything_a_valid_position_needs() {
    run(|env| async move {
        let (inside, _) = env.scope().await;
        env.file(inside, "読まれる前").await;
        let mut c = Client::default();
        c.drain(&env, &env.bob, inside, 100).await;
        env.file(inside, "a").await;
        let count = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM folder_change WHERE tenant_id = $1")
                .bind(&env.tenant)
                .fetch_one(&env.pool)
                .await
                .unwrap()
        };
        age(&env, "30 days").await;
        storage::folder_change_gc::sweep_folder_changes(&env.pool)
            .await
            .unwrap();
        assert_eq!(count().await, 1);
        age(&env, "2 days").await;
        storage::folder_change_gc::sweep_folder_changes(&env.pool)
            .await
            .unwrap();
        assert_eq!(count().await, 0);
        // 読まれているフォルダの登録は残り、続きから読める。読まれなくなった登録は消え、前の位置は取り直しになる。
        let unused = |days: i32| {
            let env = Arc::clone(&env);
            async move {
                sqlx::query(
                    "UPDATE folder_change_scope SET used_at = now() - make_interval(days => $2) \
                     WHERE tenant_id = $1",
                )
                .bind(&env.tenant)
                .bind(days)
                .execute(&env.pool)
                .await
                .unwrap();
                storage::folder_change_gc::sweep_folder_changes(&env.pool)
                    .await
                    .unwrap();
            }
        };
        unused(31).await;
        env.file(inside, "b").await;
        assert_eq!(c.drain(&env, &env.bob, inside, 100).await, 1);
        unused(33).await;
        env.file(inside, "記録されない").await;
        assert_eq!(count().await, 1, "登録の無いフォルダの分は書かない");
        for _ in 0..2 {
            let from = ChangesFrom::Position(c.cursor.as_deref().unwrap());
            assert!(matches!(
                env.service
                    .folder_changes(&env.bob, inside, from, 10, None)
                    .await,
                Err(StorageError::ResyncRequired)
            ));
            // ほかの人が読み始めて登録ができ直しても、前の位置は使えない。
            Client::default().drain(&env, &env.alice, inside, 100).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn calling_too_often_is_refused_per_person() {
    let Some(mut env) = setup().await else { return };
    env.service = env.service.with_folder_changes_per_minute(2);
    let folder = env.folder(None, "f").await;
    let call = |who: AuthContext| {
        let env = &env;
        async move {
            env.service
                .folder_changes(&who, folder, ChangesFrom::Start, 10, None)
                .await
        }
    };
    for _ in 0..2 {
        call(env.alice.clone()).await.unwrap();
    }
    assert!(matches!(
        call(env.alice.clone()).await,
        Err(StorageError::RateLimited)
    ));
    assert!(matches!(
        call(env.bob.clone()).await,
        Err(StorageError::NotFound)
    ));
    env.service
        .purge_tenant(&env.tenant, ORG, "provisioner:test")
        .await
        .unwrap();
    env.http.delete(&env.store_url).send().await.unwrap();
}

/// 1 万件のフォルダの計測（`FOLDER_CHANGES_BENCH=1` のときだけ）。
#[tokio::test(flavor = "multi_thread")]
async fn bench_ten_thousand_items() {
    if std::env::var("FOLDER_CHANGES_BENCH").is_err() {
        return;
    }
    run(|env| async move {
        let (inside, _) = env.scope().await;
        // 100 フォルダ × 100 ファイル。中身は 1 つの実体を共有し、行とタプルを直接入れる。
        let seed = env.file(inside, "seed").await;
        let ns = env.alice.ns();
        for d in 0..100 {
            let dir = env.folder(Some(inside), &format!("d{d}")).await;
            let ids: Vec<Uuid> = (0..99).map(|_| Uuid::new_v4()).collect();
            sqlx::query(
                "INSERT INTO node (id, org, tenant_id, kind, name, parent_id, blob_sha256, size_bytes, \
                                   content_type, created_by, updated_by) \
                 SELECT i, n.org, n.tenant_id, 'file', i::text, $2, n.blob_sha256, n.size_bytes, \
                        n.content_type, 'alice', 'alice' \
                 FROM unnest($1::uuid[]) i, node n WHERE n.id = $3",
            )
            .bind(&ids)
            .bind(dir)
            .bind(seed)
            .execute(&env.pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO node_closure (tenant_id, org, ancestor, descendant, depth) \
                 SELECT c.tenant_id, c.org, c.ancestor, i, c.depth + 1 \
                 FROM unnest($1::uuid[]) i, node_closure c WHERE c.descendant = $2 \
                 UNION ALL SELECT $3, $4, i, i, 0 FROM unnest($1::uuid[]) i",
            )
            .bind(&ids)
            .bind(dir)
            .bind(&env.tenant)
            .bind(ORG)
            .execute(&env.pool)
            .await
            .unwrap();
            let keys: Vec<serde_json::Value> = ids
                .iter()
                .map(|i| {
                    serde_json::json!({
                        "user": ns.folder(&dir.to_string()).as_str(),
                        "relation": "parent",
                        "object": ns.file(&i.to_string()).as_str(),
                    })
                })
                .collect();
            let r = env
                .http
                .post(format!("{}/write", env.store_url))
                .json(&serde_json::json!({ "writes": { "tuple_keys": keys } }))
                .send()
                .await
                .unwrap();
            assert!(r.status().is_success());
        }
        sqlx::query("ANALYZE node, node_closure, folder_change")
            .execute(&env.pool)
            .await
            .unwrap();
        for (label, who) in [("閲覧だけの人", &env.bob), ("持ち主", &env.alice)] {
            let mut c = Client::default();
            sqlx::query("SELECT 'LIST-BEGIN'").execute(&env.pool).await.unwrap();
            let t = Instant::now();
            let n = c.drain(&env, who, inside, 500).await;
            eprintln!("{label}: 全件一覧 {n} 件 {:?}", t.elapsed());
            // 一覧の間の SQL の数を、サーバーのログで数えるための目印。
            sqlx::query("SELECT 'LIST-END'").execute(&env.pool).await.unwrap();
            let mut times = Vec::new();
            for _ in 0..50 {
                let t = Instant::now();
                assert_eq!(c.drain(&env, who, inside, 500).await, 0);
                times.push(t.elapsed());
            }
            times.sort();
            eprintln!("{label}: 変更なしの続き 中央値 {:?} 最大 {:?}", times[25], times[49]);
            // サーバーのログ（log_statement=all）で 1 回分の文を数えるための目印。
            sqlx::query("SELECT 'BENCH-BEGIN'").execute(&env.pool).await.unwrap();
            c.drain(&env, who, inside, 500).await;
            sqlx::query("SELECT 'BENCH-END'").execute(&env.pool).await.unwrap();
        }
    })
    .await;
}

/// 書き込みの時間の計測（`FOLDER_CHANGES_BENCH=1` のときだけ）。記録のトリガーを止めた前と、動かした後を比べる。
/// 表のトリガーを止めるので、専用のデータベースで 1 本だけ走らせる。
#[tokio::test(flavor = "multi_thread")]
async fn bench_writes_with_and_without_recording() {
    if std::env::var("FOLDER_CHANGES_BENCH").is_err() {
        return;
    }
    run(|env| async move {
        let set = |on: bool| {
            let env = Arc::clone(&env);
            async move {
                let word = if on { "ENABLE" } else { "DISABLE" };
                for (table, trigger) in [
                    ("node", "folder_change_node_update"),
                    ("node_closure", "folder_change_closure_insert"),
                    ("node_closure", "folder_change_closure_delete"),
                ] {
                    sqlx::query(&format!("ALTER TABLE {table} {word} TRIGGER {trigger}"))
                        .execute(&env.pool)
                        .await
                        .unwrap();
                }
            }
        };
        // 深さ 5 のフォルダの中で測る。
        let (inside, outside) = env.scope().await;
        let mut home = inside;
        for i in 0..4 {
            home = env.folder(Some(home), &format!("d{i}")).await;
        }
        let s = &env.service;
        let a = &env.alice;
        let mut table: BTreeMap<(&str, usize), Vec<Duration>> = BTreeMap::new();
        // 前と後を交互に測る（暖機や表の大きさの偏りを、片方に寄せない）。
        // 0 = 記録なし、1 = 誰も差分を読んでいない、2 = 祖先のフォルダ 1 つの差分が読まれている。
        for round in 0..9 {
            let on = round % 3;
            set(on > 0).await;
            sqlx::query("DELETE FROM folder_change_scope WHERE tenant_id = $1")
                .bind(&env.tenant)
                .execute(&env.pool)
                .await
                .unwrap();
            if on == 2 {
                // 直接入れたフォルダには権限のタプルが無く、読むと待ち続けるので、登録だけを入れる。
                sqlx::query(
                    "INSERT INTO folder_change_scope (tenant_id, org, folder_id, ready) \
                     VALUES ($1, $2, $3, true)",
                )
                .bind(&env.tenant)
                .bind(ORG)
                .bind(inside)
                .execute(&env.pool)
                .await
                .unwrap();
            }
            let mut note = |what, t: Instant| table.entry((what, on)).or_default().push(t.elapsed());
            let big = env.folder(Some(home), &format!("big{round}")).await;
            for i in 0..40 {
                let t = Instant::now();
                let f = env.file(big, &format!("f{round}-{i}")).await;
                note("1 作成", t);
                let t = Instant::now();
                s.update_file_content_internal(a, f, format!("{round}/{i}").as_bytes(), "text/plain", None)
                    .await
                    .unwrap();
                note("2 内容の更新", t);
                let t = Instant::now();
                s.rename_file(a, f, &format!("g{round}-{i}"), None).await.unwrap();
                note("3 改名", t);
            }
            sqlx::query(
                "WITH new AS ( \
                   INSERT INTO node (org, tenant_id, kind, name, parent_id, created_by, updated_by) \
                   SELECT $3, $2, 'folder', 'x' || i, $1, 'alice', 'alice' FROM generate_series(1, 1000) i \
                   RETURNING id) \
                 INSERT INTO node_closure (tenant_id, org, ancestor, descendant, depth) \
                 SELECT $2, $3, c.ancestor, new.id, c.depth + 1 FROM new, node_closure c WHERE c.descendant = $1 \
                 UNION ALL SELECT $2, $3, id, id, 0 FROM new",
            )
            .bind(big)
            .bind(&env.tenant)
            .bind(ORG)
            .execute(&env.pool)
            .await
            .unwrap();
            for _ in 0..3 {
                for to in [outside, home] {
                    let t = Instant::now();
                    s.move_folder(a, big, Some(to), None).await.unwrap();
                    note("4 1,040 件のフォルダの移動", t);
                }
                let t = Instant::now();
                s.soft_delete_folder(a, big, None).await.unwrap();
                note("5 1,040 件のフォルダの削除", t);
                s.restore_folder(a, big, None).await.unwrap();
            }
        }
        set(true).await;
        for ((what, on), mut times) in table {
            times.sort();
            let word = ["記録なし", "読まれていない", "読まれている"][on];
            eprintln!("{what} {word}: 中央値 {:?} p95 {:?}", times[times.len() / 2], times[times.len() * 95 / 100]);
        }
    })
    .await;
}
