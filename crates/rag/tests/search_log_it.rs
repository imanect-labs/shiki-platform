//! 検索 1 回ごとの記録（`rag_search_log`・migration 0125）の結合テスト。
//!
//! 実 Postgres のみ必要（`STORAGE_TEST_DATABASE_URL`・未設定なら skip）。authz は台本フェイク。
//!
//! 検証:
//! - 検索 1 回で 1 行残り、段階の件数・trace_id・thread/message id・呼び出し元が入る
//! - 検索の文言・本文を置ける列が無い（文字列の列は固定の語彙か、サーバが振る識別子だけ）
//! - 0 件の検索に、件数から導いた理由が付く（権限・候補なし・絞り込みの交差が空・スコア下限）
//! - 記録の書き込みに失敗しても検索結果は返る
//! - 他テナント・他 org の行は読めない
//! - 保持期間を過ぎた行・消去したテナントの行は消える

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
use std::sync::Arc;
use std::time::Duration;

use authz::AuthContext;
use common::{
    fake_vector, test_ctx, test_ctx_org, FakeEmbedder, FakeReranker, FakeVectorStore, ScriptedAuthz,
};
use rag::vector_store::{ChunkPoint, VectorStore};
use rag::{
    AuditTrail, RagConfig, SearchCaller, SearchLog, SearchLogRow, SearchMode, SearchScope,
    SearchService, TantivyFulltext,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::audit::AuditRecorder;
use uuid::Uuid;

const QUERY: &str = "四半期売上の見通し";

struct Env {
    pool: PgPool,
    ctx: AuthContext,
    folder_tag: String,
    vector: Arc<FakeVectorStore>,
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
    let folder_tag = ctx.ns().folder("shared").as_str().to_string();
    Some(Env {
        pool,
        ctx,
        folder_tag,
        vector: Arc::new(FakeVectorStore::default()),
        _tmp: tempfile::tempdir().unwrap(),
    })
}

fn readable(env: &Env, denied: &[Uuid]) -> ScriptedAuthz {
    ScriptedAuthz {
        readable_folders: vec![env.folder_tag.clone()],
        readable_files: vec![],
        denied_files: denied
            .iter()
            .map(|id| env.ctx.ns().file(&id.to_string()).as_str().to_string())
            .collect::<HashSet<_>>(),
    }
}

fn service(env: &Env, authz: ScriptedAuthz, config: RagConfig) -> SearchService {
    SearchService::new(
        env.pool.clone(),
        RagConfig {
            enabled: true,
            ..config
        },
        Arc::new(FakeEmbedder),
        Arc::new(FakeReranker),
        Arc::clone(&env.vector) as _,
        Arc::new(TantivyFulltext::new(env._tmp.path())),
        Arc::new(authz),
        AuditRecorder::new(env.pool.clone()),
    )
}

/// node＋rag_chunk 行を作り、クエリとの内積が `weight` のベクタを積む。
async fn seed(env: &Env, name: &str, weight: f32) -> Uuid {
    let ctx = &env.ctx;
    let sha = format!("{:0>64}", Uuid::new_v4().simple().to_string());
    sqlx::query(
        "insert into blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount) \
         values ($1, $2, $3, 10, 'text/plain', $4, 1)",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(&sha)
    .bind(format!("{}/{}/{}", ctx.tenant_id(), ctx.org(), sha))
    .execute(&env.pool)
    .await
    .unwrap();
    let node_id: Uuid = sqlx::query_scalar(
        "insert into node (org, tenant_id, kind, name, blob_sha256, size_bytes, content_type, \
                           created_by, updated_by) \
         values ($1, $2, 'file', $3, $4, 10, 'text/plain', $5, $5) returning id",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(name)
    .bind(&sha)
    .bind(&ctx.principal().id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    let chunk_id = Uuid::new_v5(&node_id, b"leaf-0");
    let tags = vec![
        ctx.ns().file(&node_id.to_string()).as_str().to_string(),
        env.folder_tag.clone(),
    ];
    sqlx::query(
        "insert into rag_chunk \
             (id, tenant_id, org, node_id, version, parent_id, kind, ordinal, page, heading_path, \
              content, char_count, authz_tags, embedding_model_version) \
         values ($1, $2, $3, $4, 1, null, 'leaf', 0, 1, '{}', $5, 10, $6, 'fake-model')",
    )
    .bind(chunk_id)
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(node_id)
    .bind(format!("{QUERY} 社外秘の本文 {name}"))
    .bind(&tags)
    .execute(&env.pool)
    .await
    .unwrap();
    env.vector
        .upsert(
            ctx,
            &[ChunkPoint {
                chunk_id,
                node_id,
                version: 1,
                vector: fake_vector(QUERY).iter().map(|x| x * weight).collect(),
                authz_tags: tags,
            }],
        )
        .await
        .unwrap();
    node_id
}

fn trace() -> String {
    Uuid::new_v4().simple().to_string()
}

/// 記録は別タスクで書かれるので、現れるまで待つ。
async fn wait_rows(env: &Env, ctx: &AuthContext, trace_id: &str) -> Vec<SearchLogRow> {
    let log = SearchLog::new(env.pool.clone());
    for _ in 0..100 {
        let rows = log.by_trace(ctx, trace_id).await.unwrap();
        if !rows.is_empty() {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("検索の記録が書かれなかった: {trace_id}");
}

#[tokio::test]
async fn one_search_writes_one_row_with_stage_counts_and_answer_ids() {
    let Some(env) = setup().await else { return };
    let a = seed(&env, "a", 0.9).await;
    let b = seed(&env, "b", 0.8).await;
    let denied = seed(&env, "denied", 0.95).await;
    let svc = service(&env, readable(&env, &[denied]), RagConfig::default());
    let (thread, message) = (Uuid::new_v4(), Uuid::new_v4());
    let trace_id = trace();

    let out = svc
        .search(
            &env.ctx,
            QUERY,
            Some(5),
            SearchMode::Dense,
            None,
            AuditTrail::for_answer(Some(&trace_id), thread, message)
                .with_caller(SearchCaller::ClassicRag),
        )
        .await
        .unwrap();
    assert_eq!(out.results.len(), 2);

    let rows = wait_rows(&env, &env.ctx, &trace_id).await;
    assert_eq!(rows.len(), 1, "検索 1 回で 1 行");
    let r = &rows[0];
    assert_eq!(r.principal, "alice");
    assert_eq!(r.trace_id.as_deref(), Some(trace_id.as_str()));
    assert_eq!(r.thread_id, Some(thread));
    assert_eq!(r.message_id, Some(message));
    assert_eq!(r.caller, "classic_rag");
    assert_eq!(r.mode, "dense");
    assert!(!r.scoped);
    assert_eq!(r.top_k, 5);
    assert_eq!(r.returned, 2);
    assert_eq!(r.prefilter_mode.as_deref(), Some("tags"));
    assert_eq!(r.readable_tags, 1);
    assert_eq!(r.dense_hits, 3);
    assert_eq!(r.keyword_hits, 0);
    assert_eq!(r.fused, 3);
    assert_eq!(r.authz_denied_chunks, 1);
    assert_eq!(r.authz_denied_files, 1);
    assert_eq!(r.reranked, 2);
    assert!(r.backfill_rounds >= 1);
    assert_eq!(r.result_node_ids.len(), 2);
    assert_eq!(
        r.result_node_ids.iter().copied().collect::<HashSet<_>>(),
        [a, b].into_iter().collect::<HashSet<_>>()
    );
    assert_eq!(
        r.result_chunk_ids,
        out.results.iter().map(|x| x.chunk_id).collect::<Vec<_>>(),
        "順位どおりに並ぶ"
    );
    assert_eq!(r.zero_reason, None);
}

#[tokio::test]
async fn query_and_content_are_not_stored_and_cannot_be() {
    let Some(env) = setup().await else { return };
    seed(&env, "a", 0.9).await;
    let svc = service(&env, readable(&env, &[]), RagConfig::default());
    let trace_id = trace();
    svc.search(
        &env.ctx,
        QUERY,
        None,
        SearchMode::Hybrid,
        None,
        Some(trace_id.as_str()),
    )
    .await
    .unwrap();
    wait_rows(&env, &env.ctx, &trace_id).await;

    // 行のどこにも検索語・本文が無い。
    let mut tx = storage::db_tenant::begin_tenant_tx(&env.pool, env.ctx.tenant())
        .await
        .unwrap();
    let json: String = sqlx::query_scalar(
        "select row_to_json(l)::text from rag_search_log l where tenant_id = $1 and trace_id = $2",
    )
    .bind(env.ctx.tenant_id())
    .bind(&trace_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(!json.contains("四半期"), "検索語・本文が残っている: {json}");
    assert!(!json.contains("社外秘"), "本文が残っている: {json}");

    // スキーマ上、文字列の列は境界・識別子・固定の語彙だけ（jsonb も無い）。
    let text_cols: HashSet<String> = sqlx::query_scalar(
        "select column_name::text from information_schema.columns \
         where table_name = 'rag_search_log' \
           and data_type in ('text', 'character varying', 'jsonb', 'json', 'bytea')",
    )
    .fetch_all(&env.pool)
    .await
    .unwrap()
    .into_iter()
    .collect();
    let expected: HashSet<String> = [
        "tenant_id",
        "org",
        "principal",
        "trace_id",
        "caller",
        "mode",
        "prefilter_mode",
        "zero_reason",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(text_cols, expected);
    // 固定の語彙の列に自由文は入らない（CHECK）。
    let mut tx = storage::db_tenant::begin_tenant_tx(&env.pool, env.ctx.tenant())
        .await
        .unwrap();
    let err = sqlx::query("update rag_search_log set zero_reason = $1 where trace_id = $2")
        .bind(QUERY)
        .bind(&trace_id)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("check"), "{err}");
}

async fn zero_reason_of(env: &Env, svc: &SearchService, config_note: &str) -> Option<String> {
    let trace_id = trace();
    let out = svc
        .search(
            &env.ctx,
            QUERY,
            Some(3),
            SearchMode::Dense,
            None,
            Some(trace_id.as_str()),
        )
        .await
        .unwrap();
    assert!(out.results.is_empty(), "{config_note}: 0 件のはず");
    let rows = wait_rows(env, &env.ctx, &trace_id).await;
    assert_eq!(rows[0].returned, 0);
    rows[0].zero_reason.clone()
}

#[tokio::test]
async fn zero_result_reasons_are_derived_from_counts() {
    let Some(env) = setup().await else { return };

    // 索引に候補が無い。
    let svc = service(&env, readable(&env, &[]), RagConfig::default());
    assert_eq!(
        zero_reason_of(&env, &svc, "候補なし").await.as_deref(),
        Some("no_candidates")
    );

    // 可読集合が空。
    let svc = service(
        &env,
        ScriptedAuthz {
            readable_folders: vec![],
            readable_files: vec![],
            denied_files: HashSet::new(),
        },
        RagConfig::default(),
    );
    assert_eq!(
        zero_reason_of(&env, &svc, "可読集合が空").await.as_deref(),
        Some("no_readable")
    );

    // 権限の post-filter で全部落ちる。
    let a = seed(&env, "a", 0.9).await;
    let svc = service(&env, readable(&env, &[a]), RagConfig::default());
    assert_eq!(
        zero_reason_of(&env, &svc, "権限で全部").await.as_deref(),
        Some("authz_denied_all")
    );

    // スコア下限で全部落ちる。
    let svc = service(
        &env,
        readable(&env, &[]),
        RagConfig {
            min_rerank_score: Some(1.0e9),
            ..RagConfig::default()
        },
    );
    assert_eq!(
        zero_reason_of(&env, &svc, "スコア下限").await.as_deref(),
        Some("below_min_score_all")
    );

    // 絞り込みの交差が空（検索しない）。
    let trace_id = trace();
    let base = SearchScope {
        folders: vec![Uuid::new_v4()],
        files: vec![],
    };
    let narrow = SearchScope {
        folders: vec![],
        files: vec![Uuid::new_v4()],
    };
    let out = svc
        .search_narrowed(
            &env.ctx,
            QUERY,
            None,
            SearchMode::Hybrid,
            Some(&base),
            &narrow,
            AuditTrail::from(Some(trace_id.as_str())).with_caller(SearchCaller::DocSearch),
        )
        .await
        .unwrap();
    assert!(out.results.is_empty());
    let rows = wait_rows(&env, &env.ctx, &trace_id).await;
    assert_eq!(rows[0].zero_reason.as_deref(), Some("narrow_empty"));
    assert_eq!(rows[0].caller, "doc_search");
    assert!(rows[0].scoped);
    assert_eq!(rows[0].prefilter_mode, None);
}

#[tokio::test]
async fn search_succeeds_when_the_log_write_fails() {
    let Some(env) = setup().await else { return };
    seed(&env, "a", 0.9).await;
    // 到達できない DB へ書かせる（接続は lazy なので、書き込みの時点で失敗する）。
    let broken = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
        .unwrap();
    let svc = service(&env, readable(&env, &[]), RagConfig::default())
        .with_search_log(SearchLog::new(broken.clone()));
    let trace_id = trace();
    let out = svc
        .search(
            &env.ctx,
            QUERY,
            None,
            SearchMode::Hybrid,
            None,
            Some(trace_id.as_str()),
        )
        .await
        .unwrap();
    assert_eq!(out.results.len(), 1, "記録が書けなくても検索結果は返る");
    // 書き込み自体は失敗している（同じ書き込み先へ直接書くとエラーになる）。
    let direct = SearchLog::new(broken)
        .write(
            &env.ctx,
            &rag::SearchLogEntry::new(
                &AuditTrail::from(Some(trace_id.as_str())),
                SearchMode::Hybrid,
                false,
                1,
                &out.debug,
                &out.results,
                false,
            ),
        )
        .await;
    assert!(direct.is_err());
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rows = SearchLog::new(env.pool.clone())
        .by_trace(&env.ctx, &trace_id)
        .await
        .unwrap();
    assert!(rows.is_empty());
}

#[tokio::test]
async fn other_tenant_and_other_org_cannot_read_rows() {
    let Some(env) = setup().await else { return };
    seed(&env, "a", 0.9).await;
    let svc = service(&env, readable(&env, &[]), RagConfig::default());
    let trace_id = trace();
    svc.search(
        &env.ctx,
        QUERY,
        None,
        SearchMode::Hybrid,
        None,
        AuditTrail::from(Some(trace_id.as_str())).with_caller(SearchCaller::Api),
    )
    .await
    .unwrap();
    let rows = wait_rows(&env, &env.ctx, &trace_id).await;
    assert_eq!(rows[0].caller, "api");

    let log = SearchLog::new(env.pool.clone());
    let other_tenant = test_ctx(&format!("t-{}", Uuid::new_v4().simple()), "alice");
    assert!(log
        .by_trace(&other_tenant, &trace_id)
        .await
        .unwrap()
        .is_empty());
    let other_org = test_ctx_org(env.ctx.tenant_id(), "alice", "other-org");
    assert!(log
        .by_trace(&other_org, &trace_id)
        .await
        .unwrap()
        .is_empty());
    // 同じ org の別の利用者にも、他人の記録は返さない。
    let bob = test_ctx(env.ctx.tenant_id(), "bob");
    assert!(log.by_trace(&bob, &trace_id).await.unwrap().is_empty());

    // RLS: 他テナントの文脈では、条件に tenant_id を書かなくても行が見えない（superuser は RLS を
    // 迂回するので、実行時のロール shiki_runtime に切り替えて確かめる）。
    let mut tx = storage::db_tenant::begin_tenant_tx(&env.pool, other_tenant.tenant())
        .await
        .unwrap();
    sqlx::query("set local role shiki_runtime")
        .execute(&mut *tx)
        .await
        .unwrap();
    let n: i64 = sqlx::query_scalar("select count(*) from rag_search_log where trace_id = $1")
        .bind(&trace_id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn retention_and_tenant_purge_remove_rows() {
    let Some(env) = setup().await else { return };
    let svc = service(&env, readable(&env, &[]), RagConfig::default());
    let (old, fresh) = (trace(), trace());
    for t in [&old, &fresh] {
        svc.search(
            &env.ctx,
            QUERY,
            None,
            SearchMode::Hybrid,
            None,
            Some(t.as_str()),
        )
        .await
        .unwrap();
        wait_rows(&env, &env.ctx, t).await;
    }
    // 片方を保持期間（tenant 行が無いので既定 365 日）より古くする。
    let mut tx = storage::db_tenant::begin_tenant_tx(&env.pool, env.ctx.tenant())
        .await
        .unwrap();
    sqlx::query(
        "update rag_search_log set created_at = now() - interval '400 days' where trace_id = $1",
    )
    .bind(&old)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let log = SearchLog::new(env.pool.clone());
    // sweep は全テナントが対象で、同じバイナリの他のテストの sweep が先にこの行を消すことがある。
    // 消した件数ではなく、古い行が消えて新しい行が残ったことで確かめる。
    log.sweep().await.unwrap();
    assert!(log.by_trace(&env.ctx, &old).await.unwrap().is_empty());
    assert_eq!(log.by_trace(&env.ctx, &fresh).await.unwrap().len(), 1);

    assert_eq!(log.purge_tenant(env.ctx.tenant_id()).await.unwrap(), 1);
    assert!(log.by_trace(&env.ctx, &fresh).await.unwrap().is_empty());
}

#[tokio::test]
async fn deleting_tenant_is_not_recorded_and_deleted_tenant_rows_are_swept() {
    let Some(env) = setup().await else { return };
    let svc = service(&env, readable(&env, &[]), RagConfig::default());
    let before = trace();
    svc.search(
        &env.ctx,
        QUERY,
        None,
        SearchMode::Hybrid,
        None,
        Some(before.as_str()),
    )
    .await
    .unwrap();
    wait_rows(&env, &env.ctx, &before).await;

    // 撤去を始めた（mark_deleting と同じ状態）テナントの検索は記録しない。
    sqlx::query(
        "insert into tenant (tenant_id, org, display_name, status) values ($1, $2, 'x', 'deleting')",
    )
    .bind(env.ctx.tenant_id())
    .bind(env.ctx.org())
    .execute(&env.pool)
    .await
    .unwrap();
    let after = trace();
    let out = svc
        .search(
            &env.ctx,
            QUERY,
            None,
            SearchMode::Hybrid,
            None,
            Some(after.as_str()),
        )
        .await
        .unwrap();
    let log = SearchLog::new(env.pool.clone());
    let direct = rag::SearchLogEntry::new(
        &AuditTrail::from(Some(after.as_str())),
        SearchMode::Hybrid,
        false,
        1,
        &out.debug,
        &out.results,
        false,
    );
    log.write(&env.ctx, &direct).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(log.by_trace(&env.ctx, &after).await.unwrap().is_empty());

    // 撤去済み（tombstone）のテナントの行は、保持期間に関わらず掃除で消える。
    sqlx::query("update tenant set status = 'deleted' where tenant_id = $1")
        .bind(env.ctx.tenant_id())
        .execute(&env.pool)
        .await
        .unwrap();
    log.sweep().await.unwrap();
    assert!(log.by_trace(&env.ctx, &before).await.unwrap().is_empty());
}

#[tokio::test]
async fn free_text_trace_id_is_not_stored() {
    let Some(env) = setup().await else { return };
    let svc = service(&env, readable(&env, &[]), RagConfig::default());
    let (thread, message) = (Uuid::new_v4(), Uuid::new_v4());
    svc.search(
        &env.ctx,
        QUERY,
        None,
        SearchMode::Hybrid,
        None,
        AuditTrail::for_answer(Some(QUERY), thread, message),
    )
    .await
    .unwrap();
    // 行は残るが trace_id は空（自由文は落とす）。
    let mut found = None;
    for _ in 0..100 {
        let mut tx = storage::db_tenant::begin_tenant_tx(&env.pool, env.ctx.tenant())
            .await
            .unwrap();
        found = sqlx::query_scalar::<_, Option<String>>(
            "select trace_id from rag_search_log where tenant_id = $1 and message_id = $2",
        )
        .bind(env.ctx.tenant_id())
        .bind(message)
        .fetch_optional(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        if found.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(found, Some(None));
    // DB 側でも自由文の trace_id は入らない。
    let mut tx = storage::db_tenant::begin_tenant_tx(&env.pool, env.ctx.tenant())
        .await
        .unwrap();
    let err = sqlx::query("update rag_search_log set trace_id = $1 where message_id = $2")
        .bind("sales forecast")
        .bind(message)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("check"), "{err}");
}
