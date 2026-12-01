//! `GET /files/{id}/versions/{version}/chunks`（版のチャンク列と解析品質・#44）の HTTP テスト。
//!
//! - 未認証は 401、RAG 無効は 503、不正な窓は 400（DB 不要）。
//! - 実 Postgres（`STORAGE_TEST_DATABASE_URL`）で StorageService と `rag::SearchService` を組み、
//!   読める本人は窓と品質を受け取れ、読めない人は 403/404、別テナントのセッションは 404 になること、
//!   本文の読み出しが監査に残ることを確かめる。認可（viewer 判定）は StorageService が持つ。

use super::search_diagnose::{ConstEmbedder, ConstReranker, EmptyVectors, MODEL};
use super::*;
use authz::{AuthContext, TenantId};
use uuid::Uuid;

/// 本人（`owner`）だけが `viewer` で読め、`denied` の file は誰も読めない認可。
///
/// 要求された relation も見る（`viewer` 以外の問い合わせは拒否）ので、読み出しの経路が
/// 誤った relation で判定していれば本人でも読めずテストが落ちる。問い合わせは `asked` に残す。
struct OwnerOnly {
    owner: Subject,
    denied: String,
    asked: std::sync::Mutex<Vec<(Relation, String)>>,
}

#[async_trait]
impl AuthzClient for OwnerOnly {
    async fn check(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
        _consistency: Consistency,
    ) -> Result<bool, AuthzError> {
        self.asked
            .lock()
            .unwrap()
            .push((relation, object.as_str().to_string()));
        Ok(
            relation == Relation::Viewer
                && *subject == self.owner
                && object.as_str() != self.denied,
        )
    }
    async fn write_tuple(
        &self,
        _subject: &Subject,
        _relation: Relation,
        _object: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn delete_tuple(
        &self,
        _subject: &Subject,
        _relation: Relation,
        _object: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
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
        _subject: &Subject,
        _relation: Relation,
        _object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
    async fn delete_object_tuples(&self, _object: &FgaObject) -> Result<u32, AuthzError> {
        Ok(0)
    }
    async fn read_subject_objects(
        &self,
        _subject: &Subject,
        _object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
}

async fn get_as(
    app: axum::Router,
    sid: &str,
    tenant: &str,
    uri: &str,
) -> (StatusCode, serde_json::Value) {
    let resp = app
        .oneshot(
            Request::builder()
                .uri(uri)
                .header(COOKIE, format!("shiki_session={sid}.{tenant}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn version_chunks_requires_session_rag_and_valid_window() {
    let path = format!("/files/{}/versions/1/chunks", Uuid::new_v4());
    let app = build_router(state_with(Arc::new(MemorySessionStore::new()), None));
    let resp = app
        .oneshot(Request::builder().uri(&path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let app = build_router(state_with(store_with_valid_session().await, None));
    for query in ["from=-1", "limit=0", "content_offset=-1"] {
        let (status, _) = get_with_session(app.clone(), &format!("{path}?{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
    let (status, _) = get_with_session(app, &format!("{path}?from=0&limit=10")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

/// (ordinal, parent_id, kind, page, heading_path, content)
type SeedChunk = (
    i32,
    Option<Uuid>,
    &'static str,
    Option<i32>,
    Vec<String>,
    String,
);

/// file の node（blob つき）だけを作る。
async fn seed_node(pool: &sqlx::PgPool, ctx: &AuthContext, name: &str) -> Uuid {
    let sha = format!("{:0>64}", Uuid::new_v4().simple().to_string());
    sqlx::query(
        "insert into blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount) \
         values ($1, $2, $3, 10, 'application/pdf', $4, 1)",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(&sha)
    .bind(format!("{}/{}/{}", ctx.tenant_id(), ctx.org(), sha))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query_scalar(
        "insert into node (org, tenant_id, kind, name, blob_sha256, size_bytes, content_type, \
                           created_by, updated_by) \
         values ($1, $2, 'file', $3, $4, 10, 'application/pdf', $5, $5) returning id",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(name)
    .bind(&sha)
    .bind(&ctx.principal().id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// 1 行のチャンクを入れる。
async fn insert_chunk(
    pool: &sqlx::PgPool,
    ctx: &AuthContext,
    node_id: Uuid,
    parent: Uuid,
    (ordinal, parent_id, kind, page, heading, content): SeedChunk,
) {
    let id = if ordinal == 0 {
        parent
    } else {
        Uuid::new_v5(&node_id, format!("1/{ordinal}").as_bytes())
    };
    sqlx::query(
        "insert into rag_chunk \
             (id, tenant_id, org, node_id, version, parent_id, kind, ordinal, page, heading_path, \
              content, char_count, authz_tags, embedding_model_version) \
         values ($1, $2, $3, $4, 1, $5, $6, $7, $8, $9, $10, $11, '{}', $12)",
    )
    .bind(id)
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(node_id)
    .bind(parent_id)
    .bind(kind)
    .bind(ordinal)
    .bind(page)
    .bind(&heading)
    .bind(&content)
    .bind(i32::try_from(content.chars().count()).unwrap())
    .bind(MODEL)
    .execute(pool)
    .await
    .unwrap();
}

/// 本文が 25,000 文字の表チャンクを 7 つ持つ file（見出しは 20 段・1 段 300 文字）。
async fn seed_big_file(pool: &sqlx::PgPool, ctx: &AuthContext) -> Uuid {
    let node_id = seed_node(pool, ctx, "big.pdf").await;
    let parent = Uuid::new_v5(&node_id, b"1/0");
    let headings: Vec<String> = (0..20).map(|i| format!("{i}").repeat(300)).collect();
    for ordinal in 0..7 {
        let content: String = (0..25_000)
            .map(|i| if i % 2 == 0 { '表' } else { '値' })
            .collect();
        insert_chunk(
            pool,
            ctx,
            node_id,
            parent,
            (ordinal, None, "table", Some(1), headings.clone(), content),
        )
        .await;
    }
    node_id
}

/// 本文を持つ file（node）と、そのチャンク列・版の品質の行を作る。
async fn seed_file(pool: &sqlx::PgPool, ctx: &AuthContext, name: &str) -> Uuid {
    let node_id = seed_node(pool, ctx, name).await;
    let parent = Uuid::new_v5(&node_id, b"1/0");
    let rows: [SeedChunk; 5] = [
        (
            0,
            None,
            "parent",
            Some(1),
            vec!["概要".into()],
            "親の本文 親の本文".into(),
        ),
        (
            1,
            Some(parent),
            "leaf",
            Some(1),
            vec!["概要".into()],
            "葉の本文その一".into(),
        ),
        (
            2,
            Some(parent),
            "leaf",
            Some(2),
            vec!["概要".into(), "詳細".into()],
            "葉の本文その二".into(),
        ),
        (
            3,
            None,
            "table",
            Some(2),
            vec!["概要".into()],
            "| a | b |\n| 1 | 2 |".into(),
        ),
        // 分割しない巨大な表（1 チャンクの本文の上限 20,000 文字を超える）。
        (
            4,
            None,
            "table",
            Some(3),
            vec!["付録".into()],
            "表".repeat(25_000),
        ),
    ];
    for row in rows {
        insert_chunk(pool, ctx, node_id, parent, row).await;
    }
    sqlx::query(
        "insert into rag_parse_quality (tenant_id, node_id, version, metrics, signals) \
         values ($1, $2, 1, $3, $4)",
    )
    .bind(ctx.tenant_id())
    .bind(node_id)
    .bind(serde_json::json!({
        "parse": { "parser": "docling", "page_count": 2, "pages_with_text": 2,
                   "table_count": 1, "table_cell_count": 4, "heading_count": 2 },
        "chunks": { "count": 2, "p50": 7, "p90": 7, "max": 7, "short_ratio": 1.0,
                    "long_ratio": 0.0, "long_threshold": 1200, "table_count": 1 }
    }))
    .bind(vec!["short_chunks".to_string()])
    .execute(pool)
    .await
    .unwrap();
    node_id
}

#[tokio::test]
async fn version_chunks_returns_window_for_reader_and_hides_from_others() {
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
    let tenant = format!("chunks-{}", Uuid::new_v4().simple());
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
        .put(&tenant, "sid-chunks", &record, Duration::from_secs(3600))
        .await
        .unwrap();
    // 同じテナント・org の別ユーザー（認可は何も与えない）。
    let mut other = record.clone();
    other.principal.id = "00000000-0000-0000-0000-0000000000ff".into();
    sessions
        .put(&tenant, "sid-other", &other, Duration::from_secs(3600))
        .await
        .unwrap();
    // 別テナントの同じ主体（node はテナントで引くので見えない）。
    let foreign = format!("chunks-x-{}", Uuid::new_v4().simple());
    let mut outsider = record.clone();
    outsider.tenant_id = foreign.clone();
    outsider.principal.tenant_id = Some(foreign.clone());
    outsider.principal.groups = vec![format!("/tenants/{foreign}/acme")];
    sessions
        .put(
            &foreign,
            "sid-foreign",
            &outsider,
            Duration::from_secs(3600),
        )
        .await
        .unwrap();

    let readable = seed_file(&pool, &ctx, "readable.pdf").await;
    let denied = seed_file(&pool, &ctx, "denied.pdf").await;
    let big = seed_big_file(&pool, &ctx).await;
    let owner_only = Arc::new(OwnerOnly {
        owner: ctx.subject(),
        denied: ctx.ns().file(&denied.to_string()).as_str().to_string(),
        asked: std::sync::Mutex::new(Vec::new()),
    });
    let authz: Arc<dyn AuthzClient> = owner_only.clone();

    let index_dir = std::env::temp_dir().join(format!("shiki-chunks-{}", Uuid::new_v4().simple()));
    let search = rag::SearchService::new(
        pool.clone(),
        rag::RagConfig {
            enabled: true,
            embedding_model_version: MODEL.into(),
            ..rag::RagConfig::default()
        },
        Arc::new(ConstEmbedder),
        Arc::new(ConstReranker),
        Arc::new(EmptyVectors),
        Arc::new(rag::TantivyFulltext::new(&index_dir)),
        Arc::clone(&authz),
        storage::audit::AuditRecorder::new(pool.clone()),
    );
    let mut state = state_with(sessions, None);
    Arc::make_mut(&mut state.config).auth.tenancy = Tenancy::Multi;
    state.storage = Arc::new(storage::StorageService::new(
        pool.clone(),
        Arc::new(FakeStore),
        authz,
        Duration::from_secs(60),
        Duration::from_secs(60),
        1024,
    ));
    state.search = Some(Arc::new(search));
    let app = build_router(state);
    let base = format!("/files/{readable}/versions/1/chunks");

    // 読める本人: 先頭の窓（parent と leaf）と、続きの位置・版の品質。
    let (status, page) = get_as(
        app.clone(),
        "sid-chunks",
        &tenant,
        &format!("{base}?limit=2"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let chunks = page["chunks"].as_array().unwrap();
    assert_eq!(chunks.len(), 2, "limit の行だけを返す");
    assert_eq!(chunks[0]["ordinal"], 0);
    assert_eq!(chunks[0]["kind"], "parent");
    assert_eq!(chunks[1]["kind"], "leaf");
    assert_eq!(chunks[1]["parent_id"], chunks[0]["id"]);
    assert_eq!(chunks[1]["content"], "葉の本文その一");
    assert_eq!(chunks[1]["char_count"], 7);
    assert_eq!(page["next_from"], 2);
    assert_eq!(
        page["quality"]["signals"],
        serde_json::json!(["short_chunks"])
    );
    assert_eq!(page["quality"]["metrics"]["parse"]["table_count"], 1);
    assert_eq!(page["quality"]["metrics"]["chunks"]["count"], 2);
    assert!(
        page["skipped"].is_null(),
        "対応形式は対象外の理由を持たない"
    );

    // 続きの窓: 見出しの文脈・ページ・表チャンク。最後まで読んだら next_from は null。
    let (status, page) = get_as(
        app.clone(),
        "sid-chunks",
        &tenant,
        &format!("{base}?from=2&limit=10"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let chunks = page["chunks"].as_array().unwrap();
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0]["ordinal"], 2);
    assert_eq!(chunks[0]["page"], 2);
    assert_eq!(chunks[0]["content_truncated"], false);
    assert_eq!(
        chunks[0]["heading_path"],
        serde_json::json!(["概要", "詳細"])
    );
    assert_eq!(chunks[1]["kind"], "table");
    // 巨大な表は本文を 20,000 文字で切り詰め、元の文字数と切り詰めた印を返す。
    assert_eq!(chunks[2]["kind"], "table");
    assert_eq!(chunks[2]["content_truncated"], true);
    assert_eq!(chunks[2]["char_count"], 25_000);
    assert_eq!(
        chunks[2]["content"].as_str().unwrap().chars().count(),
        20_000
    );
    assert!(page["next_from"].is_null());

    // 読み出しの認可は、そのファイルへの viewer の問い合わせで行われた。
    let file_obj = ctx.ns().file(&readable.to_string()).as_str().to_string();
    assert!(
        owner_only
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|(relation, object)| *relation == Relation::Viewer && *object == file_obj),
        "viewer でファイルを判定していること"
    );

    // 巨大なチャンクの文書: 本文＋見出しの合計 100,000 文字の手前で窓を切る（DB の中で判定）。
    // 1 件 = 本文 20,000 ＋ 見出し 16 段 × 200 = 23,200 文字 → 4 件で 92,800、5 件目で超える。
    let big_base = format!("/files/{big}/versions/1/chunks");
    let (status, page) = get_as(
        app.clone(),
        "sid-chunks",
        &tenant,
        &format!("{big_base}?limit=10"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let chunks = page["chunks"].as_array().unwrap();
    assert_eq!(chunks.len(), 4, "合計の上限で窓を切る");
    assert_eq!(page["next_from"], 4);
    let heading = chunks[0]["heading_path"].as_array().unwrap();
    assert_eq!(heading.len(), 16, "見出しは 16 段まで");
    assert_eq!(
        heading[0].as_str().unwrap().chars().count(),
        200,
        "1 段 200 文字まで"
    );
    assert_eq!(chunks[0]["content_truncated"], true);
    assert_eq!(chunks[0]["content_offset"], 0);
    let head = chunks[0]["content"].as_str().unwrap().to_string();
    assert_eq!(head.chars().count(), 20_000);
    // 切れた本文の続きは content_offset で読める（先頭のチャンクだけに効く）。
    let (status, page) = get_as(
        app.clone(),
        "sid-chunks",
        &tenant,
        &format!("{big_base}?from=0&limit=2&content_offset=20000"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let chunks = page["chunks"].as_array().unwrap();
    assert_eq!(chunks[0]["content_offset"], 20_000);
    assert_eq!(chunks[0]["content_truncated"], false);
    let rest = chunks[0]["content"].as_str().unwrap();
    assert_eq!(rest.chars().count(), 5_000);
    assert_eq!(
        format!("{head}{rest}").chars().count(),
        25_000,
        "続きで全文が揃う"
    );
    assert_eq!(chunks[1]["content_offset"], 0, "2 件目には効かない");
    // 先頭 1 件は上限より大きくても必ず返す（limit=1 なら次は 1）。
    let (status, page) = get_as(
        app.clone(),
        "sid-chunks",
        &tenant,
        &format!("{big_base}?from=6&limit=1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["chunks"].as_array().unwrap().len(), 1);
    assert!(page["next_from"].is_null());

    // 存在しない版（node.version より新しい）は空。品質も返さない。
    let (status, page) = get_as(
        app.clone(),
        "sid-chunks",
        &tenant,
        &format!("/files/{readable}/versions/2/chunks"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["chunks"], serde_json::json!([]));
    assert!(page["quality"].is_null());

    // 読めない文書（本人でも）・読めない人（同じテナントの別ユーザー）は 404、本文は返さない。
    for (sid, uri) in [
        ("sid-chunks", format!("/files/{denied}/versions/1/chunks")),
        ("sid-other", base.clone()),
    ] {
        let (status, body) = get_as(app.clone(), sid, &tenant, &uri).await;
        // 読めない／存在しないを区別しない（StorageService は 404 で返す）。
        assert_eq!(status, StatusCode::NOT_FOUND, "{sid} {uri}");
        assert!(!body.to_string().contains("本文"), "本文を返さない: {body}");
    }
    // 別テナントのセッションでは、ファイルそのものが見えない（404）。
    let (status, body) = get_as(app.clone(), "sid-foreign", &foreign, &base).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // 本文の読み出しは file.chunks.read として、版と範囲つきで残る（許可された 2 回）。
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(
        "select metadata from audit_log \
         where tenant_id = $1 and object_id = $2 and action = 'file.chunks.read' order by id",
    )
    .bind(&tenant)
    .bind(readable.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0]["version"], 1);
    assert_eq!(rows[0]["ordinals"], serde_json::json!([0, 1]));
    assert_eq!(rows[1]["ordinals"], serde_json::json!([2, 4]));

    // 取り込みの対象外は理由を返す（形式 → unsupported_type、大きさ → too_large）。
    // 判定は取り込みと同じ ingest_skip（node の現在の content_type・size_bytes で決まる）。
    for (content_type, size, expected) in [
        ("image/png", 10_i64, "unsupported_type"),
        ("application/pdf", i64::MAX / 2, "too_large"),
    ] {
        sqlx::query("update node set content_type = $2, size_bytes = $3 where id = $1")
            .bind(readable)
            .bind(content_type)
            .bind(size)
            .execute(&pool)
            .await
            .unwrap();
        let (status, page) = get_as(app.clone(), "sid-chunks", &tenant, &base).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["skipped"], expected, "{content_type} {size}");
    }
    let _ = std::fs::remove_dir_all(&index_dir);
}
