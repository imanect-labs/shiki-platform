//! permission-aware 検索の adversarial 結合テスト（Task 2.7 受入条件）。
//!
//! 実 Postgres ＋ **実 OpenFGA** が必要（`STORAGE_TEST_DATABASE_URL` と
//! `OPENFGA_TEST_URL` が揃った時のみ実行・未設定なら skip）。
//! インジェストは実パイプライン（relay→jobq→consumer→実 Tantivy）で行い、
//! 検索は SearchService の実経路（可読集合→ハイブリッド→post-filter→rerank→監査）を通す。
//!
//! 検証（受入条件）:
//! - 共有付与 → **5 秒以内**に検索へ出る（grant SLA・PIT-3）
//! - 共有解除 → **直後**の検索から消える（HigherConsistency・PIT-11）
//! - pre-filter タグを故意に汚染しても post-filter が混入を止める（二重防御）
//! - ロール（role#member→folder viewer）経由の可読性が pre-filter に反映される
//! - 別テナントには絶対に混入しない
//! - 引用 chunk と認可判定が監査ログに残る（trace_id 付き）

// テストコード: pedantic/安全系 lint は本番コードのみ厳格化する方針のため許容する。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::pedantic,
    clippy::cognitive_complexity
)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Consistency, Relation, Subject};
use common::{
    test_ctx, test_ctx_org, FakeEmbedder, FakeObjectStore, FakeReranker, FakeVectorStore,
    FAKE_TEXT, FAKE_TEXT_SHA256,
};
use rag::pipeline::{consumer, relay, PipelineDeps};
use rag::types::{BlockType, ParsedBlock, ParsedDocument};
use rag::{
    DocumentParser, ParseRequest, QueryHashKey, RagConfig, RagError, SearchMode, SearchService,
    TantivyFulltext,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::audit::AuditRecorder;
use storage::event::{emit_on, WriteEvent};
use storage::{IndexerStorage, WriteOp};
use uuid::Uuid;

/// 監査の検索語ハッシュの鍵（固定）。期待値を同じ鍵で計算して突き合わせる。
fn test_query_hash_key() -> QueryHashKey {
    QueryHashKey::try_from("0123456789abcdef0123456789abcdef".to_owned()).unwrap()
}

/// ファイル名から決定的な本文を返すパーサ（検索語「売上」を必ず含む）。
struct ContentParser;

#[async_trait]
impl DocumentParser for ContentParser {
    async fn parse(
        &self,
        _ctx: &AuthContext,
        req: ParseRequest<'_>,
    ) -> Result<ParsedDocument, RagError> {
        Ok(ParsedDocument {
            blocks: vec![ParsedBlock {
                block_type: BlockType::Paragraph,
                level: None,
                text: format!("「{}」の四半期売上の報告です。", req.file_name),
                page: Some(1),
                prov: Vec::new(),
                list_marker: None,
            }],
            used_ocr: false,
            quality: None,
        })
    }
}

struct Env {
    pool: PgPool,
    deps: Arc<PipelineDeps>,
    search: SearchService,
    authz: Arc<dyn AuthzClient>,
    alice: AuthContext,
    bob: AuthContext,
    _tmp: tempfile::TempDir,
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

fn serial_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn setup() -> Option<Env> {
    let serial = serial_lock().lock().await;
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let Ok(fga_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    // 他バイナリの残骸と混ざらないよう outbox/queue を掃除（テナントはテストごとに一意）。
    sqlx::query("update storage_event_outbox set processed_at = now() where processed_at is null")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("delete from job_queue where queue = 'rag_ingest'")
        .execute(&pool)
        .await
        .unwrap();

    let http = reqwest::Client::new();
    let fga = OpenFgaClient::connect(
        http,
        &OpenFgaConfig {
            base_url: fga_url,
            store_name: format!("shiki-rag-it-{}", Uuid::new_v4()),
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA へ接続できること");
    let authz: Arc<dyn AuthzClient> = Arc::new(fga);

    let tmp = tempfile::tempdir().unwrap();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let config = RagConfig {
        enabled: true,
        consumer_concurrency: 2,
        query_hash_key: Some(test_query_hash_key()),
        ..RagConfig::default()
    };
    let vector = Arc::new(FakeVectorStore::default());
    let fulltext = Arc::new(TantivyFulltext::new(tmp.path()));
    let deps = Arc::new(PipelineDeps {
        pool: pool.clone(),
        config: config.clone(),
        parser: Arc::new(ContentParser),
        embedder: Arc::new(FakeEmbedder),
        vector: Arc::clone(&vector) as _,
        fulltext: Arc::clone(&fulltext) as _,
        indexer_storage: Arc::new(IndexerStorage::new(pool.clone(), Arc::new(FakeObjectStore))),
    });
    let search = SearchService::new(
        pool.clone(),
        config,
        Arc::new(FakeEmbedder),
        Arc::new(FakeReranker),
        vector,
        fulltext,
        Arc::clone(&authz),
        AuditRecorder::new(pool.clone()),
    );
    Some(Env {
        pool,
        deps,
        search,
        authz,
        alice: test_ctx(&tenant, "alice"),
        bob: test_ctx(&tenant, "bob"),
        _tmp: tmp,
        _serial: serial,
    })
}

/// フォルダ node（closure 自己行つき）を作る。
async fn create_folder(env: &Env, name: &str) -> Uuid {
    let ctx = &env.alice;
    let mut tx = env.pool.begin().await.unwrap();
    let id: Uuid = sqlx::query_scalar(
        // updated_by は NOT NULL（migration 0045）。作成＝最初の更新なので created_by と同値。
        "insert into node (org, tenant_id, kind, name, created_by, updated_by) \
         values ($1, $2, 'folder', $3, $4, $4) returning id",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(name)
    .bind(&ctx.principal().id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "insert into node_closure (org, tenant_id, ancestor, descendant, depth) \
         values ($1, $2, $3, $3, 0)",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

/// ファイル node を作り、FGA タプル（owner=alice・parent=フォルダ）を張り、
/// create イベントを発行してパイプラインで索引する。
async fn index_file(env: &Env, folder: Uuid, name: &str) -> Uuid {
    let ctx = &env.alice;
    // 取り込みは本体を読んで sha256 と大きさを確かめる（main の #1299 の `BlobStorage::read_on`）。フェイクの
    // ストアが返す本文（[`FAKE_TEXT`]）の実際の値で blob を作る。同じ本文のファイルは blob を共有する（内容アドレス）。
    let sha = FAKE_TEXT_SHA256.to_string();
    let mut tx = env.pool.begin().await.unwrap();
    sqlx::query(
        "insert into blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount) \
         values ($1, $2, $3, $5, 'text/plain', $4, 1) \
         on conflict (tenant_id, org, sha256) do update set refcount = blob.refcount + 1",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(&sha)
    .bind(format!("{}/{}/{}", ctx.tenant_id(), ctx.org(), sha))
    .bind(FAKE_TEXT.len() as i64)
    .execute(&mut *tx)
    .await
    .unwrap();
    let node_id: Uuid = sqlx::query_scalar(
        // updated_by は NOT NULL（migration 0045）。作成＝最初の更新なので created_by と同値。
        "insert into node (org, tenant_id, kind, name, parent_id, blob_sha256, size_bytes, \
                           content_type, created_by, updated_by) \
         values ($1, $2, 'file', $3, $4, $5, 10, 'text/plain', $6, $6) returning id",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(name)
    .bind(folder)
    .bind(&sha)
    .bind(&ctx.principal().id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "insert into node_closure (org, tenant_id, ancestor, descendant, depth) \
         values ($1, $2, $3, $3, 0), ($1, $2, $4, $3, 1)",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(node_id)
    .bind(folder)
    .execute(&mut *tx)
    .await
    .unwrap();
    emit_on(
        &mut tx,
        ctx,
        WriteEvent {
            node_id,
            version: 1,
            op: WriteOp::Create,
            payload: serde_json::json!({}),
        },
        Some("trace-search-it"),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // FGA: owner=alice・parent=フォルダ（folder viewer の継承経路）。
    let file_obj = ctx.ns().file(&node_id.to_string());
    env.authz
        .write_tuple(&ctx.subject(), Relation::Owner, &file_obj)
        .await
        .unwrap();
    env.authz
        .write_tuple(
            &Subject::object(&ctx.ns().folder(&folder.to_string())),
            Relation::Parent,
            &file_obj,
        )
        .await
        .unwrap();

    drain(env).await;
    node_id
}

async fn drain(env: &Env) {
    for _ in 0..20 {
        // バックオフ待ちのリトライも即時消費し、drain を決定的にする（テスト専用）。
        sqlx::query("update job_queue set visible_at = now() where queue = 'rag_ingest'")
            .execute(&env.pool)
            .await
            .unwrap();
        relay::relay_once(&env.pool, &env.deps.config)
            .await
            .unwrap();
        let n = consumer::consume_once(&env.deps).await.unwrap();
        if n == 0 {
            let queued: i64 =
                sqlx::query_scalar("select count(*) from job_queue where queue = 'rag_ingest'")
                    .fetch_one(&env.pool)
                    .await
                    .unwrap();
            if queued == 0 {
                return;
            }
        }
    }
}

async fn hit_files(env: &Env, ctx: &AuthContext, query: &str) -> Vec<Uuid> {
    env.search
        .search(
            ctx,
            query,
            Some(10),
            SearchMode::Hybrid,
            None,
            Some("trace-search-it"),
        )
        .await
        .unwrap()
        .results
        .iter()
        .map(|r| r.file_id)
        .collect()
}

#[tokio::test]
async fn grant_appears_within_sla_and_revoke_disappears_immediately() {
    let Some(env) = setup().await else { return };
    let folder = create_folder(&env, "経営企画").await;
    let file = index_file(&env, folder, "極秘計画").await;

    // owner の alice には見える。
    assert_eq!(hit_files(&env, &env.alice, "売上").await, vec![file]);
    // 共有前の bob には見えない。
    assert!(hit_files(&env, &env.bob, "売上").await.is_empty());

    // 【受入条件】共有付与 → 5 秒以内に検索へ出る（pre-filter はクエリごと算出）。
    let folder_obj = env.alice.ns().folder(&folder.to_string());
    env.authz
        .write_tuple(&env.bob.subject(), Relation::Viewer, &folder_obj)
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if hit_files(&env, &env.bob, "売上").await == vec![file] {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "grant 後 5 秒以内に検索へ出ること（PIT-3 SLA）"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // 【受入条件】共有解除 → 直後の検索から消える（剥奪の即時反映）。
    env.authz
        .delete_tuple(&env.bob.subject(), Relation::Viewer, &folder_obj)
        .await
        .unwrap();
    assert!(
        hit_files(&env, &env.bob, "売上").await.is_empty(),
        "剥奪直後に検索から消えること"
    );
}

#[tokio::test]
async fn post_filter_blocks_poisoned_pre_filter_tags() {
    let Some(env) = setup().await else { return };
    let secret_folder = create_folder(&env, "秘匿").await;
    let public_folder = create_folder(&env, "公開").await;
    let secret_file = index_file(&env, secret_folder, "秘匿文書").await;

    // bob は public_folder の viewer（secret_file への権限は無い）。
    env.authz
        .write_tuple(
            &env.bob.subject(),
            Relation::Viewer,
            &env.alice.ns().folder(&public_folder.to_string()),
        )
        .await
        .unwrap();

    // pre-filter タグを故意に汚染: secret_file のタグに public_folder を混ぜる
    //（タグ再評価バグ・タグ焼き込みの陳腐化を模す）。
    let poisoned = vec![env
        .alice
        .ns()
        .folder(&public_folder.to_string())
        .as_str()
        .to_string()];
    sqlx::query("update rag_chunk set authz_tags = $2 where node_id = $1")
        .bind(secret_file)
        .bind(&poisoned)
        .execute(&env.pool)
        .await
        .unwrap();
    env.deps
        .vector
        .set_authz_tags(&env.alice, secret_file, &poisoned)
        .await
        .unwrap();
    {
        // Tantivy 側も汚染タグで再投入。
        let stored = rag::store::chunks_for_node(&env.pool, &env.alice, secret_file)
            .await
            .unwrap();
        let docs: Vec<rag::FulltextDoc<'_>> = stored
            .iter()
            .filter(|c| c.kind != "parent")
            .map(|c| rag::FulltextDoc {
                chunk_id: c.id,
                node_id: c.node_id,
                version: c.version,
                text: &c.content,
                authz_tags: &poisoned,
            })
            .collect();
        env.deps
            .fulltext
            .replace_node(&env.alice, secret_file, &docs)
            .unwrap();
    }

    // 【受入条件】pre-filter が汚染されても post-filter（OpenFGA file check）が混入を止める。
    let output = env
        .search
        .search(&env.bob, "売上", Some(10), SearchMode::Hybrid, None, None)
        .await
        .unwrap();
    assert!(
        output.results.is_empty(),
        "混入ゼロ（二重防御の post-filter）"
    );
    assert!(
        output.debug.authz_denied_files >= 1,
        "pre-filter を通過した候補が post-filter で落とされている"
    );
}

#[tokio::test]
async fn role_membership_grants_visibility_through_folder() {
    let Some(env) = setup().await else { return };
    let folder = create_folder(&env, "営業部フォルダ").await;
    let file = index_file(&env, folder, "営業実績").await;

    // 営業部ロール: bob をメンバーにし、フォルダ viewer をロールへ付与。
    let role = env.alice.ns().role("sales");
    env.authz
        .write_tuple(&env.bob.subject(), Relation::Member, &role)
        .await
        .unwrap();
    env.authz
        .write_tuple(
            &env.alice.ns().role_member("sales"),
            Relation::Viewer,
            &env.alice.ns().folder(&folder.to_string()),
        )
        .await
        .unwrap();

    // role#member → folder viewer → file viewer の継承が pre-filter（ListObjects）に反映される。
    assert_eq!(hit_files(&env, &env.bob, "売上").await, vec![file]);
}

#[tokio::test]
async fn other_tenant_never_sees_anything() {
    let Some(env) = setup().await else { return };
    let folder = create_folder(&env, "本社").await;
    index_file(&env, folder, "本社資料").await;

    // 別テナントの charlie は何をしても 0 件（index-per-tenant ＋ tenant 無条件 AND）。
    let charlie = test_ctx(&format!("b-{}", Uuid::new_v4().simple()), "charlie");
    assert!(hit_files(&env, &charlie, "売上").await.is_empty());
}

/// #371/PIT-45: 同一テナント・別 org のユーザーが直接 viewer を持ち pre/post-filter を通っても、
/// hydrate の org 述語（`n.org = ctx.org`）で他 org のチャンクは回答に混入しない（storage の
/// load_node と同じ org 境界へ揃える）。
#[tokio::test]
async fn hydrate_drops_cross_org_chunk() {
    let Some(env) = setup().await else { return };
    let folder = create_folder(&env, "org-a").await;
    let file = index_file(&env, folder, "org-a-secret").await; // org = "acme"（alice）。

    // 同一テナント・別 org の carol に file への直接 viewer を付与（FGA は tenant で名前空間化されるため
    // org を跨いでタプルは書ける）。list_objects/check は通るが hydrate の org 境界で落ちる。
    let carol = test_ctx_org(env.alice.tenant_id(), "carol", "other-corp");
    let file_obj = env.alice.ns().file(&file.to_string());
    env.authz
        .write_tuple(&carol.subject(), Relation::Viewer, &file_obj)
        .await
        .unwrap();

    // alice（org acme）には見える。
    assert_eq!(hit_files(&env, &env.alice, "売上").await, vec![file]);
    // carol は OpenFGA 上 viewer を **Allow** される（＝pre/post-filter は通過する）ことを先に固定。
    // これで「認可で最初から拒否された」ケースと区別でき、0 件は hydrate の org 境界に起因すると言える。
    let carol_allowed = env
        .authz
        .check(
            &carol.subject(),
            Relation::Viewer,
            &file_obj,
            Consistency::HigherConsistency,
        )
        .await
        .unwrap();
    assert!(
        carol_allowed,
        "carol は file の viewer として認可されている（前提）"
    );

    // 認可は通るのに、carol（org other-corp）は org 境界で 0 件（org を絞らないと混入する）。
    assert!(
        hit_files(&env, &carol, "売上").await.is_empty(),
        "認可は許可されるが org 境界の hydrate で除外される（#371）"
    );
}

#[tokio::test]
async fn citations_and_decisions_are_audited_with_trace_id() {
    let Some(env) = setup().await else { return };
    let folder = create_folder(&env, "監査対象").await;
    let file = index_file(&env, folder, "監査文書").await;

    let output = env
        .search
        .search(
            &env.alice,
            "売上",
            Some(5),
            SearchMode::Hybrid,
            None,
            Some("trace-audit-test"),
        )
        .await
        .unwrap();
    assert!(!output.results.is_empty());

    // 【受入条件】引用 chunk と認可判定が監査ログに残る（trace_id 付き）。
    let (metadata, trace_id): (serde_json::Value, Option<String>) = sqlx::query_as(
        "select metadata, trace_id from audit_log \
         where tenant_id = $1 and action = 'rag.search' order by id desc limit 1",
    )
    .bind(env.alice.tenant_id())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(trace_id.as_deref(), Some("trace-audit-test"));
    let cited = metadata["cited_chunk_ids"].as_array().unwrap();
    assert!(!cited.is_empty(), "引用 chunk_id 群が記録される");
    assert_eq!(
        metadata["cited_file_ids"][0].as_str().unwrap(),
        file.to_string()
    );
    assert!(
        metadata["file_decisions"]["allowed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(file.to_string().as_str())),
        "file 粒度の認可判定（allow）が記録される"
    );
    // 検索語はサーバの鍵で HMAC した値だけを残す（#833・鍵なしの旧 query_sha256 は残さない）。
    assert_eq!(
        metadata["query_hmac"].as_str(),
        Some(
            test_query_hash_key()
                .digest(env.alice.tenant_id(), "売上")
                .as_str()
        )
    );
    assert!(metadata.get("query_sha256").is_none());
    assert!(
        metadata.get("message_id").is_none(),
        "回答の外の検索には付けない"
    );

    // チャットの回答のための検索は、会話と回答を残す（1 回答の判定と引用を引ける・#829）。
    let (thread, message) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    env.search
        .search(
            &env.alice,
            "売上",
            Some(5),
            SearchMode::Hybrid,
            None,
            rag::AuditTrail::for_answer(Some("trace-answer"), thread, message),
        )
        .await
        .unwrap();
    let (metadata, trace_id): (serde_json::Value, Option<String>) = sqlx::query_as(
        "select metadata, trace_id from audit_log \
         where tenant_id = $1 and action = 'rag.search' order by id desc limit 1",
    )
    .bind(env.alice.tenant_id())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(trace_id.as_deref(), Some("trace-answer"));
    assert_eq!(metadata["thread_id"], serde_json::json!(thread));
    assert_eq!(metadata["message_id"], serde_json::json!(message));
}

/// 検索結果が位置情報（アンカー・前後の文脈）を持ち、その版のブロック列を窓で読めること。
/// 読み出しは本文の参照として監査に残る（#508）。
#[tokio::test]
async fn search_results_carry_anchor_and_blocks_are_readable_with_audit() {
    let Some(env) = setup().await else { return };
    let folder = create_folder(&env, "位置情報").await;
    let file = index_file(&env, folder, "位置文書").await;

    let output = env
        .search
        .search(&env.alice, "売上", Some(5), SearchMode::Hybrid, None, None)
        .await
        .unwrap();
    let hit = output
        .results
        .iter()
        .find(|r| r.file_id == file)
        .expect("索引した文書がヒットする");
    let anchor = hit.anchor.expect("位置情報つきで索引される");
    assert_eq!((anchor.block_start, anchor.block_end), (0, 0));
    // 一節の本文は snippet と同じなので quote には持たない（前後の文脈だけ）。
    assert!(hit.quote.as_ref().is_some_and(|q| q.exact.is_empty()));

    // 認可済みの Node（実運用では StorageService::get_metadata の戻り）を渡して読む。
    let now = sqlx::types::chrono::Utc::now();
    let node = storage::Node {
        id: file,
        org: env.alice.org().to_owned(),
        tenant_id: env.alice.tenant_id().to_owned(),
        kind: storage::NodeKind::File,
        name: "位置文書".into(),
        parent_id: Some(folder),
        blob_sha256: None,
        size_bytes: Some(10),
        content_type: Some("text/plain".into()),
        version: hit.version,
        deleted_at: None,
        created_by: env.alice.principal().id.clone(),
        updated_by: env.alice.principal().id.clone(),
        created_at: now,
        updated_at: now,
    };
    let page = env
        .search
        .blocks(&env.alice, &node, hit.version, 0, 10, Some("trace-blocks"))
        .await
        .unwrap();
    assert_eq!(page.blocks.len(), 1);
    assert_eq!(page.blocks[0].block_type, BlockType::Paragraph);
    assert!(page.blocks[0].text.contains("位置文書"));
    assert!(page.next_from.is_none());

    // ページ絞り込みは SQL で行い、跨ページの provenance でもヒットする。
    sqlx::query("update doc_block set page = 2, prov = $4 where tenant_id = $1 and node_id = $2 and version = $3")
        .bind(env.alice.tenant_id()).bind(file).bind(hit.version)
        .bind(serde_json::json!([
            {"page": 2, "bbox": [10, 50, 80, 20], "origin": "bottom_left", "charspan": [0, 2]},
            {"page": 3, "bbox": [10, 50, 80, 20], "origin": "bottom_left", "charspan": [2, 4]}
        ])).execute(&env.pool).await.unwrap();
    let crossing = env
        .search
        .blocks_on_page(&env.alice, &node, hit.version, 0, 10, Some(3), None)
        .await
        .unwrap();
    assert_eq!(crossing.blocks.len(), 1);
    assert_eq!(crossing.blocks[0].prov[1].charspan, Some([2, 4]));
    // 複数ページ窓も provenance の索引条件を通り、同一ブロックを重複返却しない。
    let range = env
        .search
        .blocks_in_page_range(
            &env.alice,
            &node,
            hit.version,
            0,
            10,
            Some(1),
            Some(3),
            None,
        )
        .await
        .unwrap();
    assert_eq!(range.blocks.len(), 1);
    let provenance_only = env
        .search
        .blocks_in_page_range(
            &env.alice,
            &node,
            hit.version,
            0,
            10,
            Some(3),
            Some(4),
            None,
        )
        .await
        .unwrap();
    assert_eq!(provenance_only.blocks.len(), 1);
    let absent = env
        .search
        .blocks_on_page(&env.alice, &node, hit.version, 0, 10, Some(4), None)
        .await
        .unwrap();
    assert!(absent.blocks.is_empty());
    // 境界の生成列は更新に追従する。非連続の provenance の中間ページは返さない。
    sqlx::query("update doc_block set prov = jsonb_set(prov, '{1,page}', '5') where tenant_id = $1 and node_id = $2 and version = $3")
        .bind(env.alice.tenant_id()).bind(file).bind(hit.version)
        .execute(&env.pool).await.unwrap();
    let bounds: (Option<i32>, Option<i32>) = sqlx::query_as(
        "select prov_page_min, prov_page_max from doc_block where tenant_id = $1 and node_id = $2 and version = $3",
    ).bind(env.alice.tenant_id()).bind(file).bind(hit.version).fetch_one(&env.pool).await.unwrap();
    assert_eq!(bounds, (Some(2), Some(5)));
    let hole = env
        .search
        .blocks_on_page(&env.alice, &node, hit.version, 0, 10, Some(4), None)
        .await
        .unwrap();
    assert!(hole.blocks.is_empty());
    let last = env
        .search
        .blocks_on_page(&env.alice, &node, hit.version, 0, 10, Some(5), None)
        .await
        .unwrap();
    assert_eq!(last.blocks.len(), 1);

    // 窓の外（存在しない ordinal 以降）は空。別テナントの文脈では何も読めない。
    let empty = env
        .search
        .blocks(&env.alice, &node, hit.version, 5, 10, None)
        .await
        .unwrap();
    assert!(empty.blocks.is_empty());
    let other = test_ctx(&format!("t-{}", Uuid::new_v4().simple()), "charlie");
    let leaked = env
        .search
        .blocks(&other, &node, hit.version, 0, 10, None)
        .await
        .unwrap();
    assert!(leaked.blocks.is_empty(), "tenant_id で必ず絞る");

    // 本文の読み出しは file.blocks.read として、版と範囲つきで残る。
    let metadata: serde_json::Value = sqlx::query_scalar(
        "select metadata from audit_log \
         where tenant_id = $1 and object_id = $2 and action = 'file.blocks.read' \
           and trace_id = 'trace-blocks'",
    )
    .bind(env.alice.tenant_id())
    .bind(file.to_string())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(metadata["version"], hit.version);
    assert_eq!(metadata["ordinals"], serde_json::json!([0, 0]));
}
