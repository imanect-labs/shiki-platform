use super::*;
use axum::body::Body;
use axum::routing::{get, post};
use http_body_util::BodyExt;
use storage::audit::{actor_ctx, AuditAction, AuditEntry, AuditRecorder};
use storage::audit_trail::mark_unchanged;
use tower::ServiceExt;

const RULES: &[(&str, &str, AuditRule)] = &[
    (
        "POST",
        "/items/{id}",
        AuditRule::Records(&[AuditAction::FileDelete]),
    ),
    ("POST", "/preview", AuditRule::NotRecorded("下見だけ")),
];

/// 何を記録するかをハンドラごとに変えた小さなルータ。
fn app(on_missing: OnMissing, item: axum::routing::MethodRouter) -> Router {
    let router = Router::new()
        .route("/items/{id}", item)
        .route("/preview", post(|| async { "ok" }))
        .route("/unlisted", post(|| async { "ok" }).get(|| async { "ok" }));
    with_audit_check(router, Arc::new(AuditMap::new(RULES)), on_missing)
}

async fn call(app: Router, method: &str, uri: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// 実際の監査の書き込み口で 1 行書く（DB が無ければ `None`）。
async fn recorder() -> Option<AuditRecorder> {
    let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    Some(AuditRecorder::new(pool))
}

async fn write(audit: &AuditRecorder, decision: Decision) {
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let ctx = actor_ctx(&tenant, "acme", "alice").unwrap();
    let entry = AuditEntry {
        action: AuditAction::FileDelete,
        object_type: "file",
        object_id: "f1",
        decision,
        trace_id: None,
        metadata: serde_json::json!({}),
    };
    audit.record(&ctx, entry).await.unwrap();
}

#[tokio::test]
async fn success_with_an_allow_row_passes_and_a_deny_row_does_not() {
    let Some(audit) = recorder().await else {
        return;
    };
    for (decision, status) in [
        (Decision::Allow, StatusCode::OK),
        (Decision::Deny, StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        let audit = audit.clone();
        let item = post(move || async move {
            write(&audit, decision).await;
            "ok"
        });
        let (got, body) = call(app(OnMissing::Fail, item), "POST", "/items/1").await;
        assert_eq!(got, status, "{decision:?}: {body}");
    }
}

#[tokio::test]
async fn missing_row_names_the_route_and_the_action() {
    let item = || post(|| async { "ok" });
    let (status, body) = call(app(OnMissing::Fail, item()), "POST", "/items/1").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    for part in ["POST /items/{id}", "file.delete", "audit_map.rs"] {
        assert!(body.contains(part), "{part} が文に無い: {body}");
    }
    // 本番のビルドの扱いでは、応答を変えない。
    let (status, body) = call(app(OnMissing::Report, item()), "POST", "/items/1").await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "ok"));
}

#[tokio::test]
async fn unchanged_mark_failure_and_not_recorded_rule_pass() {
    let unchanged = post(|| async {
        mark_unchanged(AuditAction::FileDelete, "もう終わっていた");
        "ok"
    });
    let (status, _) = call(app(OnMissing::Fail, unchanged), "POST", "/items/1").await;
    assert_eq!(status, StatusCode::OK);
    let failed = post(|| async { StatusCode::CONFLICT });
    let (status, _) = call(app(OnMissing::Fail, failed), "POST", "/items/1").await;
    assert_eq!(status, StatusCode::CONFLICT, "失敗した操作は調べない");
    let item = get(|| async { "ok" });
    let (status, _) = call(app(OnMissing::Fail, item), "POST", "/preview").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn operation_missing_from_the_map_fails_but_reads_are_ignored() {
    let item = || get(|| async { "ok" });
    let (status, body) = call(app(OnMissing::Fail, item()), "POST", "/unlisted").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body.contains("対応表に無い"), "{body}");
    let (status, _) = call(app(OnMissing::Fail, item()), "GET", "/unlisted").await;
    assert_eq!(status, StatusCode::OK);
}
