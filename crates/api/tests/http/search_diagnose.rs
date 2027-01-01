//! `POST /search/diagnose`（取りこぼし診断の内部 API・#39 の 2/2）の HTTP テスト。
//!
//! - 未認証は 401、RAG 無効（`state.search = None`）は 503（DB 不要）。
//! - 実 Postgres（`STORAGE_TEST_DATABASE_URL`）で `rag::SearchService` を組み、本人のセッションで
//!   読める文書の段階判定を受け取れること、読めない文書と存在しない文書が同じ 404 になることを確かめる。
//!   検索部品（埋め込み・rerank・ベクタ）はフェイク、keyword は本物の Tantivy。

use super::*;
use authz::{AuthContext, TenantId};
use rag::embedding::{EmbedInput, EmbedResponse, EmbeddingProvider};
use rag::fulltext::{FulltextDoc, FulltextIndex};
use rag::rerank::{RerankPassage, RerankScore, Reranker};
use rag::vector_store::{ChunkPoint, ScoredChunk, VectorSearch, VectorStore};
use rag::RagError;
use uuid::Uuid;

pub(super) const MODEL: &str = "fake-model";
const QUERY: &str = "quarterly revenue";

#[tokio::test]
async fn diagnose_requires_session() {
    let app = build_router(state_with(Arc::new(MemorySessionStore::new()), None));
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/search/diagnose")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({ "query": QUERY, "file_id": Uuid::new_v4() }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn diagnose_is_503_when_rag_disabled() {
    let app = build_router(state_with(store_with_valid_session().await, None));
    let (status, _) = send_with_session(
        app,
        "POST",
        "/search/diagnose",
        Some(serde_json::json!({ "query": QUERY, "file_id": Uuid::new_v4() })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

/// 定数ベクタを返す埋め込み（keyword で当てるのでベクタの値は判定に効かない）。
pub(super) struct ConstEmbedder;

#[async_trait]
impl EmbeddingProvider for ConstEmbedder {
    async fn embed(
        &self,
        _ctx: &AuthContext,
        _input: EmbedInput,
        texts: &[String],
    ) -> Result<EmbedResponse, RagError> {
        Ok(EmbedResponse {
            vectors: texts.iter().map(|_| vec![1.0; 4]).collect(),
            model_version: MODEL.into(),
            dimension: 4,
        })
    }

    fn model_version(&self) -> &str {
        MODEL
    }
}

/// 全パッセージに同じスコアを付ける reranker。
pub(super) struct ConstReranker;

#[async_trait]
impl Reranker for ConstReranker {
    async fn rerank(
        &self,
        _ctx: &AuthContext,
        _query: &str,
        passages: &[RerankPassage],
    ) -> Result<Vec<RerankScore>, RagError> {
        Ok(passages
            .iter()
            .map(|p| RerankScore {
                id: p.id.clone(),
                score: 1.0,
            })
            .collect())
    }
}

/// 何も返さないベクタストア（dense は常に圏外）。
pub(super) struct EmptyVectors;

#[async_trait]
impl VectorStore for EmptyVectors {
    async fn ensure_ready(&self, _dimension: usize) -> Result<(), RagError> {
        Ok(())
    }
    async fn upsert(&self, _ctx: &AuthContext, _points: &[ChunkPoint]) -> Result<(), RagError> {
        Ok(())
    }
    async fn delete_node(&self, _ctx: &AuthContext, _node_id: Uuid) -> Result<(), RagError> {
        Ok(())
    }
    async fn delete_stale_versions(
        &self,
        _ctx: &AuthContext,
        _node_id: Uuid,
        _keep_version: i64,
    ) -> Result<(), RagError> {
        Ok(())
    }
    async fn set_authz_tags(
        &self,
        _ctx: &AuthContext,
        _node_id: Uuid,
        _tags: &[String],
    ) -> Result<(), RagError> {
        Ok(())
    }
    async fn search(
        &self,
        _ctx: &AuthContext,
        _query: &VectorSearch<'_>,
    ) -> Result<Vec<ScoredChunk>, RagError> {
        Ok(vec![])
    }
    async fn list_chunks(
        &self,
        _ctx: &AuthContext,
        _after: Option<Uuid>,
        _limit: usize,
    ) -> Result<Vec<rag::IndexedChunk>, RagError> {
        Ok(vec![])
    }
    async fn list_tenants(&self) -> Result<Vec<String>, RagError> {
        Ok(vec![])
    }
    async fn purge_tenant(&self, _tenant_id: &str) -> Result<(), RagError> {
        Ok(())
    }
}

/// `owner` 本人にだけ可読タグ `readable_folder` を返し、`denied` の file は check で deny する認可。
/// 主体を見るので、別ユーザーの依頼は何も読めない（API が依頼者本人の主体で認可することを確かめる）。
struct FolderAuthz {
    owner: Subject,
    readable_folder: String,
    denied: String,
}

#[async_trait]
impl AuthzClient for FolderAuthz {
    async fn check(
        &self,
        subject: &Subject,
        _relation: Relation,
        object: &FgaObject,
        _consistency: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(*subject == self.owner && object.as_str() != self.denied)
    }
    async fn write_tuple(
        &self,
        _subject: &Subject,
        _relation: Relation,
        _object: &FgaObject,
    ) -> Result<bool, AuthzError> {
        unreachable!("診断では書かない")
    }
    async fn delete_tuple(
        &self,
        _subject: &Subject,
        _relation: Relation,
        _object: &FgaObject,
    ) -> Result<bool, AuthzError> {
        unreachable!("診断では書かない")
    }
    async fn read_tuples(
        &self,
        _object: &FgaObject,
        _relation: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        Ok(vec![])
    }
    async fn list_objects(
        &self,
        subject: &Subject,
        _relation: Relation,
        object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        if *subject != self.owner {
            return Ok(vec![]);
        }
        Ok(match object_type {
            ObjectType::Folder => vec![self.readable_folder.clone()],
            _ => vec![],
        })
    }
    async fn delete_object_tuples(&self, _object: &FgaObject) -> Result<u32, AuthzError> {
        unreachable!("診断では消さない")
    }
    async fn read_subject_objects(
        &self,
        _subject: &Subject,
        _object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
}

/// 取り込み済みの file（node・ingest job・rag_chunk・keyword 索引）を作る。
async fn seed_file(
    pool: &sqlx::PgPool,
    ctx: &AuthContext,
    fulltext: &rag::TantivyFulltext,
    folder_tag: &str,
    name: &str,
) -> Uuid {
    let sha = format!("{:0>64}", Uuid::new_v4().simple().to_string());
    sqlx::query(
        "insert into blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount) \
         values ($1, $2, $3, 10, 'text/plain', $4, 1)",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(&sha)
    .bind(format!("{}/{}/{}", ctx.tenant_id(), ctx.org(), sha))
    .execute(pool)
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
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into rag_ingest_job (tenant_id, org, node_id, version, op, status) \
         values ($1, $2, $3, 1, 'upsert', 'succeeded')",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(node_id)
    .execute(pool)
    .await
    .unwrap();
    let chunk_id = Uuid::new_v5(&node_id, b"leaf-0");
    let tags = vec![
        ctx.ns().file(&node_id.to_string()).as_str().to_string(),
        folder_tag.to_string(),
    ];
    let content = format!("{QUERY} of {name}");
    sqlx::query(
        "insert into rag_chunk \
             (id, tenant_id, org, node_id, version, parent_id, kind, ordinal, page, heading_path, \
              content, char_count, authz_tags, embedding_model_version) \
         values ($1, $2, $3, $4, 1, null, 'leaf', 0, 1, '{}', $5, 10, $6, $7)",
    )
    .bind(chunk_id)
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(node_id)
    .bind(&content)
    .bind(&tags)
    .bind(MODEL)
    .execute(pool)
    .await
    .unwrap();
    fulltext
        .replace_node(
            ctx,
            node_id,
            &[FulltextDoc {
                chunk_id,
                node_id,
                version: 1,
                text: &content,
                authz_tags: &tags,
            }],
        )
        .unwrap();
    node_id
}

/// 本人のセッション（テナント `tenant`・org `acme`）で POST する。
async fn post_diagnose(
    app: axum::Router,
    tenant: &str,
    body: serde_json::Value,
) -> (StatusCode, axum::body::Bytes) {
    post_diagnose_as(app, "sid-diag", tenant, body).await
}

/// 指定のセッション ID で POST する。
async fn post_diagnose_as(
    app: axum::Router,
    sid: &str,
    tenant: &str,
    body: serde_json::Value,
) -> (StatusCode, axum::body::Bytes) {
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/search/diagnose")
                .header(
                    COOKIE,
                    format!("shiki_session={sid}.{tenant}; shiki_csrf=csrf"),
                )
                .header("x-csrf-token", "csrf")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    (status, resp.into_body().collect().await.unwrap().to_bytes())
}

#[tokio::test]
async fn diagnose_returns_stages_for_readable_file_and_same_404_otherwise() {
    let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();

    // 実行ごとに一意なテナント。セッションの group から org = acme が決まる。
    let tenant = format!("diag-{}", Uuid::new_v4().simple());
    let mut record = session_record(now() + 3600, None, "csrf");
    record.tenant_id = tenant.clone();
    record.principal.tenant_id = Some(tenant.clone());
    record.principal.groups = vec![format!("/tenants/{tenant}/acme")];
    let ctx = AuthContext::new(
        record.principal.clone(),
        "acme".into(),
        TenantId::parse(tenant.clone()).unwrap(),
    );
    let sessions = Arc::new(MemorySessionStore::new());
    sessions
        .put(&tenant, "sid-diag", &record, Duration::from_secs(3600))
        .await
        .unwrap();
    // 同じテナント・org の別ユーザー（認可は何も与えない）。
    let mut other = record.clone();
    other.principal.id = "00000000-0000-0000-0000-0000000000ff".into();
    sessions
        .put(&tenant, "sid-other", &other, Duration::from_secs(3600))
        .await
        .unwrap();

    let index_dir = std::env::temp_dir().join(format!("shiki-diag-{}", Uuid::new_v4().simple()));
    let fulltext = Arc::new(rag::TantivyFulltext::new(&index_dir));
    let folder_tag = ctx.ns().folder("shared").as_str().to_string();
    let readable = seed_file(&pool, &ctx, &fulltext, &folder_tag, "readable.txt").await;
    let denied = seed_file(&pool, &ctx, &fulltext, &folder_tag, "denied.txt").await;

    let search = rag::SearchService::new(
        pool.clone(),
        rag::RagConfig {
            enabled: true,
            embedding_model_version: MODEL.into(),
            query_hash_key: Some(
                rag::QueryHashKey::try_from("0123456789abcdef0123456789abcdef".to_owned()).unwrap(),
            ),
            ..rag::RagConfig::default()
        },
        Arc::new(ConstEmbedder),
        Arc::new(ConstReranker),
        Arc::new(EmptyVectors),
        Arc::clone(&fulltext) as _,
        Arc::new(FolderAuthz {
            owner: ctx.subject(),
            readable_folder: folder_tag.clone(),
            denied: ctx.ns().file(&denied.to_string()).as_str().to_string(),
        }),
        storage::audit::AuditRecorder::new(pool.clone()),
    );
    let mut state = state_with(sessions, None);
    Arc::make_mut(&mut state.config).auth.tenancy = Tenancy::Multi;
    state.search = Some(Arc::new(search));
    let app = build_router(state);

    // 読める文書: 段階の判定（keyword で当たり、結果の 1 番目 = found）を受け取れる。
    let (status, body) = post_diagnose(
        app.clone(),
        &tenant,
        serde_json::json!({ "query": QUERY, "file_id": readable, "top_k": 5, "mode": "keyword" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let diag: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(diag["file_id"], readable.to_string());
    assert_eq!(diag["mode"], "keyword");
    assert_eq!(diag["top_k"], 5);
    assert_eq!(diag["dropped_at"], "found", "{diag}");
    assert_eq!(diag["final_rank"], 1, "{diag}");
    assert_eq!(diag["index"]["chunk_count"], 1);
    assert!(diag["dense"].is_null(), "keyword 単独では dense は null");
    // 本文（チャンクの content）は応答に含めない。
    assert!(
        !String::from_utf8_lossy(&body).contains(QUERY),
        "応答に本文を含めない: {diag}"
    );

    // mode 省略は hybrid。
    let (status, body) = post_diagnose(
        app.clone(),
        &tenant,
        serde_json::json!({ "query": QUERY, "file_id": readable }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let diag: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(diag["mode"], "hybrid");

    // 読めない文書と存在しない文書は、ステータスも本文も同じ 404。
    let (denied_status, denied_body) = post_diagnose(
        app.clone(),
        &tenant,
        serde_json::json!({ "query": QUERY, "file_id": denied }),
    )
    .await;
    let (missing_status, missing_body) = post_diagnose(
        app.clone(),
        &tenant,
        serde_json::json!({ "query": QUERY, "file_id": Uuid::new_v4() }),
    )
    .await;
    assert_eq!(denied_status, StatusCode::NOT_FOUND);
    assert_eq!(missing_status, StatusCode::NOT_FOUND);
    assert_eq!(
        denied_body, missing_body,
        "読めない／存在しないを区別しない"
    );

    // 本人が読める文書でも、別ユーザーのセッションでは同じ 404（依頼者本人の主体で認可する）。
    let (other_status, other_body) = post_diagnose_as(
        app.clone(),
        "sid-other",
        &tenant,
        serde_json::json!({ "query": QUERY, "file_id": readable }),
    )
    .await;
    assert_eq!(other_status, StatusCode::NOT_FOUND);
    assert_eq!(other_body, missing_body, "別ユーザーにも区別できない");

    // 空クエリは 400（診断を走らせない）。
    let (status, _) = post_diagnose(
        app,
        &tenant,
        serde_json::json!({ "query": "  ", "file_id": readable }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 診断は rag.diagnose として監査に残る（成功 2 件＋NotFound 3 件）。
    let audited: i64 = sqlx::query_scalar(
        "select count(*) from audit_log where tenant_id = $1 and action = 'rag.diagnose'",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audited, 5);

    let _ = std::fs::remove_dir_all(&index_dir);
}
