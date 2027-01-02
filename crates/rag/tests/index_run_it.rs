//! 検索の索引の作り直しと突き合わせの結合テスト（PIT-38）。
//!
//! 実 StorageService（実 Postgres・RustFS・OpenFGA）で書いた文書を取り込み、索引を空にしてから `rag_chunk` だけで
//! 作り直す。全文索引は実 Tantivy、ベクタは tenant の無条件 AND が本物と同じインメモリの実装（実 Qdrant の列挙と、
//! collection が消えた後の回復は `vector_qdrant_it` が確かめる）。データベースは共有なので、取り込みと作り直しは
//! 自分のテナントのものだけを進める。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic,
    clippy::too_many_lines
)]

mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Consistency, Relation};
use common::{fake_vector, test_ctx, FakeEmbedder, FakeReranker, FakeVectorStore};
use rag::embedding::{EmbedInput, EmbedResponse, EmbeddingProvider};
use rag::pipeline::index_run::admin::{self, IndexRunMode, IndexRunStatus};
use rag::pipeline::index_run::{self, StepOutcome, FULLTEXT, VECTOR};
use rag::pipeline::{indexer, relay, IngestMessage, PipelineDeps, RAG_INGEST_QUEUE};
use rag::types::{BlockType, ParsedBlock, ParsedDocument};
use rag::vector_store::{ChunkPoint, IndexedChunk, VectorStore};
use rag::{
    DocumentParser, FulltextDoc, ParseRequest, RagConfig, RagError, SearchMode, SearchService,
    TantivyFulltext,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::{
    IndexerStorage, Node, ObjectStore, S3Config, S3ObjectStore, ShareRole, ShareTarget,
    StorageService,
};
use tokio::sync::Semaphore;
use uuid::Uuid;

/// 空行で段落に分けるパーサ（呼ばれた回数を数える）。
#[derive(Default)]
struct TextParser {
    calls: AtomicUsize,
}

#[async_trait]
impl DocumentParser for TextParser {
    async fn parse(
        &self,
        _ctx: &AuthContext,
        req: ParseRequest<'_>,
    ) -> Result<ParsedDocument, RagError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let rag::ParseSource::Bytes(bytes) = req.source else {
            panic!("文章のファイルだけを置く");
        };
        Ok(ParsedDocument {
            blocks: String::from_utf8_lossy(bytes)
                .split("\n\n")
                .map(|p| ParsedBlock {
                    block_type: BlockType::Paragraph,
                    level: None,
                    text: p.to_string(),
                    page: None,
                    prov: Vec::new(),
                    list_marker: None,
                })
                .collect(),
            used_ocr: false,
            quality: None,
        })
    }
}

/// 作り直しの埋め込みに割り込む。`marker` を含む本文で、合図を待つ・失敗する。
struct ScriptedEmbedder {
    marker: &'static str,
    /// 埋め込みに入った合図と、進めてよい合図。
    gate: Option<(Arc<Semaphore>, Arc<Semaphore>)>,
    fail: Option<fn() -> RagError>,
}

#[async_trait]
impl EmbeddingProvider for ScriptedEmbedder {
    async fn embed(
        &self,
        ctx: &AuthContext,
        input: EmbedInput,
        texts: &[String],
    ) -> Result<EmbedResponse, RagError> {
        if texts.iter().any(|t| t.contains(self.marker)) {
            if let Some((entered, go)) = &self.gate {
                entered.add_permits(1);
                go.acquire().await.unwrap().forget();
            }
            if let Some(fail) = self.fail {
                return Err(fail());
            }
        }
        FakeEmbedder.embed(ctx, input, texts).await
    }
    fn model_version(&self) -> &str {
        "fake-model"
    }
}

struct Env {
    pool: PgPool,
    storage: StorageService,
    authz: Arc<dyn AuthzClient>,
    object_store: Arc<dyn ObjectStore>,
    vector: Arc<FakeVectorStore>,
    parser: Arc<TextParser>,
    deps: Arc<PipelineDeps>,
    alice: AuthContext,
    /// 共有された人・共有されていない人。
    bob: AuthContext,
    carol: AuthContext,
    dir: tempfile::TempDir,
}

fn config() -> RagConfig {
    RagConfig {
        enabled: true,
        ..RagConfig::default()
    }
}

async fn setup() -> Option<Env> {
    let (Ok(db_url), Ok(fga_url)) = (
        shiki_testenv::var("STORAGE_TEST_DATABASE_URL"),
        shiki_testenv::var("OPENFGA_TEST_URL"),
    ) else {
        eprintln!("STORAGE_TEST_DATABASE_URL / OPENFGA_TEST_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(6)
        .connect(&db_url)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    let fga = OpenFgaClient::connect(
        reqwest::Client::new(),
        &OpenFgaConfig {
            base_url: fga_url,
            store_name: format!("shiki-index-run-it-{}", Uuid::new_v4()),
        },
        &authz::model::default_model(),
    )
    .await
    .unwrap();
    let authz: Arc<dyn AuthzClient> = Arc::new(fga);
    let endpoint = std::env::var("STORAGE_TEST_S3_ENDPOINT")
        .unwrap_or_else(|_| "http://localhost:9000".into());
    let object_store: Arc<dyn ObjectStore> = Arc::new(S3ObjectStore::new(&S3Config {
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
    object_store.ensure_bucket().await.unwrap();
    let storage = StorageService::new(
        pool.clone(),
        Arc::clone(&object_store),
        Arc::clone(&authz),
        Duration::from_secs(300),
        Duration::from_secs(900),
        5 * 1024 * 1024 * 1024,
    );
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let [alice, bob, carol] = ["alice", "bob", "carol"].map(|u| test_ctx(&tenant, u));
    let dir = tempfile::tempdir().unwrap();
    let vector = Arc::new(FakeVectorStore::default());
    let parser = Arc::new(TextParser::default());
    let deps = Arc::new(PipelineDeps {
        pool: pool.clone(),
        config: config(),
        parser: Arc::clone(&parser) as _,
        embedder: Arc::new(FakeEmbedder),
        vector: Arc::clone(&vector) as _,
        fulltext: Arc::new(TantivyFulltext::new(dir.path())),
        indexer_storage: Arc::new(IndexerStorage::new(pool.clone(), Arc::clone(&object_store))),
    });
    let env = Env {
        pool,
        storage,
        authz,
        object_store,
        vector,
        parser,
        deps,
        alice,
        bob,
        carol,
        dir,
    };
    for user in [&env.alice, &env.bob, &env.carol] {
        env.join(user).await;
    }
    Some(env)
}

impl Env {
    async fn join(&self, user: &AuthContext) {
        let org = user.ns().organization(user.org());
        self.authz
            .write_tuple(&user.subject(), Relation::Member, &org)
            .await
            .unwrap();
        self.wait_for(user, Relation::Member, &org).await;
    }

    async fn wait_for(&self, user: &AuthContext, relation: Relation, object: &authz::FgaObject) {
        for _ in 0..200 {
            let ok = self
                .authz
                .check(
                    &user.subject(),
                    relation,
                    object,
                    Consistency::HigherConsistency,
                )
                .await
                .unwrap();
            if ok {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("タプルが見えませんでした");
    }

    async fn write(&self, ctx: &AuthContext, name: &str, text: &str) -> Node {
        self.storage
            .write_file_internal(ctx, None, name, text.as_bytes(), "text/plain", None)
            .await
            .unwrap()
    }

    /// 同じ索引を使う依存の束を、別の埋め込み・開き直した全文索引で作る（プロセスの再起動にあたる）。
    fn restarted(&self, embedder: Arc<dyn EmbeddingProvider>, reopen: bool) -> Arc<PipelineDeps> {
        Arc::new(PipelineDeps {
            pool: self.pool.clone(),
            config: config(),
            parser: Arc::clone(&self.parser) as _,
            embedder,
            vector: Arc::clone(&self.vector) as _,
            fulltext: if reopen {
                Arc::new(TantivyFulltext::new(self.dir.path()))
            } else {
                Arc::clone(&self.deps.fulltext)
            },
            indexer_storage: Arc::new(IndexerStorage::new(
                self.pool.clone(),
                Arc::clone(&self.object_store),
            )),
        })
    }

    /// `ctx` のテナントの outbox と取り込みの待ち行列を空になるまで流す。
    async fn drain(&self, ctx: &AuthContext) {
        loop {
            let relayed = relay::relay_tenant_once(&self.pool, &self.deps.config, ctx.tenant_id())
                .await
                .unwrap();
            let jobs: Vec<(i64, serde_json::Value)> = sqlx::query_as(
                "select id, payload from job_queue where queue = $1 and tenant_id = $2 order by id",
            )
            .bind(RAG_INGEST_QUEUE)
            .bind(ctx.tenant_id())
            .fetch_all(&self.pool)
            .await
            .unwrap();
            for (id, payload) in &jobs {
                let message: IngestMessage = serde_json::from_value(payload.clone()).unwrap();
                indexer::handle(&self.deps, &message, None).await.unwrap();
                sqlx::query("delete from job_queue where tenant_id = $1 and id = $2")
                    .bind(ctx.tenant_id())
                    .bind(id)
                    .execute(&self.pool)
                    .await
                    .unwrap();
            }
            if relayed == 0 && jobs.is_empty() {
                return;
            }
        }
    }

    /// 検索で見つかる文書（別々の検索で確かめる: 意味・言葉）。
    async fn found(&self, deps: &PipelineDeps, ctx: &AuthContext, query: &str) -> Vec<Vec<Uuid>> {
        let search = SearchService::new(
            self.pool.clone(),
            config(),
            Arc::new(FakeEmbedder),
            Arc::new(FakeReranker),
            Arc::clone(&deps.vector),
            Arc::clone(&deps.fulltext),
            Arc::clone(&self.authz),
            storage::audit::AuditRecorder::new(self.pool.clone()),
        );
        let mut out = Vec::new();
        for mode in [SearchMode::Dense, SearchMode::Keyword] {
            let hits = search
                .search(ctx, query, Some(20), mode, None, None)
                .await
                .unwrap();
            // 1 文書 1 チャンクなので、並べ替えるだけで二重の結果も見える。
            let mut ids: Vec<Uuid> = hits.results.iter().map(|r| r.file_id).collect();
            ids.sort_unstable();
            out.push(ids);
        }
        out
    }

    /// テナントの索引の中身（ベクタ・全文）。
    async fn contents(&self, deps: &PipelineDeps, ctx: &AuthContext) -> [Vec<IndexedChunk>; 2] {
        [
            deps.vector.list_chunks(ctx, None, 1000).await.unwrap(),
            deps.fulltext.list_chunks(ctx, None, 1000).unwrap(),
        ]
    }

    /// テナントの索引を空にする（全文はディレクトリごと消し、開いている索引には知らせない）。
    async fn wipe(&self, ctx: &AuthContext) {
        self.vector.purge_tenant(ctx.tenant_id()).await.unwrap();
        // このテストの tenant_id は英数とハイフンだけなので、ディレクトリ名はそのまま。
        std::fs::remove_dir_all(Path::new(self.dir.path()).join(ctx.tenant_id())).unwrap();
    }

    /// 実行を始める（始めたか）。まとめての取り込みに回した行は、共有のデータベースのほかのテストが進めないよう、
    /// 数えてすぐに消す。
    async fn start(&self, mode: IndexRunMode) -> bool {
        self.start_counting(mode).await.0
    }

    async fn start_counting(&self, mode: IndexRunMode) -> (bool, u64) {
        let (_, started) = admin::start(&self.pool, mode, Some(self.alice.tenant()), "operator")
            .await
            .unwrap();
        let backfills = sqlx::query("delete from rag_backfill where tenant_id = $1")
            .bind(self.alice.tenant_id())
            .execute(&self.pool)
            .await
            .unwrap()
            .rows_affected();
        (!started.is_empty(), backfills)
    }

    async fn status(&self) -> IndexRunStatus {
        admin::latest_status(&self.pool, Some(self.alice.tenant()))
            .await
            .unwrap()
            .remove(0)
    }

    async fn step(&self, deps: &Arc<PipelineDeps>) -> Result<StepOutcome, RagError> {
        index_run::step_tenant_once(deps, self.alice.tenant_id()).await
    }

    /// 動いている実行を最後まで進める。
    async fn finish(&self, deps: &Arc<PipelineDeps>) -> IndexRunStatus {
        while self.step(deps).await.unwrap() == StepOutcome::Advanced {}
        self.status().await
    }

    /// 失敗の後の待ち時間を飛ばす。
    async fn skip_backoff(&self) {
        sqlx::query("update rag_index_run set next_at = now() where tenant_id = $1")
            .bind(self.alice.tenant_id())
            .execute(&self.pool)
            .await
            .unwrap();
    }
}

fn scripted(
    marker: &'static str,
    gate: Option<(Arc<Semaphore>, Arc<Semaphore>)>,
    fail: Option<fn() -> RagError>,
) -> Arc<ScriptedEmbedder> {
    Arc::new(ScriptedEmbedder { marker, gate, fail })
}

/// 空の索引を作り直すと、検索の結果が人ごとに元どおりになる。パーサは呼ばれず、別テナントの索引の中身も
/// 変わらない。本文の無いファイルは、まとめての取り込みに回る。
#[tokio::test]
async fn rebuild_restores_the_same_results_for_the_same_people() {
    let Some(env) = setup().await else { return };
    let shared = env
        .write(&env.alice, "shared.txt", "四半期の売上報告")
        .await;
    let private = env
        .write(&env.alice, "private.txt", "四半期の人事評価")
        .await;
    env.storage
        .share_node(
            &env.alice,
            shared.id,
            &ShareTarget::User { id: "bob".into() },
            ShareRole::Viewer,
            None,
        )
        .await
        .unwrap();
    env.wait_for(
        &env.bob,
        Relation::Viewer,
        &env.alice.ns().file(&shared.id.to_string()),
    )
    .await;
    let other = test_ctx(&format!("t-{}", Uuid::new_v4().simple()), "dave");
    env.join(&other).await;
    env.write(&other, "other.txt", "四半期の他社の資料").await;
    env.drain(&env.alice).await;
    env.drain(&other).await;
    // 本文の無いファイル（取り込みの記録も無い）。
    let bare = env
        .write(&env.alice, "bare.txt", "四半期の未取り込み")
        .await;
    sqlx::query("update storage_event_outbox set processed_at = now() where tenant_id = $1 and node_id = $2")
        .bind(env.alice.tenant_id())
        .bind(bare.id)
        .execute(&env.pool)
        .await
        .unwrap();

    let people = [&env.alice, &env.bob, &env.carol];
    let mut before = Vec::new();
    for p in people {
        before.push(env.found(&env.deps, p, "四半期").await);
    }
    let mut both = vec![shared.id, private.id];
    both.sort_unstable();
    assert_eq!(before[0], vec![both.clone(), both]);
    assert_eq!(before[1], vec![vec![shared.id]; 2]);
    assert_eq!(before[2], vec![Vec::<Uuid>::new(); 2]);
    let indexed = env.contents(&env.deps, &env.alice).await;
    let other_before = env.contents(&env.deps, &other).await;
    let parsed = env.parser.calls.load(Ordering::SeqCst);

    env.wipe(&env.alice).await;
    assert_eq!(
        env.found(&env.deps, &env.alice, "四半期").await,
        vec![Vec::<Uuid>::new(); 2]
    );

    let plan = admin::plan(&env.pool, Some(env.alice.tenant()))
        .await
        .unwrap();
    assert_eq!((plan[0].nodes, plan[0].chunks), (2, 2));
    assert_eq!(plan[0].files_without_body, 1);
    assert!(
        admin::latest_status(&env.pool, Some(env.alice.tenant()))
            .await
            .unwrap()
            .is_empty(),
        "数えるだけでは始めない"
    );

    assert_eq!(
        env.start_counting(IndexRunMode::Rebuild).await,
        (true, 1),
        "本文の無いファイルは、まとめての取り込みに回す"
    );
    assert!(!env.start(IndexRunMode::Rebuild).await, "二重に始めない");
    let status = env.finish(&env.deps).await;
    assert_eq!(status.phase, "done");
    assert_eq!((status.nodes_total, status.nodes_done), (2, 2));
    assert_eq!(status.report.expected, 2);
    assert!(status.report.is_clean(), "{:?}", status.report);
    for (p, before) in people.into_iter().zip(before) {
        assert_eq!(env.found(&env.deps, p, "四半期").await, before);
    }
    assert_eq!(env.contents(&env.deps, &env.alice).await, indexed);
    assert_eq!(env.contents(&env.deps, &other).await, other_before);
    assert_eq!(env.parser.calls.load(Ordering::SeqCst), parsed);
}

/// 途中で落ちても続きから進み、索引に書いた後・位置を進める前に落ちた文書をもう一度書いても二重にならない。
#[tokio::test]
async fn rebuild_resumes_after_a_crash_without_duplicates() {
    let Some(env) = setup().await else { return };
    for i in 0..5 {
        env.write(&env.alice, &format!("{i}.txt"), &format!("議事録 {i}"))
            .await;
    }
    env.drain(&env.alice).await;
    let indexed = env.contents(&env.deps, &env.alice).await;
    env.wipe(&env.alice).await;
    env.start(IndexRunMode::Rebuild).await;
    env.step(&env.deps).await.unwrap();
    let position: Option<Uuid> =
        sqlx::query_scalar("select after_node from rag_index_run where tenant_id = $1")
            .bind(env.alice.tenant_id())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    env.step(&env.deps).await.unwrap();
    assert_eq!(env.status().await.nodes_done, 2);
    assert_eq!(env.status().await.nodes_left(), 3);
    // 2 件目の位置が書かれる前に落ちたことにする。
    sqlx::query("update rag_index_run set after_node = $2, nodes_done = 1 where tenant_id = $1")
        .bind(env.alice.tenant_id())
        .bind(position)
        .execute(&env.pool)
        .await
        .unwrap();
    // 埋め込みを待っている途中で処理ごと消える。
    let gate = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
    let stuck = env.restarted(scripted("議事録", Some(gate.clone()), None), false);
    let tenant = env.alice.tenant_id().to_string();
    let task = tokio::spawn(async move { index_run::step_tenant_once(&stuck, &tenant).await });
    gate.0.acquire().await.unwrap().forget();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());

    let status = env.finish(&env.deps).await;
    assert_eq!((status.phase.as_str(), status.nodes_done), ("done", 5));
    assert!(status.report.is_clean(), "{:?}", status.report);
    assert_eq!(env.contents(&env.deps, &env.alice).await, indexed);
    // 開き直した索引でも同じ（commit 済み）。
    let reopened = env.restarted(Arc::new(FakeEmbedder), true);
    assert_eq!(env.contents(&reopened, &env.alice).await, indexed);
}

/// 作り直しが埋め込みを待っている間に、文書が更新・削除・移動されたとき。
#[tokio::test]
async fn rebuild_never_overwrites_newer_content() {
    let Some(env) = setup().await else { return };
    let folder = env
        .storage
        .create_folder(&env.alice, None, "移動先", None)
        .await
        .unwrap();
    env.wait_for(
        &env.alice,
        Relation::Editor,
        &env.alice.ns().folder(&folder.id.to_string()),
    )
    .await;
    for case in ["update", "delete", "move"] {
        let node = env
            .write(&env.alice, &format!("{case}.txt"), "目印 むかしの内容")
            .await;
        env.wait_for(
            &env.alice,
            Relation::Owner,
            &env.alice.ns().file(&node.id.to_string()),
        )
        .await;
        env.drain(&env.alice).await;
        env.wipe(&env.alice).await;
        let gate = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let slow = env.restarted(scripted("目印", Some(gate.clone()), None), false);
        env.start(IndexRunMode::Rebuild).await;
        let tenant = env.alice.tenant_id().to_string();
        let task = {
            let slow = Arc::clone(&slow);
            tokio::spawn(async move { index_run::step_tenant_once(&slow, &tenant).await })
        };
        gate.0.acquire().await.unwrap().forget();
        // 作り直しは古い本文を読み終えて、埋め込みを待っている。
        match case {
            "update" => {
                env.storage
                    .update_file_content_internal(
                        &env.alice,
                        node.id,
                        "あたらしい中身".as_bytes(),
                        "text/plain",
                        None,
                    )
                    .await
                    .unwrap();
            }
            "delete" => env
                .storage
                .soft_delete_file(&env.alice, node.id, None)
                .await
                .unwrap(),
            _ => {
                env.storage
                    .move_file(&env.alice, node.id, Some(folder.id), None)
                    .await
                    .unwrap();
            }
        }
        env.drain(&env.alice).await;
        gate.1.add_permits(100);
        task.await.unwrap().unwrap();
        let status = env.finish(&slow).await;
        assert_eq!(status.phase, "done", "{case}");
        assert!(status.report.is_clean(), "{case}: {:?}", status.report);

        let [vector, fulltext] = env.contents(&env.deps, &env.alice).await;
        assert_eq!(vector, fulltext, "{case}");
        let old = env.found(&env.deps, &env.alice, "むかし").await;
        let new = env.found(&env.deps, &env.alice, "あたらしい").await;
        match case {
            "update" => {
                assert_eq!(vector.len(), 1);
                assert!(vector[0].version > 1);
                assert_eq!(old[1], Vec::<Uuid>::new());
                assert_eq!(new, vec![vec![node.id]; 2]);
            }
            "delete" => {
                assert_eq!(vector, vec![]);
                assert_eq!(old, vec![Vec::<Uuid>::new(); 2]);
                assert_eq!(status.nodes_done, 0);
            }
            _ => {
                let tag = env.alice.ns().folder(&folder.id.to_string());
                let points = env.vector.points.lock().unwrap();
                let (_, point) = points.iter().find(|(_, p)| p.node_id == node.id).unwrap();
                assert!(point.authz_tags.iter().any(|t| t == tag.as_str()));
            }
        }
        if case != "delete" {
            env.storage
                .soft_delete_file(&env.alice, node.id, None)
                .await
                .unwrap();
            env.drain(&env.alice).await;
        }
    }
}

/// 索引から抜いた文書と、索引にだけ足した文書を、2 つの索引のどちらでも数える。取り込みが動いている文書は判定しない。
#[tokio::test]
async fn verify_finds_one_missing_and_one_leftover() {
    let Some(env) = setup().await else { return };
    let gone = env.write(&env.alice, "gone.txt", "消えた索引").await;
    env.write(&env.alice, "kept.txt", "残っている索引").await;
    env.drain(&env.alice).await;
    env.start(IndexRunMode::Verify).await;
    let clean = env.finish(&env.deps).await;
    assert!(clean.report.is_clean());
    assert_eq!(clean.report.indexes[VECTOR].found, 2);
    assert_eq!(clean.report.indexes[FULLTEXT].found, 2);
    assert!(!clean.rebuilds);

    env.vector.delete_node(&env.alice, gone.id).await.unwrap();
    env.deps.fulltext.delete_node(&env.alice, gone.id).unwrap();
    let (stray, chunk) = (Uuid::new_v4(), Uuid::new_v4());
    env.vector
        .upsert(
            &env.alice,
            &[ChunkPoint {
                chunk_id: chunk,
                node_id: stray,
                version: 1,
                vector: fake_vector("x"),
                authz_tags: vec![],
            }],
        )
        .await
        .unwrap();
    env.deps
        .fulltext
        .replace_node(
            &env.alice,
            stray,
            &[FulltextDoc {
                chunk_id: chunk,
                node_id: stray,
                version: 1,
                text: "残した索引",
                authz_tags: &[],
            }],
        )
        .unwrap();
    env.start(IndexRunMode::Verify).await;
    let status = env.finish(&env.deps).await;
    assert!(!status.report.is_clean());
    assert_eq!(status.report.unsettled, 0);
    for index in [VECTOR, FULLTEXT] {
        let diff = status.report.indexes[index];
        assert_eq!((diff.missing, diff.surplus), (1, 1), "{index}");
    }
    let examples: BTreeSet<(bool, Uuid)> = status
        .report
        .examples
        .iter()
        .map(|e| (e.missing, e.node_id))
        .collect();
    assert_eq!(examples, BTreeSet::from([(true, gone.id), (false, stray)]));

    // 消えた文書の取り込みが動いている間は、足りないと言わない。
    sqlx::query(
        "update rag_ingest_job set status = 'running' where tenant_id = $1 and node_id = $2",
    )
    .bind(env.alice.tenant_id())
    .bind(gone.id)
    .execute(&env.pool)
    .await
    .unwrap();
    env.start(IndexRunMode::Verify).await;
    let status = env.finish(&env.deps).await;
    assert_eq!(status.report.unsettled, 2);
    assert_eq!(status.report.indexes[VECTOR].missing, 0);
}

/// 全体の実行は、Postgres に文書が無く索引にだけ残るテナントも最後に突き合わせる。
#[tokio::test]
async fn whole_run_also_checks_tenants_left_only_in_the_index() {
    let Some(env) = setup().await else { return };
    env.write(&env.alice, "a.txt", "本文").await;
    env.drain(&env.alice).await;
    let lost = test_ctx(&format!("t-{}", Uuid::new_v4().simple()), "x");
    env.vector
        .upsert(
            &lost,
            &[ChunkPoint {
                chunk_id: Uuid::new_v4(),
                node_id: Uuid::new_v4(),
                version: 1,
                vector: fake_vector("x"),
                authz_tags: vec![],
            }],
        )
        .await
        .unwrap();
    env.start(IndexRunMode::Verify).await;
    // 共有のデータベースのほかのテナントの行を作らないよう、自分の行だけを全体の実行にする。
    let batch: Uuid = sqlx::query_scalar(
        "update rag_index_run set whole = true where tenant_id = $1 returning batch_id",
    )
    .bind(env.alice.tenant_id())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    env.finish(&env.deps).await;
    while index_run::step_tenant_once(&env.deps, lost.tenant_id())
        .await
        .unwrap()
        == StepOutcome::Advanced
    {}
    let rows = admin::batch_status(&env.pool, batch).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| !r.is_active()));
    let row = rows
        .iter()
        .find(|r| r.tenant_id == lost.tenant_id())
        .unwrap();
    assert_eq!(row.report.indexes[VECTOR].surplus, 1);
}

/// 一時的な失敗は間をあけてやり直し、続けば失敗に数えて次へ進む。失敗した文書だけをやり直せる。モデルの版が違う本文は
/// 書かない。止めた実行は進まない。
#[tokio::test]
async fn failures_are_counted_and_can_be_retried() {
    let Some(env) = setup().await else { return };
    env.write(&env.alice, "ok.txt", "ふつうの文書").await;
    let bad = env.write(&env.alice, "bad.txt", "故障 の文書").await;
    env.drain(&env.alice).await;
    env.wipe(&env.alice).await;
    let broken = env.restarted(
        scripted("故障", None, Some(|| RagError::Worker("応答なし".into()))),
        false,
    );
    env.start(IndexRunMode::Rebuild).await;
    let mut errors = 0;
    for _ in 0..20 {
        match env.step(&broken).await {
            Ok(StepOutcome::Advanced) => {}
            Ok(StepOutcome::Idle) => {
                let s = env.status().await;
                if !s.is_active() {
                    break;
                }
                assert!(s.attempts > 0, "待つのは失敗の後だけ");
                env.skip_backoff().await;
            }
            Err(e) => {
                assert!(e.is_transient());
                errors += 1;
            }
        }
    }
    assert_eq!(errors, 4);
    let status = env.status().await;
    assert_eq!(status.phase, "done");
    assert_eq!((status.nodes_done, status.nodes_failed), (1, 1));
    assert_eq!(status.last_error.as_deref(), Some("worker"));
    assert_eq!(status.report.indexes[VECTOR].missing, 1);

    // モデルの版が違う間は、やり直しても恒久的な失敗になる（1 回で数える）。
    let set_model = |model: &'static str| {
        sqlx::query(
            "update rag_chunk set embedding_model_version = $3 where tenant_id = $1 and node_id = $2",
        )
        .bind(env.alice.tenant_id())
        .bind(bad.id)
        .bind(model)
        .execute(&env.pool)
    };
    set_model("another-model").await.unwrap();
    env.start(IndexRunMode::RetryFailed).await;
    let status = env.finish(&env.deps).await;
    assert_eq!((status.nodes_total, status.nodes_failed), (1, 1));
    assert_eq!(
        status.last_error.as_deref(),
        Some("embedding_version_mismatch")
    );

    set_model("fake-model").await.unwrap();
    assert!(env.start(IndexRunMode::RetryFailed).await);
    let status = env.finish(&env.deps).await;
    assert_eq!((status.nodes_total, status.nodes_done), (1, 1));
    assert!(status.report.is_clean(), "{:?}", status.report);
    assert!(
        !env.start(IndexRunMode::RetryFailed).await,
        "失敗が無ければ始めない"
    );

    // やり直しを途中で止めても、残りは次のやり直しが引き継ぐ。
    let kept = Uuid::new_v4();
    sqlx::query(
        "update rag_index_run set phase = 'cancelled', only_nodes = array[$2, $3]::uuid[], \
             failed_nodes = array[$4]::uuid[], after_node = $2 \
         where id = (select max(id) from rag_index_run where tenant_id = $1) and tenant_id = $1",
    )
    .bind(env.alice.tenant_id())
    .bind(Uuid::nil())
    .bind(bad.id)
    .bind(kept)
    .execute(&env.pool)
    .await
    .unwrap();
    let failed = admin::failed_nodes(&env.pool, Some(env.alice.tenant()))
        .await
        .unwrap();
    assert_eq!(failed[0].nodes, vec![kept, bad.id]);

    env.start(IndexRunMode::Rebuild).await;
    let cancelled = admin::cancel(&env.pool, Some(env.alice.tenant()))
        .await
        .unwrap();
    assert_eq!(cancelled, 1);
    assert_eq!(env.step(&env.deps).await.unwrap(), StepOutcome::Idle);
    assert_eq!(env.status().await.phase, "cancelled");
}

/// 索引を読めないテナントの突き合わせは、間をあけてやり直し、続けば失敗として終わる（ほかのテナントを止め続けない）。
#[tokio::test]
async fn verify_gives_up_when_the_index_cannot_be_read() {
    let Some(env) = setup().await else { return };
    env.write(&env.alice, "a.txt", "本文").await;
    env.drain(&env.alice).await;
    std::fs::write(
        env.dir.path().join(env.alice.tenant_id()).join("meta.json"),
        "壊れた索引",
    )
    .unwrap();
    let deps = env.restarted(Arc::new(FakeEmbedder), true);
    env.start(IndexRunMode::Verify).await;
    for attempt in 1..=5 {
        assert!(env.step(&deps).await.is_err());
        let status = env.status().await;
        assert_eq!(status.last_error.as_deref(), Some("fulltext"));
        assert_eq!(status.is_active(), attempt < 5);
        assert_eq!(
            env.step(&deps).await.unwrap(),
            StepOutcome::Idle,
            "すぐにはやり直さない"
        );
        env.skip_backoff().await;
    }
    assert_eq!(env.status().await.phase, "failed");
}

/// Postgres に文書が 1 件も無くても、全体の突き合わせは索引にだけ残ったテナントを見つける。全体の作り直しも、全テナントを
/// 1 つのまとまりで始める。
#[tokio::test]
async fn verify_all_finds_leftovers_even_when_postgres_is_empty() {
    let Some(env) = setup().await else { return };
    // 共有のデータベースにはほかのテストの文書があるので、空のデータベースを作って使う。
    let name = format!("shiki_index_run_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("create database {name}"))
        .execute(&env.pool)
        .await
        .unwrap();
    let options = (*env.pool.connect_options()).clone().database(&name);
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    let deps = Arc::new(PipelineDeps {
        pool: pool.clone(),
        config: config(),
        parser: Arc::clone(&env.parser) as _,
        embedder: Arc::new(FakeEmbedder),
        vector: Arc::clone(&env.vector) as _,
        fulltext: Arc::clone(&env.deps.fulltext),
        indexer_storage: Arc::new(IndexerStorage::new(
            pool.clone(),
            Arc::clone(&env.object_store),
        )),
    });
    env.vector
        .upsert(
            &env.alice,
            &[ChunkPoint {
                chunk_id: Uuid::new_v4(),
                node_id: Uuid::new_v4(),
                version: 1,
                vector: fake_vector("x"),
                authz_tags: vec![],
            }],
        )
        .await
        .unwrap();

    let (_, started) = admin::start(&pool, IndexRunMode::Rebuild, None, "operator")
        .await
        .unwrap();
    assert!(started.is_empty(), "作り直すものは無い");
    let (batch, _) = admin::start(&pool, IndexRunMode::Verify, None, "operator")
        .await
        .unwrap();
    while index_run::step_once(&deps).await.unwrap() == StepOutcome::Advanced {}
    let rows = admin::batch_status(&pool, batch).await.unwrap();
    assert!(rows.iter().all(|r| r.phase == "done"));
    let left = rows
        .iter()
        .find(|r| r.tenant_id == env.alice.tenant_id())
        .expect("索引にだけ残ったテナント");
    assert_eq!(left.report.indexes[VECTOR].surplus, 1);

    // 索引にだけ残るテナントのほかに、文書のあるテナントがあれば、そのテナントから始まる。
    sqlx::query(
        "insert into rag_chunk (id, tenant_id, org, node_id, version, kind, ordinal, content, \
                                char_count, authz_tags) \
         select gen_random_uuid(), t, 'acme', gen_random_uuid(), 1, 'leaf', 0, 'x', 1, '{}' \
         from unnest(array['t-one', 't-two']) as t",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (_, started) = admin::start(&pool, IndexRunMode::Rebuild, None, "operator")
        .await
        .unwrap();
    assert_eq!(started, vec!["t-one", "t-two"]);

    drop(deps);
    pool.close().await;
    sqlx::query(&format!("drop database {name} with (force)"))
        .execute(&env.pool)
        .await
        .unwrap();
}
