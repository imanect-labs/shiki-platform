//! 実 HTTP 経路（router → TraceLayer の `http_request` span → ハンドラ → StorageService →
//! OpenFGA / ObjectStore）で、認可・ストレージの子 span が `http_request` の下に出ることを確かめる。
//!
//! 実 Postgres（`STORAGE_TEST_DATABASE_URL`）・OpenFGA（`OPENFGA_TEST_URL`）・S3 互換ストレージ
//! （`STORAGE_TEST_S3_*`・RustFS）が必要。未設定ならスキップする。

use super::*;
use std::sync::Mutex;

use authz::{
    client::{OpenFgaClient, OpenFgaConfig},
    AuthContext, TenantId,
};
use tracing::{
    span::{Attributes, Id},
    Subscriber,
};
use tracing_subscriber::{
    layer::{Context, SubscriberExt},
    registry::LookupSpan,
    EnvFilter, Layer,
};
use uuid::Uuid;

/// span の（名前, 親の名前）。
type SpanRec = (&'static str, Option<&'static str>);

/// `http_request` の配下に作られた span を記録する。
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<SpanRec>>>);

impl<S> Layer<S> for Recorder
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, _attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else {
            return;
        };
        if span.scope().skip(1).any(|s| s.name() == "http_request") {
            self.0
                .lock()
                .unwrap()
                .push((span.name(), span.parent().map(|p| p.name())));
        }
    }
}

impl Recorder {
    fn take(&self) -> Vec<SpanRec> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

fn has(spans: &[SpanRec], name: &str, parent: &str) -> bool {
    spans.iter().any(|(n, p)| *n == name && *p == Some(parent))
}

/// テストのスレッドに subscriber を差す（`set_default`）前に、何もしない global default を
/// プロセスで 1 回だけ置く。
///
/// tracing-core は生きている dispatcher が 1 つだけのとき、callsite の interest を「最初にその
/// callsite を踏んだスレッドの default」だけで決めてキャッシュする。同じバイナリの別テストが
/// subscriber の無いスレッドで先に `http_request` を踏むと interest が never で固まり、
/// `set_default` したこのスレッドでも span が作られなくなる（`cargo test` は 1 プロセスで並行に
/// テストを回すため、Coverage ジョブでだけ落ちる。nextest はテストごとに別プロセス）。
/// global default があれば dispatcher は常に 2 つ以上になり、全 dispatcher の interest を
/// 合わせて決まるので never で固まらない。
fn install_noop_global_subscriber() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // 既に別の global default があっても同じ効果なので、失敗は無視する。
        let _ = tracing::subscriber::set_global_default(tracing_subscriber::registry());
    });
}

/// `share_state` は、最上位とフォルダの中身の一覧だけに付く（単体の取得・名前の検索には項目ごと無い）。
async fn assert_share_state_fields(
    app: &axum::Router,
    pool: &sqlx::PgPool,
    service: &storage::StorageService,
    ctx: &AuthContext,
    folder: &storage::Node,
    file_id: Uuid,
) {
    let top = "/nodes?sort=updated&desc=true&limit=1";
    let inside = format!("/nodes?parent_id={}&limit=1", folder.id);
    let search = format!("/nodes?q={}&limit=1", folder.name);
    let file = format!("/files/{file_id}");
    let get = async |path: &str| {
        let (status, body) = get_with_session(app.clone(), path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    };
    let first = async |path: &str| get(path).await["items"][0].clone();

    let item = first(top).await;
    assert_eq!(item["id"], folder.id.to_string());
    assert_eq!(item["share_state"], "none");
    assert_eq!(first(&inside).await["share_state"], "none");
    shiki_testenv::directory::add_user(pool, ctx.tenant_id(), ctx.org(), "bob").await;
    service
        .share_node(
            ctx,
            folder.id,
            &storage::ShareTarget::User { id: "bob".into() },
            storage::ShareRole::Viewer,
            None,
        )
        .await
        .unwrap();
    assert_eq!(first(top).await["share_state"], "direct");
    assert_eq!(first(&inside).await["share_state"], "inherited");

    let found = first(&search).await;
    assert_eq!(found["id"], folder.id.to_string());
    assert!(found.get("share_state").is_none(), "{found}");
    assert!(get(&file).await.get("share_state").is_none());
}

/// 1 リクエストあたりの span 数の上限（Issue の目安「数十まで」）。
const MAX_SPANS_PER_REQUEST: usize = 30;

#[tokio::test]
async fn list_and_download_requests_emit_child_spans_under_http_request() {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        return;
    };
    let Ok(openfga_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        return;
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
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    let fga: Arc<dyn AuthzClient> = Arc::new(
        OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url: openfga_url,
                store_name: format!("shiki-api-span-it-{}", Uuid::new_v4()),
            },
            &authz::model::default_model(),
        )
        .await
        .unwrap(),
    );
    let store: Arc<dyn storage::ObjectStore> = Arc::new(storage::S3ObjectStore::new(
        &storage::object_store::S3Config {
            internal_endpoint: s3_endpoint.clone(),
            public_endpoint: s3_endpoint,
            bucket: "shiki-it-blobs".into(),
            access_key,
            secret_key,
            region: "us-east-1".into(),
            presign_get_ttl_secs: 300,
            presign_put_ttl_secs: 900,
            cors_allowed_origins: vec![],
        },
    ));
    store.ensure_bucket().await.unwrap();
    let service = Arc::new(storage::StorageService::new(
        pool.clone(),
        store,
        fga.clone(),
        Duration::from_secs(300),
        Duration::from_secs(900),
        5 * 1024 * 1024,
    ));

    // セッションの principal（group `/acme` → org `acme`・tenant `default`）で準備する。
    let ctx = AuthContext::new(
        test_principal(),
        "acme".into(),
        TenantId::parse("default").unwrap(),
    );
    fga.write_tuple(
        &ctx.subject(),
        Relation::Member,
        &ctx.ns().organization("acme"),
    )
    .await
    .unwrap();
    let folder = service
        .create_folder(
            &ctx,
            None,
            &format!("span-http-{}", Uuid::new_v4().simple()),
            None,
        )
        .await
        .unwrap();
    let mut file_id = None;
    for i in 0..60 {
        let node = service
            .write_file_internal(
                &ctx,
                Some(folder.id),
                &format!("f-{i}.txt"),
                format!("content {i}").as_bytes(),
                "text/plain",
                None,
            )
            .await
            .unwrap();
        file_id.get_or_insert(node.id);
    }
    let file_id = file_id.unwrap();

    let mut state = state_with(store_with_valid_session().await, None);
    state.authz = fga;
    state.storage = service.clone();
    state.directory = Arc::new(storage::DirectoryStore::new(pool.clone()));
    let app = build_router(state);
    assert_share_state_fields(&app, &pool, &service, &ctx, &folder, file_id).await;

    // 本番の既定 EnvFilter（`info,...`）と同じく INFO 以上だけを数える。
    install_noop_global_subscriber();
    let rec = Recorder::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::registry()
            .with(EnvFilter::new("info"))
            .with(rec.clone()),
    );

    // --- ファイル一覧（GET /nodes?parent_id=…） ---
    let (status, body) = get_with_session(
        app.clone(),
        &format!("/nodes?parent_id={}&limit=50", folder.id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"].as_array().unwrap().len(), 50);
    let spans = rec.take();
    println!("GET /nodes の span 数: {} {spans:?}", spans.len());
    assert!(has(&spans, "storage.list_children", "http_request"));
    assert!(has(&spans, "authz.batch_check", "storage.list_children"));
    // 共有の状態は、ページの件数に依らず 1 回で引く。
    let share_states = spans.iter().filter(|(n, _)| *n == "storage.share_states");
    assert_eq!(share_states.count(), 1);
    assert!(spans.len() <= MAX_SPANS_PER_REQUEST, "{}", spans.len());

    // --- ダウンロード（GET /files/{id}/download-url） ---
    let (status, body) = get_with_session(app, &format!("/files/{file_id}/download-url")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let spans = rec.take();
    println!(
        "GET /files/{{id}}/download-url の span 数: {} {spans:?}",
        spans.len()
    );
    assert!(has(&spans, "storage.issue_download_url", "http_request"));
    assert!(has(&spans, "authz.check", "storage.issue_download_url"));
    assert!(has(
        &spans,
        "objstore.presign_get",
        "storage.issue_download_url"
    ));
    assert!(spans.len() <= MAX_SPANS_PER_REQUEST, "{}", spans.len());
}

/// 実ルータ（`build_router`）で、認証ミドルウェア（`require_session`）が解決したテナントと
/// プリンシパルの ID がリクエスト span（`GET /me`）の属性に載る。
#[tokio::test]
async fn session_route_request_span_carries_tenant_and_principal() {
    use opentelemetry::trace::TracerProvider as _;
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};

    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test")));
    install_noop_global_subscriber();
    let _guard = tracing::subscriber::set_default(subscriber);

    let app = build_router(state_with(store_with_valid_session().await, None));
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/me")
                .header(COOKIE, "shiki_session=sid-valid.default")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    // TraceLayer の span は応答本文を読み終える（応答を捨てる）まで閉じない。
    let _ = resp.into_body().collect().await.unwrap();

    provider.force_flush().unwrap();
    let spans = exporter.get_finished_spans().unwrap();
    let root = spans
        .iter()
        .find(|s| s.name == "GET /me")
        .unwrap_or_else(|| panic!("リクエスト span が無い: {spans:?}"));
    let attr = |key: &str| {
        root.attributes
            .iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.as_str().into_owned())
    };
    assert_eq!(attr("tenant_id").as_deref(), Some("default"));
    assert_eq!(
        attr("enduser.id").as_deref(),
        Some("00000000-0000-0000-0000-000000000001")
    );
}
