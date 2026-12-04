//! hooks リスナ（Webhook の受け口）の結合テスト（engine.md §5.7.1・§5.7.4・§5.7.5）。
//!
//! 実 Postgres と実 Redis で、リスナの HTTP の作法（405・415・413・400・404）・受付（202・重複）・クライアントの
//! IP の信頼境界（信頼する段からだけ `X-Forwarded-For` を読む）・Redis が無いときの 503 を確かめる。
//! 受付そのものの決まり（署名・冪等・テナントの分離など）は workflow-engine の `webhook_it` が確かめる。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app_gateway::{build_hooks_router, HooksState, TrustedProxies};
use async_trait::async_trait;
use authz::TenantId;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use chrono::Utc;
use http_body_util::BodyExt;
use secrets::{KeyProvider, LocalKeyFileProvider};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;
use workflow_engine::webhook::signature::{sign, IDEMPOTENCY_HEADER, SIGNATURE_HEADER};
use workflow_engine::webhook::{RejectAudit, WebhookIntake, WebhookLimits, WebhookStore};
use workflow_engine::{BucketConfig, LaunchOutcome, RunLauncher, TokenBucket};

#[derive(Default)]
struct Launcher {
    payloads: Mutex<Vec<Value>>,
    calls: AtomicUsize,
}

#[async_trait]
impl RunLauncher for Launcher {
    async fn launch(
        &self,
        _tenant: &str,
        _workflow: Uuid,
        _kind: &str,
        _trigger: &str,
        payload: &Value,
        _event_id: Option<i64>,
    ) -> LaunchOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.payloads.lock().unwrap().push(payload.clone());
        LaunchOutcome::Started(Uuid::new_v4())
    }
}

struct Env {
    pool: PgPool,
    bucket: TokenBucket,
    keys: Arc<dyn KeyProvider>,
}

async fn env() -> Option<Env> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let Ok(redis_url) = shiki_testenv::var("REDIS_TEST_URL") else {
        eprintln!("REDIS_TEST_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("db");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migrate");
    let client = redis::Client::open(redis_url).expect("redis");
    let conn = redis::aio::ConnectionManager::new(client)
        .await
        .expect("redis conn");
    Some(Env {
        pool,
        bucket: TokenBucket::new(conn),
        keys: Arc::new(LocalKeyFileProvider::from_bytes([9u8; 32])),
    })
}

struct Hook {
    token: String,
    secret: String,
}

impl Env {
    fn router(
        &self,
        launcher: Arc<dyn RunLauncher>,
        limits: WebhookLimits,
        proxies: &[&str],
        bucket: bool,
    ) -> Router {
        let intake = WebhookIntake::new(
            self.pool.clone(),
            self.keys.clone(),
            bucket.then(|| self.bucket.clone()),
            limits,
            launcher,
            Arc::new(RejectAudit::new()),
        );
        let state = HooksState::new(Arc::new(intake), TrustedProxies::parse(proxies).unwrap())
            .with_read_timeout(Duration::from_secs(5));
        build_hooks_router(state)
    }

    /// テナント・ワークフロー・有効化中のトリガ・受け口を 1 つずつ作る。
    async fn hook(&self) -> Hook {
        let tenant = format!("hk-{}", Uuid::new_v4().simple());
        sqlx::query(
            "INSERT INTO tenant (tenant_id, org, display_name, workflow_webhook_enabled) \
             VALUES ($1, 'acme', 'hooks it', true)",
        )
        .bind(&tenant)
        .execute(&self.pool)
        .await
        .unwrap();
        let workflow_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO artifact (tenant_id, id, org, kind, name, owner) \
             VALUES ($1, $2, 'acme', 'workflow', $3, 'alice')",
        )
        .bind(&tenant)
        .bind(workflow_id)
        .bind(format!("wf-{workflow_id}"))
        .execute(&self.pool)
        .await
        .unwrap();
        let tenant_id = TenantId::parse(tenant.clone()).unwrap();
        let issued = WebhookStore::new(self.pool.clone(), self.keys.clone())
            .issue(&tenant_id, "acme", workflow_id, "alice")
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO workflow_registration \
                 (tenant_id, workflow_id, org, status, enabled_version, consented_scopes) \
             VALUES ($1, $2, 'acme', 'enabled', 1, '{}')",
        )
        .bind(&tenant)
        .bind(workflow_id)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workflow_trigger \
                 (tenant_id, trigger_id, workflow_id, version, kind, source, spec, enabled) \
             VALUES ($1, $2, $3, 1, 'event', 'webhook.received', $4, true)",
        )
        .bind(&tenant)
        .bind(format!("{workflow_id}:0"))
        .bind(workflow_id)
        .bind(json!({ "scope": { "webhook": issued.webhook_id.to_string() } }))
        .execute(&self.pool)
        .await
        .unwrap();
        Hook {
            token: issued.token,
            secret: issued.secret,
        }
    }
}

/// テストごとに別の番地（Redis の数え口を他のテストと分ける）。
fn addr() -> SocketAddr {
    let ip = std::net::Ipv6Addr::from(Uuid::new_v4().as_u128());
    SocketAddr::new(ip.into(), 443)
}

fn request(method: Method, uri: &str, peer: SocketAddr) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(uri)
        .extension(ConnectInfo(peer))
}

fn signed(hook: &Hook, peer: SocketAddr, body: &[u8], idem: &str) -> Request<Body> {
    let t = Utc::now().timestamp();
    let mac = sign(&hook.secret, t, Some(idem), body);
    request(
        Method::POST,
        &format!("/w/{}?source=github&source=gitlab", hook.token),
        peer,
    )
    .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
    .header(SIGNATURE_HEADER, format!("t={t},v1={mac}"))
    .header(IDEMPOTENCY_HEADER, idem)
    .header("x-event", "push")
    .header(header::AUTHORIZATION, "Bearer should-not-leak")
    .body(Body::from(body.to_vec()))
    .unwrap()
}

async fn send(router: &Router, req: Request<Body>) -> (StatusCode, Value, Option<String>) {
    let res = router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let retry = res
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().to_string());
    assert!(
        res.headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none(),
        "CORS の応答ヘッダーを返さない"
    );
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body, retry)
}

#[tokio::test]
async fn a_signed_post_through_the_listener_is_accepted_once() {
    let Some(env) = env().await else { return };
    let hook = env.hook().await;
    let launcher = Arc::new(Launcher::default());
    let router = env.router(launcher.clone(), WebhookLimits::default(), &[], true);
    let peer = addr();
    let body = br#"{"action":"opened","n":1}"#;
    let (status, first, _) = send(&router, signed(&hook, peer, body, "evt-1")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    assert_eq!(first["duplicate"], false);
    let (status, again, _) = send(&router, signed(&hook, peer, body, "evt-1")).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(again["duplicate"], true);
    assert_eq!(again["delivery_id"], first["delivery_id"]);
    assert!(again.get("run_id").is_none(), "run の id は返さない");
    assert_eq!(launcher.calls.load(Ordering::SeqCst), 1);
    let payload = launcher.payloads.lock().unwrap()[0].clone();
    assert_eq!(payload["body"], json!({ "action": "opened", "n": 1 }));
    assert_eq!(payload["query"]["source"], "gitlab", "同じ名前は最後の値");
    assert_eq!(payload["headers"]["x-event"], "push");
    assert!(payload["headers"].get("authorization").is_none());
    assert!(payload["headers"].get("shiki-signature").is_none());
}

#[tokio::test]
async fn the_listener_keeps_to_http_manners() {
    let Some(env) = env().await else { return };
    let hook = env.hook().await;
    let launcher = Arc::new(Launcher::default());
    let router = env.router(launcher.clone(), WebhookLimits::default(), &[], true);
    let peer = addr();
    let uri = format!("/w/{}", hook.token);

    let res = router
        .clone()
        .oneshot(
            request(Method::GET, &uri, peer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(res.headers()[header::ALLOW], "POST");

    let plain = request(Method::POST, &uri, peer)
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(
        send(&router, plain).await.0,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    let declared = request(Method::POST, &uri, peer)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, "999999999")
        .body(Body::empty())
        .unwrap();
    let (status, body, _) = send(&router, declared).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body, json!({ "error": "payload_too_large" }));

    // 長さを言わずに大きな本文を流しても、上限で読むのをやめる。
    let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
        (0..5).map(|_| Ok(vec![b' '; 64 * 1024])).collect();
    let streamed = request(Method::POST, &uri, peer)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from_stream(futures::stream::iter(chunks)))
        .unwrap();
    assert_eq!(
        send(&router, streamed).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );

    let broken = request(Method::POST, &uri, peer)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{not json"))
        .unwrap();
    let (status, body, _) = send(&router, broken).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "invalid_json" }));

    // 署名の無い要求は理由を言わずに 401。形の違うトークン・別のパスは 404。
    let unsigned = request(Method::POST, &uri, peer)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let (status, body, _) = send(&router, unsigned).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({ "error": "unauthorized" }));
    for path in ["/w/short", "/", "/w", "/admin"] {
        let req = request(Method::POST, path, peer)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let (status, body, _) = send(&router, req).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(body, json!({ "error": "not_found" }));
    }
    assert_eq!(launcher.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn only_trusted_proxies_may_name_the_client() {
    let Some(env) = env().await else { return };
    let one_failure = WebhookLimits {
        ip_fail: BucketConfig {
            capacity: 1,
            refill_per_sec: 0.001,
        },
        ..WebhookLimits::default()
    };
    let router = env.router(
        Arc::new(Launcher::default()),
        one_failure,
        &["10.0.0.0/8"],
        true,
    );
    let wrong = format!("/w/{}", "Z".repeat(43));
    let post = |peer: SocketAddr, xff: Option<String>| {
        let mut b =
            request(Method::POST, &wrong, peer).header(header::CONTENT_TYPE, "application/json");
        if let Some(x) = xff {
            b = b.header("x-forwarded-for", x);
        }
        b.body(Body::from("{}")).unwrap()
    };
    let proxy: SocketAddr = "10.1.2.3:443".parse().unwrap();
    let client_a = addr().ip().to_string();
    let client_b = addr().ip().to_string();

    // 信頼する段の後ろのクライアント A: 1 回目は 404、2 回目は失敗の上限で 429。
    assert_eq!(
        send(&router, post(proxy, Some(client_a.clone()))).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, body, retry) = send(&router, post(proxy, Some(client_a.clone()))).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body, json!({ "error": "rate_limited" }));
    assert!(retry.unwrap().parse::<u64>().unwrap() >= 1);
    // 同じ proxy の後ろの別のクライアント B は締め出されない。
    assert_eq!(
        send(&router, post(proxy, Some(client_b))).await.0,
        StatusCode::NOT_FOUND
    );
    // 信頼しない相手が A を名乗っても A の数え口は使えない（偽装を採らない）。
    let stranger = addr();
    assert_eq!(
        send(&router, post(stranger, Some(client_a))).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(&router, post(stranger, None)).await.0,
        StatusCode::TOO_MANY_REQUESTS,
        "名乗った番地ではなく相手の番地で数える"
    );
}

#[tokio::test]
async fn without_redis_the_listener_answers_503() {
    let Some(env) = env().await else { return };
    let hook = env.hook().await;
    let launcher = Arc::new(Launcher::default());
    let router = env.router(launcher.clone(), WebhookLimits::default(), &[], false);
    let (status, body, _) = send(&router, signed(&hook, addr(), b"{}", "evt-x")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body, json!({ "error": "unavailable" }));
    assert_eq!(launcher.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_listener_sheds_load_beyond_its_limit() {
    let Some(env) = env().await else { return };
    let intake = WebhookIntake::new(
        env.pool.clone(),
        env.keys.clone(),
        Some(env.bucket.clone()),
        WebhookLimits::default(),
        Arc::new(Launcher::default()),
        Arc::new(RejectAudit::new()),
    );
    let router = build_hooks_router(
        HooksState::new(Arc::new(intake), TrustedProxies::default())
            .with_max_in_flight(0)
            .with_read_timeout(Duration::from_millis(50)),
    );
    let req = request(Method::POST, &format!("/w/{}", "Z".repeat(43)), addr())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(send(&router, req).await.0, StatusCode::SERVICE_UNAVAILABLE);
}

/// 1 つの送り元が全体の枠を使い切れない（送り元ごとの上限を超えたら 429 と Retry-After）。
/// 読めないパスは、引き当てられない URL と同じ 404 の形で答える。
#[tokio::test]
async fn one_sender_cannot_take_every_slot() {
    let Some(env) = env().await else { return };
    let intake = WebhookIntake::new(
        env.pool.clone(),
        env.keys.clone(),
        Some(env.bucket.clone()),
        WebhookLimits::default(),
        Arc::new(Launcher::default()),
        Arc::new(RejectAudit::new()),
    );
    let router = build_hooks_router(
        HooksState::new(Arc::new(intake), TrustedProxies::default()).with_max_in_flight_per_ip(0),
    );
    let req = request(Method::POST, &format!("/w/{}", "Z".repeat(43)), addr())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let (status, body, retry) = send(&router, req).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"], "rate_limited");
    assert_eq!(retry.as_deref(), Some("1"));

    let req = request(Method::POST, "/w/%FF%FE", addr())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let (status, body, _) = send(&router, req).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");
}
