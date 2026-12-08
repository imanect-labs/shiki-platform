//! 取りこぼし診断（`SearchService::diagnose`）の結合テスト。
//!
//! 実 Postgres のみ必要（`STORAGE_TEST_DATABASE_URL`）。authz は台本フェイク（ScriptedAuthz）で
//! 可読タグと deny を厳密に制御し、段階ごとに「そこで落ちる状況」を作って判定を確かめる:
//! 索引（未取り込み・失敗・モデル版不一致）／古い版／読める範囲／dense・keyword の圏外／融合／
//! rerank（下限・押し出し）／top_k／found（通常検索の同じ順位と一致）／読めない・存在しない・
//! 別 org が同じ NotFound／監査／検索の記録（rag_search_log）に残さない。

// テストコード: pedantic/安全系 lint は本番コードのみ厳格化する方針のため許容する。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::pedantic
)]

mod common;

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, ReadTupleKey,
    Relation, Subject,
};
use common::{fake_vector, test_ctx, FakeEmbedder, FakeReranker, FakeVectorStore, ScriptedAuthz};
use rag::fulltext::{FulltextDoc, FulltextIndex};
use rag::vector_store::{ChunkPoint, VectorStore};
use rag::{
    DiagnoseStage, QueryHashKey, RagConfig, RagError, SearchDiagnosis, SearchMode, SearchService,
    TantivyFulltext,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::audit::AuditRecorder;
use uuid::Uuid;

const MODEL: &str = "fake-model";
const QUERY: &str = "revenue report";

fn hash_key() -> QueryHashKey {
    QueryHashKey::try_from("0123456789abcdef0123456789abcdef".to_owned()).unwrap()
}

struct Env {
    pool: PgPool,
    ctx: AuthContext,
    vector: Arc<FakeVectorStore>,
    fulltext: Arc<TantivyFulltext>,
    folder_tag: String,
    _tmp: tempfile::TempDir,
}

async fn setup() -> Option<Env> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let ctx = test_ctx(&tenant, "alice");
    let tmp = tempfile::tempdir().unwrap();
    Some(Env {
        pool,
        folder_tag: ctx.ns().folder("shared").as_str().to_string(),
        ctx,
        vector: Arc::new(FakeVectorStore::default()),
        fulltext: Arc::new(TantivyFulltext::new(tmp.path())),
        _tmp: tmp,
    })
}

/// 可読フォルダは `shared` だけ、`denied` の file は OpenFGA で deny。
fn authz(env: &Env, denied: &[Uuid]) -> ScriptedAuthz {
    ScriptedAuthz {
        readable_folders: vec![env.folder_tag.clone()],
        readable_files: vec![],
        denied_files: denied
            .iter()
            .map(|id| env.ctx.ns().file(&id.to_string()).as_str().to_string())
            .collect::<HashSet<_>>(),
    }
}

fn config(rerank_pool: usize, over_fetch: usize, min_rerank_score: Option<f32>) -> RagConfig {
    RagConfig {
        enabled: true,
        rerank_pool,
        over_fetch_tags: over_fetch,
        min_rerank_score,
        embedding_model_version: MODEL.into(),
        query_hash_key: Some(hash_key()),
        ..RagConfig::default()
    }
}

fn service(env: &Env, authz: ScriptedAuthz, config: RagConfig) -> SearchService {
    SearchService::new(
        env.pool.clone(),
        config,
        Arc::new(FakeEmbedder),
        Arc::new(FakeReranker),
        Arc::clone(&env.vector) as _,
        Arc::clone(&env.fulltext) as _,
        Arc::new(authz),
        AuditRecorder::new(env.pool.clone()),
    )
}

/// 文書の作り方。
struct Doc<'a> {
    name: &'a str,
    /// dense のスコア（クエリベクトルとの内積）。
    weight: f32,
    /// チャンク本文（keyword の索引と FakeReranker の採点に使う）。
    content: &'a str,
    /// 構造タグのフォルダ（既定 `shared`）。
    folder_tag: Option<&'a str>,
    org: Option<&'a str>,
    /// 取り込みジョブの状態（None ならジョブなし）。
    job: Option<&'a str>,
    /// rag_chunk の埋め込みモデル版（None ならチャンクを作らない＝未取り込み）。
    model: Option<&'a str>,
}

impl<'a> Doc<'a> {
    fn new(name: &'a str, weight: f32, content: &'a str) -> Self {
        Doc {
            name,
            weight,
            content,
            folder_tag: None,
            org: None,
            job: Some("succeeded"),
            model: Some(MODEL),
        }
    }
}

/// node・取り込みジョブ・rag_chunk・ベクタ・全文索引を作る。
async fn seed(env: &Env, doc: Doc<'_>) -> Uuid {
    let ctx = &env.ctx;
    let org = doc.org.unwrap_or(ctx.org());
    let sha = format!("{:0>64}", Uuid::new_v4().simple().to_string());
    sqlx::query(
        "insert into blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount) \
         values ($1, $2, $3, 10, 'text/plain', $4, 1)",
    )
    .bind(ctx.tenant_id())
    .bind(org)
    .bind(&sha)
    .bind(format!("{}/{}/{}", ctx.tenant_id(), org, sha))
    .execute(&env.pool)
    .await
    .unwrap();
    let node_id: Uuid = sqlx::query_scalar(
        "insert into node (org, tenant_id, kind, name, blob_sha256, size_bytes, content_type, \
                           created_by, updated_by) \
         values ($1, $2, 'file', $3, $4, 10, 'text/plain', $5, $5) returning id",
    )
    .bind(org)
    .bind(ctx.tenant_id())
    .bind(doc.name)
    .bind(&sha)
    .bind(&ctx.principal().id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    if let Some(status) = doc.job {
        sqlx::query(
            "insert into rag_ingest_job (tenant_id, org, node_id, version, op, status, last_error) \
             values ($1, $2, $3, 1, 'upsert', $4, $5)",
        )
        .bind(ctx.tenant_id())
        .bind(org)
        .bind(node_id)
        .bind(status)
        .bind((status == "failed").then_some("parse_failed"))
        .execute(&env.pool)
        .await
        .unwrap();
    }
    let Some(model) = doc.model else {
        return node_id;
    };
    let chunk_id = Uuid::new_v5(&node_id, b"leaf-0");
    let tags = vec![
        ctx.ns().file(&node_id.to_string()).as_str().to_string(),
        doc.folder_tag.unwrap_or(&env.folder_tag).to_string(),
    ];
    sqlx::query(
        "insert into rag_chunk \
             (id, tenant_id, org, node_id, version, parent_id, kind, ordinal, page, heading_path, \
              content, char_count, authz_tags, embedding_model_version) \
         values ($1, $2, $3, $4, 1, null, 'leaf', 0, 1, '{}', $5, 10, $6, $7)",
    )
    .bind(chunk_id)
    .bind(ctx.tenant_id())
    .bind(org)
    .bind(node_id)
    .bind(doc.content)
    .bind(&tags)
    .bind(model)
    .execute(&env.pool)
    .await
    .unwrap();
    let query_vec = fake_vector(QUERY);
    env.vector
        .upsert(
            ctx,
            &[ChunkPoint {
                chunk_id,
                node_id,
                version: 1,
                vector: query_vec.iter().map(|x| x * doc.weight).collect(),
                authz_tags: tags.clone(),
            }],
        )
        .await
        .unwrap();
    env.fulltext
        .replace_node(
            ctx,
            node_id,
            &[FulltextDoc {
                chunk_id,
                node_id,
                version: 1,
                text: doc.content,
                authz_tags: &tags,
            }],
        )
        .unwrap();
    node_id
}

async fn diagnose(
    svc: &SearchService,
    env: &Env,
    file: Uuid,
    top_k: u32,
    mode: SearchMode,
) -> Result<SearchDiagnosis, RagError> {
    svc.diagnose(&env.ctx, QUERY, file, Some(top_k), mode, Some("trace-diag"))
        .await
}

#[tokio::test]
async fn index_stage_for_missing_failed_and_stale_model() {
    let Some(env) = setup().await else { return };
    let svc = service(&env, authz(&env, &[]), config(4, 2, None));

    // ジョブもチャンクも無い（未取り込み）。
    let none = seed(
        &env,
        Doc {
            job: None,
            model: None,
            ..Doc::new("none", 0.9, "revenue report")
        },
    )
    .await;
    let d = diagnose(&svc, &env, none, 3, SearchMode::Hybrid)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Index);
    assert_eq!(d.index.job_status, None);
    assert_eq!(d.index.chunk_count, 0);
    assert!(
        d.readable.is_none() && d.dense.is_none(),
        "索引で落ちたら検索は回さない"
    );

    // 取り込みが失敗した。
    let failed = seed(
        &env,
        Doc {
            job: Some("failed"),
            model: None,
            ..Doc::new("failed", 0.9, "revenue report")
        },
    )
    .await;
    let d = diagnose(&svc, &env, failed, 3, SearchMode::Hybrid)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Index);
    assert_eq!(d.index.job_status.as_deref(), Some("failed"));
    assert!(d.index.job_has_error);

    // 埋め込みモデル版が現行設定と違う（旧版の索引のまま）。dense 単独では索引落ち。
    // 本番の Qdrant はモデル版ごとに別のコレクションなので、旧モデルのベクタは現行の検索に
    // 出ない。フェイクでもベクタを消してそれを再現する。
    let stale = seed(
        &env,
        Doc {
            model: Some("old-model"),
            ..Doc::new("stale", 0.9, "revenue report")
        },
    )
    .await;
    env.vector.delete_node(&env.ctx, stale).await.unwrap();
    let d = diagnose(&svc, &env, stale, 3, SearchMode::Dense)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Index);
    assert_eq!(d.index.chunk_count, 1);
    assert_eq!(
        d.index.embedding_model_versions,
        vec!["old-model".to_string()]
    );
    assert!(!d.index.model_matches);

    // keyword は埋め込みを使わないので、keyword 単独では通常検索に出る（索引落ちにしない）。
    let d = diagnose(&svc, &env, stale, 3, SearchMode::Keyword)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Found);
    assert!(
        !d.index.model_matches,
        "不一致そのものは索引の情報として返す"
    );
    let output = svc
        .search(&env.ctx, QUERY, Some(3), SearchMode::Keyword, None, None)
        .await
        .unwrap();
    assert!(output.results.iter().any(|r| r.file_id == stale));
}

#[tokio::test]
async fn found_wins_over_index_record_when_actually_returned() {
    let Some(env) = setup().await else { return };
    let svc = service(&env, authz(&env, &[]), config(4, 2, None));
    // rag_chunk の記録は旧モデル版だが、現行の索引にはベクタがある（shadow index の切替中など）。
    // 実際に dense の結果に出るので、索引落ちではなく found を返す。
    let file = seed(
        &env,
        Doc {
            model: Some("old-model"),
            ..Doc::new("shadow", 0.9, "revenue report")
        },
    )
    .await;
    let d = diagnose(&svc, &env, file, 3, SearchMode::Dense)
        .await
        .unwrap();
    assert!(!d.index.model_matches);
    assert_eq!(d.dropped_at, DiagnoseStage::Found);
    let output = svc
        .search(&env.ctx, QUERY, Some(3), SearchMode::Dense, None, None)
        .await
        .unwrap();
    assert_eq!(
        output.results.iter().position(|r| r.file_id == file),
        d.final_rank.map(|r| r as usize - 1),
        "診断の順位が通常検索と一致する"
    );
}

#[tokio::test]
async fn readable_stage_when_outside_readable_tags() {
    let Some(env) = setup().await else { return };
    let other_folder = env.ctx.ns().folder("other").as_str().to_string();
    let svc = service(&env, authz(&env, &[]), config(4, 2, None));
    let outside = seed(
        &env,
        Doc {
            folder_tag: Some(&other_folder),
            ..Doc::new("outside", 0.9, "revenue report")
        },
    )
    .await;
    let d = diagnose(&svc, &env, outside, 3, SearchMode::Hybrid)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Readable);
    let readable = d.readable.unwrap();
    assert_eq!(readable.prefilter_mode, "tags");
    assert!(!readable.in_readable_tags);
}

#[tokio::test]
async fn dense_stage_reports_out_of_range_with_supplemented_score() {
    let Some(env) = setup().await else { return };
    // pool_target = max(top_k=1, rerank_pool=1) = 1・over_fetch=1 → fetch_k=1。1 ラウンド目で
    // 上位 1 件が許可されて打ち切るので、2 位以下は dense の候補に入らない。
    let svc = service(&env, authz(&env, &[]), config(1, 1, None));
    seed(&env, Doc::new("top", 0.9, "revenue report")).await;
    seed(&env, Doc::new("second", 0.8, "revenue report")).await;
    let target = seed(&env, Doc::new("target", 0.3, "revenue report")).await;

    let d = diagnose(&svc, &env, target, 1, SearchMode::Dense)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Dense);
    let dense = d.dense.unwrap();
    assert_eq!(dense.rank, None, "圏外");
    assert_eq!(dense.round, None);
    let score = dense.score.expect("文書に絞った同じ検索でスコアを補う");
    assert!((score - 0.3).abs() < 1e-3, "最良チャンクのスコア: {score}");
    assert!(d.keyword.is_none(), "dense 単独では keyword を見ない");
}

#[tokio::test]
async fn keyword_stage_reports_out_of_range_with_supplemented_score() {
    let Some(env) = setup().await else { return };
    let svc = service(&env, authz(&env, &[]), config(1, 1, None));
    seed(
        &env,
        Doc::new("dense-a", 0.9, "revenue revenue revenue report report"),
    )
    .await;
    seed(
        &env,
        Doc::new("dense-b", 0.8, "revenue revenue report report"),
    )
    .await;
    let target = seed(
        &env,
        Doc::new(
            "target",
            0.1,
            "an unrelated long memo about many other topics that mentions revenue once \
             alongside budgets schedules hiring travel office supplies and more",
        ),
    )
    .await;

    let d = diagnose(&svc, &env, target, 1, SearchMode::Keyword)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Keyword);
    let keyword = d.keyword.unwrap();
    assert_eq!(keyword.rank, None, "圏外");
    assert!(
        keyword.score.is_some_and(|s| s > 0.0),
        "BM25 のスコアを補う: {keyword:?}"
    );
    assert!(d.dense.is_none(), "keyword 単独では dense を見ない");
}

#[tokio::test]
async fn fusion_stage_when_below_rerank_pool() {
    let Some(env) = setup().await else { return };
    // fetch_k = 1 × 2 = 2 → 2 件とも候補に入るが、rerank プールは 1 件に切り詰める。
    let svc = service(&env, authz(&env, &[]), config(1, 2, None));
    seed(&env, Doc::new("top", 0.9, "revenue report")).await;
    let target = seed(&env, Doc::new("target", 0.5, "revenue report")).await;

    let d = diagnose(&svc, &env, target, 1, SearchMode::Dense)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Fusion);
    let dense = d.dense.unwrap();
    assert_eq!((dense.round, dense.rank), (Some(1), Some(2)));
    assert_eq!(d.post_filter_allowed, Some(true));
    let fusion = d.fusion.unwrap();
    assert_eq!((fusion.rank, fusion.pool_limit), (Some(2), 1));
}

#[tokio::test]
async fn rerank_stage_when_below_min_score() {
    let Some(env) = setup().await else { return };
    // FakeReranker はクエリとの共通文字数で採点する。target の本文はクエリの文字を含まない。
    let svc = service(&env, authz(&env, &[]), config(4, 2, Some(3.0)));
    seed(&env, Doc::new("top", 0.9, "revenue report")).await;
    let target = seed(&env, Doc::new("target", 0.8, "xyz")).await;

    let d = diagnose(&svc, &env, target, 3, SearchMode::Dense)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Rerank);
    let rerank = d.rerank.unwrap();
    assert_eq!(rerank.score, Some(0.0));
    assert_eq!(rerank.min_score, Some(3.0));
    assert_eq!(d.final_rank, None);
}

#[tokio::test]
async fn top_k_stage_and_found_match_normal_search() {
    let Some(env) = setup().await else { return };
    let svc = service(&env, authz(&env, &[]), config(4, 2, None));
    // rerank の採点（共通文字数）: a > b > c。
    let a = seed(&env, Doc::new("a", 0.5, "revenue report")).await;
    let b = seed(&env, Doc::new("b", 0.9, "revenue")).await;
    let c = seed(&env, Doc::new("c", 0.7, "rep")).await;

    // top_k=1: b は融合 1 位（dense 1 位）だが rerank で 2 位へ押し出された。
    let d = diagnose(&svc, &env, b, 1, SearchMode::Hybrid)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::RerankDemoted);
    assert_eq!(d.fusion.as_ref().and_then(|f| f.rank), Some(1));
    assert_eq!(d.final_rank, Some(2));

    // top_k=1: c は融合の時点で top_k の外 → top_k で切られた。
    let d = diagnose(&svc, &env, c, 1, SearchMode::Hybrid)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::TopK);
    assert!(d
        .fusion
        .as_ref()
        .and_then(|f| f.rank)
        .is_some_and(|r| r > 1));
    assert!(d.final_rank.is_some_and(|r| r > 1));

    // top_k=3 なら全部出る。診断の「found・順位 n」は通常検索の n 番目と一致する。
    let output = svc
        .search(&env.ctx, QUERY, Some(3), SearchMode::Hybrid, None, None)
        .await
        .unwrap();
    let files: Vec<Uuid> = output.results.iter().map(|r| r.file_id).collect();
    assert_eq!(files.len(), 3);
    for file in [a, b, c] {
        let d = diagnose(&svc, &env, file, 3, SearchMode::Hybrid)
            .await
            .unwrap();
        assert_eq!(d.dropped_at, DiagnoseStage::Found);
        let n = d.final_rank.unwrap() as usize;
        assert_eq!(
            files[n - 1],
            file,
            "診断の順位 {n} と通常検索の結果が一致する"
        );
    }
}

/// 内容の版を 1 つ進める（upload と同じく node.version と node_version を進める）。索引の
/// チャンクは版 1 のまま＝新しい内容の取り込みが失敗・未完了。
async fn update_content(env: &Env, file: Uuid) {
    sqlx::query(
        "with n as (update node set version = version + 1 where id = $1 \
                    returning id, version, org, tenant_id, blob_sha256, size_bytes, content_type) \
         insert into node_version \
             (node_id, version, org, tenant_id, blob_sha256, size_bytes, content_type, author) \
         select id, version, org, tenant_id, blob_sha256, size_bytes, content_type, 'alice' from n",
    )
    .bind(file)
    .execute(&env.pool)
    .await
    .unwrap();
}

/// rename / move（node.version だけ進み、内容の版は増えない・再チャンクもしない）。
async fn rename(env: &Env, file: Uuid) {
    sqlx::query("update node set version = version + 1, name = name || '-renamed' where id = $1")
        .bind(file)
        .execute(&env.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn stale_version_unless_found() {
    let Some(env) = setup().await else { return };
    // dense_stage と同じ設定: 2 位以下は dense の候補に入らない。
    let svc = service(&env, authz(&env, &[]), config(1, 1, None));
    let top = seed(&env, Doc::new("top", 0.9, "revenue report")).await;
    let target = seed(&env, Doc::new("target", 0.3, "revenue report")).await;
    update_content(&env, top).await;
    update_content(&env, target).await;

    // 旧版のまま出なかった → 古い版（dense の圏外より優先）。
    let d = diagnose(&svc, &env, target, 1, SearchMode::Dense)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::StaleVersion);
    assert_eq!(
        (d.index.indexed_version, d.index.content_version),
        (Some(1), Some(2))
    );
    assert_eq!(
        d.dense.as_ref().and_then(|r| r.rank),
        None,
        "段階の記録は返す"
    );

    // 旧版のままでも実際に結果に出ていれば found。
    let d = diagnose(&svc, &env, top, 1, SearchMode::Dense)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Found);
    assert_eq!(d.final_rank, Some(1));

    // rename / move だけで版が進んだ文書は、内容が最新なので古い版にしない（本来の段階を返す）。
    let renamed = seed(&env, Doc::new("renamed", 0.2, "revenue report")).await;
    update_content(&env, renamed).await;
    sqlx::query("update rag_chunk set version = 2 where node_id = $1")
        .bind(renamed)
        .execute(&env.pool)
        .await
        .unwrap();
    rename(&env, renamed).await;
    rename(&env, renamed).await;
    let d = diagnose(&svc, &env, renamed, 1, SearchMode::Dense)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Dense);
    assert_eq!(
        (d.index.indexed_version, d.index.content_version),
        (Some(2), Some(2))
    );

    // 新旧のチャンクが混在する途中の索引（新しい版の一部だけ書かれた）も古い版。
    let mixed = seed(&env, Doc::new("mixed", 0.05, "revenue report")).await;
    update_content(&env, mixed).await;
    sqlx::query(
        "insert into rag_chunk (id, tenant_id, org, node_id, version, parent_id, kind, ordinal, \
             page, heading_path, content, char_count, authz_tags, embedding_model_version) \
         select gen_random_uuid(), tenant_id, org, node_id, 2, null, kind, 1, page, heading_path, \
                content, char_count, authz_tags, embedding_model_version \
         from rag_chunk where node_id = $1",
    )
    .bind(mixed)
    .execute(&env.pool)
    .await
    .unwrap();
    let d = diagnose(&svc, &env, mixed, 1, SearchMode::Dense)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::StaleVersion);
    assert_eq!(
        (
            d.index.chunk_count,
            d.index.indexed_version,
            d.index.content_version
        ),
        (2, Some(1), Some(2))
    );

    // 内容の版の記録が無い文書は判定しない。
    let unknown = seed(&env, Doc::new("unknown", 0.1, "revenue report")).await;
    rename(&env, unknown).await;
    let d = diagnose(&svc, &env, unknown, 1, SearchMode::Dense)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Dense);
    assert_eq!(d.index.content_version, None);
}

#[tokio::test]
async fn diagnose_is_not_recorded_as_search() {
    let Some(env) = setup().await else { return };
    let svc = service(&env, authz(&env, &[]), config(4, 2, None));
    let file = seed(&env, Doc::new("doc", 0.9, "revenue report")).await;
    let d = diagnose(&svc, &env, file, 3, SearchMode::Hybrid)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Found);

    // 通常の検索は記録される。記録は 1 本の書き手が順に書くので、通常の検索の行（trace_id で
    // 見分ける）が見えた時点で、先に走った診断の行も（書かれていれば）見えている。
    let trace = "0123456789abcdef0123456789abcdef";
    svc.search(
        &env.ctx,
        QUERY,
        Some(3),
        SearchMode::Hybrid,
        None,
        Some(trace),
    )
    .await
    .unwrap();
    let mut seen = false;
    for _ in 0..100 {
        seen = sqlx::query_scalar(
            "select exists(select 1 from rag_search_log where tenant_id = $1 and trace_id = $2)",
        )
        .bind(env.ctx.tenant_id())
        .bind(trace)
        .fetch_one(&env.pool)
        .await
        .unwrap();
        if seen {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(seen, "通常の検索は記録される");
    let rows: i64 = sqlx::query_scalar("select count(*) from rag_search_log where tenant_id = $1")
        .bind(env.ctx.tenant_id())
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(rows, 1, "診断は検索の記録に残さず、通常の検索の 1 行だけ");
}

#[tokio::test]
async fn unreadable_missing_and_cross_org_are_the_same_not_found() {
    let Some(env) = setup().await else { return };
    let denied = seed(&env, Doc::new("denied", 0.9, "revenue report")).await;
    let cross_org = seed(
        &env,
        Doc {
            org: Some("other-org"),
            ..Doc::new("cross-org", 0.9, "revenue report")
        },
    )
    .await;
    let svc = service(&env, authz(&env, &[denied]), config(4, 2, None));

    let mut errors = Vec::new();
    for file in [denied, Uuid::new_v4(), cross_org] {
        let err = diagnose(&svc, &env, file, 3, SearchMode::Hybrid)
            .await
            .expect_err("読めない・存在しない・別 org は NotFound");
        assert!(matches!(err, RagError::NotFound), "{err:?}");
        errors.push((format!("{err}"), format!("{err:?}")));
    }
    assert!(
        errors.windows(2).all(|w| w[0] == w[1]),
        "応答で区別できない: {errors:?}"
    );

    // 見つからなかった診断も deny として監査に残る（段階なし）。
    let denies: i64 = sqlx::query_scalar(
        "select count(*) from audit_log where tenant_id = $1 and action = 'rag.diagnose' \
           and decision = 'deny' and metadata->'dropped_at' = 'null'::jsonb",
    )
    .bind(env.ctx.tenant_id())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(denies, 3);
}

#[tokio::test]
async fn audit_records_diagnose_without_content() {
    let Some(env) = setup().await else { return };
    let svc = service(&env, authz(&env, &[]), config(4, 2, None));
    let secret = "revenue report confidential body";
    let file = seed(&env, Doc::new("doc", 0.9, secret)).await;

    let d = diagnose(&svc, &env, file, 3, SearchMode::Hybrid)
        .await
        .unwrap();
    assert_eq!(d.dropped_at, DiagnoseStage::Found);
    // 応答に本文が無い。
    let body = serde_json::to_string(&d).unwrap();
    assert!(!body.contains("confidential"), "本文を返さない: {body}");

    let (metadata, trace_id, object_id): (serde_json::Value, Option<String>, String) =
        sqlx::query_as(
            "select metadata, trace_id, object_id from audit_log \
             where tenant_id = $1 and action = 'rag.diagnose' and decision = 'allow' \
             order by id desc limit 1",
        )
        .bind(env.ctx.tenant_id())
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(trace_id.as_deref(), Some("trace-diag"));
    assert_eq!(object_id, file.to_string());
    assert_eq!(metadata["file_id"], serde_json::json!(file));
    assert_eq!(metadata["dropped_at"], "found");
    assert_eq!(
        metadata["query_hmac"],
        hash_key().digest(env.ctx.tenant_id(), QUERY)
    );
    assert!(!metadata.to_string().contains("confidential"));

    // 診断は引用ではないので rag.search の引用監査を残さない。
    let searches: i64 = sqlx::query_scalar(
        "select count(*) from audit_log where tenant_id = $1 and action = 'rag.search'",
    )
    .bind(env.ctx.tenant_id())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(searches, 0);
}

/// file の check を先頭 `allowed_checks` 回だけ台本どおりに答え、その後は deny する（検索中の剥奪）。
/// `fail_list` なら可読集合の算出（ListObjects）を失敗させる（検索の途中失敗）。
struct FlakyAuthz {
    inner: ScriptedAuthz,
    allowed_checks: AtomicUsize,
    fail_list: bool,
    /// check そのものを失敗させる（OpenFGA に届かない）。
    fail_check: bool,
}

#[async_trait]
impl AuthzClient for FlakyAuthz {
    async fn check(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
        consistency: Consistency,
    ) -> Result<bool, AuthzError> {
        if self.fail_check {
            return Err(AuthzError::Unexpected {
                status: 503,
                body: "unavailable".into(),
            });
        }
        let remaining = self.allowed_checks.load(Ordering::SeqCst);
        if remaining == 0 {
            return Ok(false);
        }
        self.allowed_checks.store(remaining - 1, Ordering::SeqCst);
        self.inner
            .check(subject, relation, object, consistency)
            .await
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
        if self.fail_list {
            return Err(AuthzError::Unexpected {
                status: 503,
                body: "unavailable".into(),
            });
        }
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

fn flaky_service(
    env: &Env,
    allowed_checks: usize,
    fail_list: bool,
    fail_check: bool,
) -> SearchService {
    SearchService::new(
        env.pool.clone(),
        config(4, 2, None),
        Arc::new(FakeEmbedder),
        Arc::new(FakeReranker),
        Arc::clone(&env.vector) as _,
        Arc::clone(&env.fulltext) as _,
        Arc::new(FlakyAuthz {
            inner: authz(env, &[]),
            allowed_checks: AtomicUsize::new(allowed_checks),
            fail_list,
            fail_check,
        }),
        AuditRecorder::new(env.pool.clone()),
    )
}

async fn last_diagnose_audit(env: &Env) -> (String, serde_json::Value) {
    sqlx::query_as(
        "select decision, metadata from audit_log \
         where tenant_id = $1 and action = 'rag.diagnose' order by id desc limit 1",
    )
    .bind(env.ctx.tenant_id())
    .fetch_one(&env.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn revoked_during_search_is_not_found_without_details() {
    let Some(env) = setup().await else { return };
    let file = seed(&env, Doc::new("doc", 0.9, "revenue report")).await;
    // 冒頭の判定（1 回目の check）は許可、検索中の post-filter（2 回目）で剥奪済み → deny。
    let svc = flaky_service(&env, 1, false, false);
    let err = diagnose(&svc, &env, file, 3, SearchMode::Hybrid)
        .await
        .expect_err("検索中に剥奪されたら順位・スコアを返さない");
    assert!(matches!(err, RagError::NotFound), "{err:?}");
    let (decision, metadata) = last_diagnose_audit(&env).await;
    assert_eq!(decision, "deny");
    assert_eq!(metadata["dropped_at"], serde_json::Value::Null);
}

#[tokio::test]
async fn index_drop_is_returned_even_if_search_fails() {
    let Some(env) = setup().await else { return };
    // 記録の上で dense の索引落ち（モデル版の不一致）。検索（可読集合の算出）は失敗する。
    let file = seed(
        &env,
        Doc {
            model: Some("old-model"),
            ..Doc::new("doc", 0.9, "revenue report")
        },
    )
    .await;
    let svc = flaky_service(&env, usize::MAX, true, false);
    let d = diagnose(&svc, &env, file, 3, SearchMode::Dense)
        .await
        .expect("索引落ちが記録から分かるなら、検索の失敗で診断を失敗させない");
    assert_eq!(d.dropped_at, DiagnoseStage::Index);
    assert!(
        d.readable.is_none() && d.dense.is_none(),
        "検索の記録は無い"
    );

    // 索引を通る文書では、検索の失敗はそのまま返す（従来どおり）。
    let ok = seed(&env, Doc::new("ok", 0.9, "revenue report")).await;
    let err = diagnose(&svc, &env, ok, 3, SearchMode::Dense)
        .await
        .expect_err("検索の失敗");
    assert!(matches!(err, RagError::Authz(_)), "{err:?}");
}

#[tokio::test]
async fn failed_diagnose_is_still_audited() {
    let Some(env) = setup().await else { return };
    let file = seed(&env, Doc::new("doc", 0.9, "revenue report")).await;
    // 冒頭の判定は通るが、検索の可読集合の算出（ListObjects）が失敗する。
    let svc = flaky_service(&env, usize::MAX, true, false);
    let err = diagnose(&svc, &env, file, 3, SearchMode::Hybrid)
        .await
        .expect_err("検索の失敗はそのまま返す");
    assert!(matches!(err, RagError::Authz(_)), "{err:?}");
    let (decision, metadata) = last_diagnose_audit(&env).await;
    assert_eq!(decision, "allow");
    assert_eq!(metadata["failed"], true);
    assert_eq!(metadata["dropped_at"], serde_json::Value::Null);
    assert_eq!(metadata["file_id"], serde_json::json!(file));
}

#[tokio::test]
async fn revoked_after_index_drop_returns_no_index_details() {
    let Some(env) = setup().await else { return };
    // 未取り込み（索引で落ちる）文書。冒頭の判定は許可、検索後の確かめ直しで剥奪済み。
    let file = seed(
        &env,
        Doc {
            job: Some("failed"),
            model: None,
            ..Doc::new("doc", 0.9, "revenue report")
        },
    )
    .await;
    let svc = flaky_service(&env, 1, false, false);
    let err = diagnose(&svc, &env, file, 3, SearchMode::Hybrid)
        .await
        .expect_err("剥奪されたら索引の情報も返さない");
    assert!(matches!(err, RagError::NotFound), "{err:?}");
    let (decision, _) = last_diagnose_audit(&env).await;
    assert_eq!(decision, "deny");
}

#[tokio::test]
async fn authz_error_is_audited_as_deny() {
    let Some(env) = setup().await else { return };
    let file = seed(&env, Doc::new("doc", 0.9, "revenue report")).await;
    // 冒頭の認可判定そのものが失敗する（OpenFGA に届かない）。
    let svc = flaky_service(&env, usize::MAX, false, true);
    let err = diagnose(&svc, &env, file, 3, SearchMode::Hybrid)
        .await
        .expect_err("認可判定の失敗はそのまま返す");
    assert!(matches!(err, RagError::Authz(_)), "{err:?}");
    let (decision, metadata) = last_diagnose_audit(&env).await;
    assert_eq!(
        decision, "deny",
        "認可を確かめられていないので許可として残さない"
    );
    assert_eq!(metadata["failed"], true);
}
