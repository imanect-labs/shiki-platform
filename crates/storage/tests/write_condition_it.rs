//! 削除・移動・改名に付ける条件（`base_version`・中が空のときだけ）の結合テスト。実 Postgres・RustFS・OpenFGA が必要。
//!
//! `STORAGE_TEST_DATABASE_URL` と `OPENFGA_TEST_URL` が設定されている時のみ実行する（未設定ならスキップ・
//! `SHIKI_REQUIRE_IT=1` なら失敗）。
//!
//! - 条件が合わなければ、node・closure・監査・outbox・OpenFGA のタプルのどれも変わらない。
//! - 確かめた後に入った内容の更新・作成・復元を、条件付きの削除が巻き込まない。並行の順は advisory lock を別の
//!   接続で握って片方を止めて作り、止まった点は `pg_locks`・`pg_blocking_pids` で確かめる（時間に頼らない）。
//! - 権限の無い人には、条件の合否に依らず今までどおり Forbidden / NotFound を返す。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::pedantic,
    clippy::cognitive_complexity
)]

use std::sync::Arc;
use std::time::Duration;

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Consistency, FgaObject, Principal, Relation};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::content_address::sha256_hex;
use storage::service::FolderDeleteCondition;
use storage::{
    object_store::S3Config, Node, ObjectStore, S3ObjectStore, ShareRole, ShareTarget, StorageError,
    StorageService,
};
use uuid::Uuid;

const TENANT: &str = "default";

struct Ctx {
    service: Arc<StorageService>,
    pool: PgPool,
    authz: Arc<dyn AuthzClient>,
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
        .max_connections(10)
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
            store_name: format!("shiki-write-condition-it-{}", Uuid::new_v4().simple()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA へ接続できること");
    let authz: Arc<dyn AuthzClient> = Arc::new(fga);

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

    let service = Arc::new(StorageService::new(
        pool.clone(),
        store,
        authz.clone(),
        Duration::from_secs(300),
        Duration::from_secs(900),
        5 * 1024 * 1024 * 1024,
    ));
    Some(Ctx {
        service,
        pool,
        authz,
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

/// 書いたタプルが check に見えるまで待つ。
async fn wait_check(c: &Ctx, ctx: &AuthContext, relation: Relation, obj: &FgaObject) {
    for _ in 0..200 {
        if c.authz
            .check(&ctx.subject(), relation, obj, Consistency::MinimizeLatency)
            .await
            .expect("check")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("seed したタプルが見えませんでした");
}

/// org のメンバーを seed する（ルートへの作成の認可は member@org）。
async fn new_member(c: &Ctx) -> AuthContext {
    let org = format!("wcorg{}", Uuid::new_v4().simple());
    let ctx = make_ctx(&org, &format!("wcuser{}", Uuid::new_v4().simple()));
    let org_obj = ctx.ns().organization(&org);
    c.authz
        .write_tuple(&ctx.subject(), Relation::Member, &org_obj)
        .await
        .expect("member tuple seed");
    wait_check(c, &ctx, Relation::Member, &org_obj).await;
    ctx
}

/// フォルダを作り、その editor が check に見えるまで待つ。
async fn new_folder(c: &Ctx, ctx: &AuthContext, parent: Option<Uuid>, name: &str) -> Uuid {
    let folder = c
        .service
        .create_folder(ctx, parent, name, None)
        .await
        .expect("フォルダ");
    wait_check(
        c,
        ctx,
        Relation::Editor,
        &ctx.ns().folder(&folder.id.to_string()),
    )
    .await;
    folder.id
}

/// advisory lock を別の接続で握る（`input` は `hashtextextended('<prefix>' || input, 0)` の入力）。
async fn hold_advisory(
    pool: &PgPool,
    prefix: &str,
    input: &str,
) -> (sqlx::Transaction<'static, sqlx::Postgres>, i64) {
    let key: i64 = sqlx::query_scalar("SELECT hashtextextended($1::text || $2::text, 0)")
        .bind(prefix)
        .bind(input)
        .fetch_one(pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(key)
        .execute(&mut *tx)
        .await
        .unwrap();
    (tx, key)
}

/// 指定キーの advisory lock を待っている接続が現れるまで待ち、その pid を返す。
///
/// `classid = key >> 32` / `objid = key & 0xFFFFFFFF` / `objsubid = 1` は `pg_advisory_xact_lock(bigint)` の
/// `pg_locks` 表現（storage_it の await_advisory_wait と同じ）。キーで絞るので他のテストと並んでも取り違えない。
async fn await_advisory_waiter(pool: &PgPool, key: i64) -> i32 {
    for _ in 0..600 {
        let pid: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_locks \
             WHERE locktype = 'advisory' AND NOT granted AND objsubid = 1 \
               AND classid = (($1::bigint >> 32) & 4294967295)::oid \
               AND objid = ($1::bigint & 4294967295)::oid \
             LIMIT 1",
        )
        .bind(key)
        .fetch_optional(pool)
        .await
        .expect("pg_locks");
        if let Some(pid) = pid {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("advisory lock を待つ接続が現れませんでした");
}

/// `holder_pid` の接続を待っている接続が現れるまで待つ（行ロックで止まった点を確かめる）。
async fn await_blocked_by(pool: &PgPool, holder_pid: i32) {
    for _ in 0..600 {
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder_pid)
        .fetch_one(pool)
        .await
        .expect("pg_blocking_pids");
        if blocked {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("行ロックを待つ接続が現れませんでした（作成と論理削除が待ち合っていない）");
}

async fn is_deleted(c: &Ctx, ctx: &AuthContext, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM node WHERE id = $1 AND tenant_id = $2")
        .bind(id)
        .bind(ctx.tenant_id())
        .fetch_one(&c.pool)
        .await
        .expect("ノードを引く")
}

/// `parent` にファイルを作り、その editor が check に見えるまで待つ。
async fn new_file(c: &Ctx, ctx: &AuthContext, parent: Option<Uuid>, name: &str) -> Node {
    let bytes = format!("write-condition {}", Uuid::new_v4()).into_bytes();
    let file = c
        .service
        .write_file_internal(ctx, parent, name, &bytes, "text/plain", None)
        .await
        .expect("ファイル");
    wait_check(
        c,
        ctx,
        Relation::Editor,
        &ctx.ns().file(&file.id.to_string()),
    )
    .await;
    file
}

/// org の node・closure・監査・outbox の全行と、`objects` の OpenFGA のタプル（比べるための写し）。
async fn snapshot(c: &Ctx, ctx: &AuthContext, objects: &[FgaObject]) -> Vec<String> {
    let mut out = Vec::new();
    for sql in [
        "SELECT coalesce(string_agg(to_jsonb(t)::text, E'\\n' ORDER BY to_jsonb(t)::text), '') \
         FROM node t WHERE t.tenant_id = $1 AND t.org = $2",
        "SELECT coalesce(string_agg(to_jsonb(t)::text, E'\\n' ORDER BY to_jsonb(t)::text), '') \
         FROM node_closure t WHERE t.tenant_id = $1 AND t.org = $2",
        "SELECT coalesce(string_agg(to_jsonb(t)::text, E'\\n' ORDER BY to_jsonb(t)::text), '') \
         FROM audit_log t WHERE t.tenant_id = $1 AND t.org = $2",
        "SELECT coalesce(string_agg(to_jsonb(t)::text, E'\\n' ORDER BY to_jsonb(t)::text), '') \
         FROM storage_event_outbox t WHERE t.tenant_id = $1 AND t.org = $2",
    ] {
        let rows: String = sqlx::query_scalar(sql)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .fetch_one(&c.pool)
            .await
            .expect("写し");
        assert!(!rows.is_empty(), "写しが空では何も比べていない: {sql}");
        out.push(rows);
    }
    for o in objects {
        let mut tuples: Vec<String> = c
            .authz
            .read_tuples(o, None)
            .await
            .expect("タプル")
            .iter()
            .map(|t| format!("{t:?}"))
            .collect();
        tuples.sort();
        assert!(!tuples.is_empty(), "タプルの写しが空");
        out.push(tuples.join("\n"));
    }
    out
}

fn is_version_conflict<T>(r: &Result<T, StorageError>, want: i64) -> bool {
    matches!(r, Err(StorageError::VersionConflict { current }) if *current == want)
}

fn if_version(v: i64) -> FolderDeleteCondition {
    FolderDeleteCondition {
        base_version: Some(v),
        only_if_empty: false,
    }
}

const IF_EMPTY: FolderDeleteCondition = FolderDeleteCondition {
    base_version: None,
    only_if_empty: true,
};

/// 古い版を付けた削除・移動・改名・両方いっしょは、ファイルもフォルダも VersionConflict で、何も変わらない。
#[tokio::test]
async fn stale_base_version_changes_nothing() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c).await;
    let from = new_folder(&c, &ctx, None, "from").await;
    let to = new_folder(&c, &ctx, None, "to").await;
    let file = new_file(&c, &ctx, Some(from), "a.txt").await;
    let dir = new_folder(&c, &ctx, Some(from), "d").await;
    new_file(&c, &ctx, Some(dir), "child.txt").await;
    // 見ていた版（1）の後に、ほかの操作で版が 2 に上がった。
    let s = &c.service;
    let file2 = s.rename_file(&ctx, file.id, "b.txt", None).await.unwrap();
    let dir2 = s
        .update_folder(&ctx, dir, Some("d2"), None, None)
        .await
        .unwrap();
    let (old_f, old_d) = (Some(file2.version - 1), Some(dir2.version - 1));

    let objects = [
        ctx.ns().file(&file.id.to_string()),
        ctx.ns().folder(&dir.to_string()),
    ];
    let before = snapshot(&c, &ctx, &objects).await;
    for (name, parent) in [
        (Some("c.txt"), None),
        (None, Some(Some(to))),
        (None, Some(None)),
        (Some("c.txt"), Some(Some(to))),
    ] {
        let r = s
            .update_file_with_base(&ctx, file.id, name, parent, old_f, None)
            .await;
        assert!(is_version_conflict(&r, file2.version), "ファイル: {r:?}");
        let r = s
            .update_folder_with_base(&ctx, dir, name, parent, old_d, None)
            .await;
        assert!(is_version_conflict(&r, dir2.version), "フォルダ: {r:?}");
    }
    let r = s
        .soft_delete_file_with_base(&ctx, file.id, old_f, None)
        .await;
    assert!(is_version_conflict(&r, file2.version), "{r:?}");
    let r = s
        .soft_delete_folder_if(&ctx, dir, if_version(dir2.version - 1), None)
        .await;
    assert!(is_version_conflict(&r, dir2.version), "{r:?}");
    // まだ無い先の版でも同じ（「以上」ではなく「等しい」で比べる）。
    let r = s
        .soft_delete_file_with_base(&ctx, file.id, Some(file2.version + 1), None)
        .await;
    assert!(is_version_conflict(&r, file2.version), "{r:?}");
    assert_eq!(before, snapshot(&c, &ctx, &objects).await, "何も変わらない");
}

/// 今の版なら通る。改名と移動をいっしょにしても比べるのは 1 回で、版は 1 だけ上がる。
#[tokio::test]
async fn current_base_version_succeeds() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c).await;
    let to = new_folder(&c, &ctx, None, "to").await;
    let file = new_file(&c, &ctx, None, "a.txt").await;
    let dir = new_folder(&c, &ctx, None, "d").await;
    let child = new_file(&c, &ctx, Some(dir), "child.txt").await;
    let s = &c.service;

    let moved = s
        .update_file_with_base(
            &ctx,
            file.id,
            Some("b.txt"),
            Some(Some(to)),
            Some(file.version),
            None,
        )
        .await
        .expect("改名と移動");
    assert_eq!(
        (moved.version, moved.name.as_str(), moved.parent_id),
        (file.version + 1, "b.txt", Some(to))
    );
    s.soft_delete_file_with_base(&ctx, file.id, Some(moved.version), None)
        .await
        .expect("今の版の削除");
    assert!(is_deleted(&c, &ctx, file.id).await);

    let renamed = s
        .update_folder_with_base(&ctx, dir, Some("d2"), None, Some(1), None)
        .await
        .expect("フォルダの改名");
    s.soft_delete_folder_if(&ctx, dir, if_version(renamed.version), None)
        .await
        .expect("今の版のフォルダの削除");
    assert!(is_deleted(&c, &ctx, dir).await);
    assert!(is_deleted(&c, &ctx, child.id).await, "配下も一緒に入る");
}

/// 「中が空のときだけ」: 孫だけが生きていても空でない。ゴミ箱に入っているものだけなら空として扱い、先に入って
/// いたものには触らない。版の条件と一緒なら版を先に比べる。
#[tokio::test]
async fn only_if_empty_counts_live_descendants() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c).await;
    let dir = new_folder(&c, &ctx, None, "d").await;
    let sub = new_folder(&c, &ctx, Some(dir), "sub").await;
    let file = new_file(&c, &ctx, Some(sub), "a.txt").await;
    let s = &c.service;
    let objects = [ctx.ns().folder(&dir.to_string())];

    let before = snapshot(&c, &ctx, &objects).await;
    let r = s.soft_delete_folder_if(&ctx, dir, IF_EMPTY, None).await;
    assert!(matches!(r, Err(StorageError::FolderNotEmpty)), "{r:?}");
    let both = FolderDeleteCondition {
        base_version: Some(99),
        only_if_empty: true,
    };
    let r = s.soft_delete_folder_if(&ctx, dir, both, None).await;
    assert!(is_version_conflict(&r, 1), "版を先に比べる: {r:?}");
    assert_eq!(before, snapshot(&c, &ctx, &objects).await, "何も変わらない");

    s.soft_delete_file(&ctx, file.id, None).await.unwrap();
    s.soft_delete_folder_if(&ctx, sub, IF_EMPTY, None)
        .await
        .expect("中はゴミ箱のものだけ");
    let version = |id: Uuid| {
        sqlx::query_scalar::<_, i64>("SELECT version FROM node WHERE id = $1 AND tenant_id = $2")
            .bind(id)
            .bind(TENANT)
            .fetch_one(&c.pool)
    };
    let trashed = version(file.id).await.unwrap();
    s.soft_delete_folder_if(&ctx, dir, IF_EMPTY, None)
        .await
        .expect("中はゴミ箱のものだけ");
    assert!(is_deleted(&c, &ctx, dir).await);
    assert_eq!(version(file.id).await.unwrap(), trashed);
    let r = s.soft_delete_folder_if(&ctx, dir, IF_EMPTY, None).await;
    assert!(matches!(r, Err(StorageError::NotFound)), "削除済み: {r:?}");
}

/// 内容の更新が行を押さえている間に、見ていた版を付けて削除を始めると、更新の commit を待って VersionConflict に
/// なり、更新した内容はゴミ箱へ入らない。
#[tokio::test]
async fn conditional_delete_waits_for_content_update_and_conflicts() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c).await;
    let file = new_file(&c, &ctx, None, "a.txt").await;
    let bytes = format!("newer {}", Uuid::new_v4()).into_bytes();
    let sha = sha256_hex(&bytes);
    // 更新は行を押さえた後に blob のロックを取りに行くので、そこで止める。
    let (holder, key) = hold_advisory(
        &c.pool,
        "blob:",
        &format!("{}|{}|{sha}", ctx.tenant_id(), ctx.org()),
    )
    .await;
    let update = {
        let (svc, ctx) = (c.service.clone(), ctx.clone());
        tokio::spawn(async move {
            svc.update_file_content_internal(&ctx, file.id, &bytes, "text/plain", None)
                .await
        })
    };
    let updater_pid = await_advisory_waiter(&c.pool, key).await;
    let delete = {
        let (svc, ctx) = (c.service.clone(), ctx.clone());
        tokio::spawn(async move {
            svc.soft_delete_file_with_base(&ctx, file.id, Some(file.version), None)
                .await
        })
    };
    await_blocked_by(&c.pool, updater_pid).await;
    holder.rollback().await.unwrap();
    let updated = update.await.unwrap().expect("内容の更新");
    let r = delete.await.unwrap();
    assert!(is_version_conflict(&r, updated.version), "{r:?}");
    assert!(!is_deleted(&c, &ctx, file.id).await, "更新した内容は残る");
}

/// 改名が行を押さえている間に、見ていた版を付けて始めたフォルダの削除・移動・改名と、ファイルの移動も、改名の
/// commit を待ってから比べて VersionConflict になる（押さえる前に読んだ版だけで通さない）。
#[tokio::test]
async fn conditional_writes_compare_after_waiting_for_the_lock() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c).await;
    let to = new_folder(&c, &ctx, None, "to").await;
    for case in ["delete", "move", "rename", "move-file"] {
        let is_file = case == "move-file";
        let id = if is_file {
            new_file(&c, &ctx, None, "f.txt").await.id
        } else {
            new_folder(&c, &ctx, None, case).await
        };
        // 改名は、行を押さえて書いた後に監査のチェーンのロックを取りに行く。
        let (chain, key) = hold_advisory(
            &c.pool,
            "audit_chain:",
            &format!("{}|{}", ctx.tenant_id(), ctx.org()),
        )
        .await;
        let first = {
            let (svc, ctx) = (c.service.clone(), ctx.clone());
            tokio::spawn(async move {
                if is_file {
                    svc.rename_file(&ctx, id, "g.txt", None).await
                } else {
                    svc.update_folder(&ctx, id, Some(&format!("{case}-2")), None, None)
                        .await
                }
            })
        };
        let pid = await_advisory_waiter(&c.pool, key).await;
        let second = {
            let (svc, ctx) = (c.service.clone(), ctx.clone());
            tokio::spawn(async move {
                match case {
                    "delete" => {
                        svc.soft_delete_folder_if(&ctx, id, if_version(1), None)
                            .await
                    }
                    "move" => svc
                        .update_folder_with_base(&ctx, id, None, Some(Some(to)), Some(1), None)
                        .await
                        .map(drop),
                    "rename" => svc
                        .update_folder_with_base(&ctx, id, Some("late"), None, Some(1), None)
                        .await
                        .map(drop),
                    _ => svc
                        .update_file_with_base(&ctx, id, None, Some(Some(to)), Some(1), None)
                        .await
                        .map(drop),
                }
            })
        };
        await_blocked_by(&c.pool, pid).await;
        chain.rollback().await.unwrap();
        first.await.unwrap().expect("改名");
        let r = second.await.unwrap();
        assert!(is_version_conflict(&r, 2), "{case}: {r:?}");
        assert!(!is_deleted(&c, &ctx, id).await, "{case}");
    }
}

/// 止める点を決めずに同時に走らせても、どちらか一方だけが通る（両方通ると、更新がゴミ箱に入ったことになる）。
#[tokio::test]
async fn content_update_and_conditional_delete_never_both_succeed() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c).await;
    for i in 0..12 {
        let file = new_file(&c, &ctx, None, &format!("r{i}.txt")).await;
        let bytes = format!("racing {}", Uuid::new_v4()).into_bytes();
        let (update, delete) = tokio::join!(
            c.service
                .update_file_content_internal(&ctx, file.id, &bytes, "text/plain", None),
            c.service
                .soft_delete_file_with_base(&ctx, file.id, Some(file.version), None),
        );
        match (&update, &delete) {
            (Ok(n), r) => assert!(is_version_conflict(r, n.version), "{r:?}"),
            (Err(StorageError::NotFound), Ok(())) => {}
            other => panic!("想定外の組: {other:?}"),
        }
        assert_eq!(is_deleted(&c, &ctx, file.id).await, delete.is_ok());
    }
}

/// 空だと確かめた後に人がファイルを入れた: 作成がフォルダを押さえている間に始めた「中が空のときだけ」の削除は、
/// 作成の commit を待って FolderNotEmpty になる。
#[tokio::test]
async fn only_if_empty_waits_for_create_and_conflicts() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c).await;
    let dir = new_folder(&c, &ctx, None, "d").await;
    let bytes = format!("late {}", Uuid::new_v4()).into_bytes();
    let sha = sha256_hex(&bytes);
    let (holder, key) = hold_advisory(
        &c.pool,
        "blob:",
        &format!("{}|{}|{sha}", ctx.tenant_id(), ctx.org()),
    )
    .await;
    let create = {
        let (svc, ctx) = (c.service.clone(), ctx.clone());
        tokio::spawn(async move {
            svc.write_file_internal(&ctx, Some(dir), "late.txt", &bytes, "text/plain", None)
                .await
        })
    };
    let creator_pid = await_advisory_waiter(&c.pool, key).await;
    let delete = {
        let (svc, ctx) = (c.service.clone(), ctx.clone());
        tokio::spawn(async move { svc.soft_delete_folder_if(&ctx, dir, IF_EMPTY, None).await })
    };
    await_blocked_by(&c.pool, creator_pid).await;
    holder.rollback().await.unwrap();
    let file = create.await.unwrap().expect("作成");
    let r = delete.await.unwrap();
    assert!(matches!(r, Err(StorageError::FolderNotEmpty)), "{r:?}");
    assert!(!is_deleted(&c, &ctx, dir).await);
    assert!(!is_deleted(&c, &ctx, file.id).await);
}

/// ゴミ箱からの復元・ほかのフォルダからの移動が先にフォルダを押さえていても、同じく FolderNotEmpty になる。
#[tokio::test]
async fn only_if_empty_waits_for_restore_and_move_in() {
    let Some(c) = setup().await else { return };
    let ctx = new_member(&c).await;
    for restore in [true, false] {
        let dir = new_folder(&c, &ctx, None, &format!("d-{restore}")).await;
        let parent = if restore { Some(dir) } else { None };
        let file = new_file(&c, &ctx, parent, &format!("{restore}.txt")).await;
        if restore {
            c.service
                .soft_delete_file(&ctx, file.id, None)
                .await
                .unwrap();
        }
        // 復元も移動も、祖先を押さえて書いた後に監査のチェーンのロックを取りに行く。
        let (chain, key) = hold_advisory(
            &c.pool,
            "audit_chain:",
            &format!("{}|{}", ctx.tenant_id(), ctx.org()),
        )
        .await;
        let enter = {
            let (svc, ctx) = (c.service.clone(), ctx.clone());
            tokio::spawn(async move {
                if restore {
                    svc.restore_file(&ctx, file.id, None).await
                } else {
                    svc.move_file(&ctx, file.id, Some(dir), None).await
                }
            })
        };
        let pid = await_advisory_waiter(&c.pool, key).await;
        let delete = {
            let (svc, ctx) = (c.service.clone(), ctx.clone());
            tokio::spawn(async move { svc.soft_delete_folder_if(&ctx, dir, IF_EMPTY, None).await })
        };
        await_blocked_by(&c.pool, pid).await;
        chain.rollback().await.unwrap();
        enter.await.unwrap().expect("復元・移動");
        let r = delete.await.unwrap();
        assert!(
            matches!(r, Err(StorageError::FolderNotEmpty)),
            "restore={restore}: {r:?}"
        );
    }
}

/// 閲覧だけの人・見えない人は Forbidden、別のテナント・別の組織の人は NotFound。版が合っていても違っていても、
/// 中が空でもそうでなくても、同じ答えになる。
#[tokio::test]
async fn conditions_do_not_leak_to_unauthorized_callers() {
    let Some(c) = setup().await else { return };
    let owner = new_member(&c).await;
    let dir = new_folder(&c, &owner, None, "d").await;
    let file = new_file(&c, &owner, Some(dir), "a.txt").await;
    let viewer = make_ctx(owner.org(), &format!("wcview{}", Uuid::new_v4().simple()));
    let stranger = make_ctx(owner.org(), &format!("wcnone{}", Uuid::new_v4().simple()));
    shiki_testenv::directory::add_user(
        &c.pool,
        owner.tenant_id(),
        owner.org(),
        &viewer.principal().id,
    )
    .await;
    c.service
        .share_node(
            &owner,
            dir,
            &ShareTarget::User {
                id: viewer.principal().id.clone(),
            },
            ShareRole::Viewer,
            None,
        )
        .await
        .expect("閲覧の共有");
    wait_check(
        &c,
        &viewer,
        Relation::Viewer,
        &owner.ns().file(&file.id.to_string()),
    )
    .await;
    let other_tenant = AuthContext::new(
        owner.principal().clone(),
        owner.org().into(),
        authz::TenantId::parse("wcothertenant").unwrap(),
    );
    let other_org = make_ctx("wcotherorg", &owner.principal().id);

    let s = &c.service;
    for (who, ctx, hidden) in [
        ("閲覧だけ", &viewer, false),
        ("見えない", &stranger, false),
        ("別テナント", &other_tenant, true),
        ("別組織", &other_org, true),
    ] {
        for base in [None, Some(1), Some(99)] {
            let results = [
                s.soft_delete_file_with_base(ctx, file.id, base, None).await,
                s.update_file_with_base(ctx, file.id, Some("x.txt"), None, base, None)
                    .await
                    .map(drop),
                s.update_folder_with_base(ctx, dir, Some("x"), None, base, None)
                    .await
                    .map(drop),
                s.soft_delete_folder_if(
                    ctx,
                    dir,
                    FolderDeleteCondition {
                        base_version: base,
                        only_if_empty: true,
                    },
                    None,
                )
                .await,
            ];
            for r in results {
                let ok = if hidden {
                    matches!(r, Err(StorageError::NotFound))
                } else {
                    matches!(r, Err(StorageError::Forbidden))
                };
                assert!(ok, "{who} base={base:?}: {r:?}");
            }
        }
    }
    // 移動先の権限が無いときも、版より先に Forbidden。
    let foreign = make_ctx(
        owner.org(),
        &format!("wcforeign{}", Uuid::new_v4().simple()),
    );
    let org_obj = foreign.ns().organization(foreign.org());
    c.authz
        .write_tuple(&foreign.subject(), Relation::Member, &org_obj)
        .await
        .unwrap();
    wait_check(&c, &foreign, Relation::Member, &org_obj).await;
    let theirs = new_folder(&c, &foreign, None, "theirs").await;
    let r = s
        .update_file_with_base(&owner, file.id, None, Some(Some(theirs)), Some(99), None)
        .await;
    assert!(matches!(r, Err(StorageError::Forbidden)), "{r:?}");
    assert!(!is_deleted(&c, &owner, dir).await);
    assert!(!is_deleted(&c, &owner, file.id).await);
}
