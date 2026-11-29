//! リクエスト span（[`make_request_span`]・[`record_response`]）の検証。
//!
//! 実際の build と同じ順（`observe` を内側、TraceLayer を外側）でレイヤを掛けた小さな
//! ルータに投げ、メモリ上の exporter に出た span（名前・属性・イベント・親子）を確かめる。

use axum::{
    body::Body,
    http::{Request, StatusCode},
    middleware,
    routing::get,
    Router,
};
use http_body_util::BodyExt;
use opentelemetry::{
    trace::{SpanId, Status, TraceId, TracerProvider as _},
    Value,
};
use opentelemetry_sdk::{
    propagation::TraceContextPropagator,
    trace::{InMemorySpanExporter, Sampler, SdkTracerProvider, SpanData},
};
use tower::ServiceExt;
use tower_http::trace::TraceLayer;
use tracing_subscriber::layer::SubscriberExt;

use super::{make_request_span, record_response, span_name};
use crate::{extract::TraceIdExt, telemetry};

const REMOTE_TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const REMOTE_SPAN_ID: &str = "00f067aa0ba902b7";
/// 生パスに含まれる ID・クエリの値。span のどこにも出てはいけない。
const RAW_ID: &str = "file-7f3c9a";
const SECRET: &str = "secret-token";

fn traceparent(flags: &str) -> String {
    format!("00-{REMOTE_TRACE_ID}-{REMOTE_SPAN_ID}-{flags}")
}

fn router(trust_incoming: bool) -> Router {
    Router::new()
        .route(
            "/items/{id}",
            get(|t: TraceIdExt| async move { t.0.unwrap_or_default() }),
        )
        .route(
            "/healthz",
            get(|t: TraceIdExt| async move { t.0.unwrap_or_default() }),
        )
        .route(
            "/authed",
            get(|| async {
                telemetry::record_auth_on_span("tenant-a", "user-1");
                "ok"
            }),
        )
        .route(
            "/boom/{id}",
            get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "x") }),
        )
        .layer(middleware::from_fn(telemetry::observe))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(make_request_span(trust_incoming))
                .on_response(record_response),
        )
}

struct Outcome {
    status: StatusCode,
    /// ハンドラが `TraceIdExt`（監査ログへ渡る trace_id）で受け取った値。
    audit_trace_id: String,
    spans: Vec<SpanData>,
}

/// 1 リクエストを OTel 有効の subscriber 下で処理する。サンプラは本番と同じ
/// [`telemetry::LocalDecisionSampler`]。
async fn call_with(req: Request<Body>, trust_incoming: bool, root: Sampler) -> Outcome {
    opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_sampler(telemetry::LocalDecisionSampler::new(root))
        .with_simple_exporter(exporter.clone())
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test")));
    let _guard = tracing::subscriber::set_default(subscriber);

    let resp = router(trust_incoming)
        .oneshot(req)
        .await
        .expect("infallible");
    let status = resp.status();
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    provider.force_flush().expect("flush");
    Outcome {
        status,
        audit_trace_id: String::from_utf8_lossy(&body).into_owned(),
        spans: exporter.get_finished_spans().expect("spans"),
    }
}

/// 既定（受信コンテキストを信頼しない）・全量で処理する。
async fn call(req: Request<Body>) -> Outcome {
    call_with(req, false, Sampler::AlwaysOn).await
}

/// 信頼済みの内部経路の構成（受信コンテキストを継続する）で処理する。
async fn call_trusted(req: Request<Body>) -> Outcome {
    call_with(req, true, Sampler::AlwaysOn).await
}

fn get_req(uri: &str, traceparent: Option<String>) -> Request<Body> {
    let mut b = Request::get(uri);
    if let Some(tp) = traceparent {
        b = b
            .header("traceparent", tp)
            .header("tracestate", "vendor=browser");
    }
    b.body(Body::empty()).unwrap()
}

fn request_span(spans: &[SpanData]) -> &SpanData {
    spans
        .iter()
        .find(|s| {
            s.attributes
                .iter()
                .any(|kv| kv.key.as_str() == "http.request.method")
        })
        .expect("http_request span が出ていること")
}

fn attr<'a>(span: &'a SpanData, key: &str) -> Option<&'a Value> {
    span.attributes
        .iter()
        .find(|kv| kv.key.as_str() == key)
        .map(|kv| &kv.value)
}

/// span 名・属性・イベント（名前と属性）の文字列をすべて集める。
fn all_exported_text(span: &SpanData) -> Vec<String> {
    let mut out = vec![span.name.to_string()];
    for kv in &span.attributes {
        out.push(format!("{}={}", kv.key, kv.value.as_str()));
    }
    for ev in span.events.iter() {
        out.push(ev.name.to_string());
        for kv in &ev.attributes {
            out.push(format!("{}={}", kv.key, kv.value.as_str()));
        }
    }
    out
}

#[tokio::test]
async fn only_route_template_reaches_the_exported_span() {
    let req = get_req(&format!("/items/{RAW_ID}?access_token={SECRET}"), None);
    let out = call(req).await;
    assert_eq!(out.status, StatusCode::OK);
    let span = request_span(&out.spans);

    // 生パス・クエリは span 名・属性・イベントのどこにも無い。
    for text in all_exported_text(span) {
        assert!(!text.contains(RAW_ID), "生パスの ID が出ている: {text}");
        assert!(!text.contains(SECRET), "クエリの値が出ている: {text}");
        assert!(!text.contains("/items/file"), "生パスが出ている: {text}");
    }
    for key in ["url.path", "url.query", "path", "url.full", "http.target"] {
        assert!(attr(span, key).is_none(), "{key} が属性に出ている");
    }

    // ルートテンプレートと整数の status は残る。
    assert_eq!(span.name, "GET /items/{id}");
    assert_eq!(span.span_kind, opentelemetry::trace::SpanKind::Server);
    assert_eq!(
        attr(span, "http.route").map(Value::as_str).as_deref(),
        Some("/items/{id}")
    );
    assert_eq!(
        attr(span, "http.request.method")
            .map(Value::as_str)
            .as_deref(),
        Some("GET")
    );
    assert_eq!(
        attr(span, "method").map(Value::as_str).as_deref(),
        Some("GET")
    );
    assert_eq!(
        attr(span, "http.response.status_code"),
        Some(&Value::I64(200))
    );
    assert_eq!(span.status, Status::Unset);

    // observe の完了ログ（span event）もルートテンプレートと整数 status だけを持つ。
    let ev = span
        .events
        .iter()
        .find(|e| e.name == "request")
        .expect("observe の完了ログが span event に出ること");
    let ev_attr = |k: &str| {
        ev.attributes
            .iter()
            .find(|kv| kv.key.as_str() == k)
            .map(|kv| kv.value.clone())
    };
    assert_eq!(
        ev_attr("http.route")
            .map(|v| v.as_str().into_owned())
            .as_deref(),
        Some("/items/{id}")
    );
    assert_eq!(ev_attr("status"), Some(Value::I64(200)));
}

#[tokio::test]
async fn by_default_incoming_trace_context_is_not_trusted() {
    // ブラウザが持ち込んだ traceparent / tracestate は読まず、trace_id は api が発行する。
    let out = call(get_req("/items/1", Some(traceparent("01")))).await;
    let span = request_span(&out.spans);
    let remote = TraceId::from_hex(REMOTE_TRACE_ID).unwrap();
    assert_ne!(span.span_context.trace_id(), remote);
    assert_ne!(span.span_context.trace_id(), TraceId::INVALID);
    assert_eq!(span.parent_span_id, SpanId::INVALID);
    assert!(span.span_context.trace_state().get("vendor").is_none());
    // 監査ログに渡る trace_id も api 発行のもの。
    assert_ne!(out.audit_trace_id, REMOTE_TRACE_ID);
    assert_eq!(out.audit_trace_id, span.span_context.trace_id().to_string());
}

#[tokio::test]
async fn trusted_internal_path_continues_incoming_trace_context() {
    let out = call_trusted(get_req("/items/42", Some(traceparent("01")))).await;
    assert_eq!(out.status, StatusCode::OK);
    assert_eq!(out.audit_trace_id, REMOTE_TRACE_ID);
    let span = request_span(&out.spans);
    assert_eq!(
        span.span_context.trace_id(),
        TraceId::from_hex(REMOTE_TRACE_ID).unwrap()
    );
    assert_eq!(
        span.parent_span_id,
        SpanId::from_hex(REMOTE_SPAN_ID).unwrap()
    );
}

#[tokio::test]
async fn starts_new_trace_without_traceparent() {
    let out = call_trusted(get_req("/items/1", None)).await;
    let span = request_span(&out.spans);
    assert_ne!(span.span_context.trace_id(), TraceId::INVALID);
    assert_eq!(span.parent_span_id, SpanId::INVALID);
    assert_eq!(out.audit_trace_id, span.span_context.trace_id().to_string());
}

#[tokio::test]
async fn invalid_traceparent_is_ignored() {
    let out = call_trusted(get_req("/items/1", Some("garbage".into()))).await;
    assert_eq!(out.status, StatusCode::OK);
    let span = request_span(&out.spans);
    assert_eq!(span.parent_span_id, SpanId::INVALID);
    assert_eq!(out.audit_trace_id, span.span_context.trace_id().to_string());
}

#[tokio::test]
async fn unsampled_traceparent_does_not_drop_the_span() {
    // 信頼済み経路でも、flags=00（非サンプリング）で記録は止まらない。
    let out = call_trusted(get_req(&format!("/boom/{RAW_ID}"), Some(traceparent("00")))).await;
    assert_eq!(out.status, StatusCode::INTERNAL_SERVER_ERROR);
    let span = request_span(&out.spans);
    assert_eq!(
        span.span_context.trace_id(),
        TraceId::from_hex(REMOTE_TRACE_ID).unwrap()
    );
    assert!(span.span_context.is_sampled());
    assert!(matches!(span.status, Status::Error { .. }));
}

#[tokio::test]
async fn sampled_traceparent_cannot_force_recording() {
    // api 側が記録しない方針（root=AlwaysOff）なら、flags=01 でも記録しない。
    let out = call_with(
        get_req("/items/1", Some(traceparent("01"))),
        true,
        Sampler::AlwaysOff,
    )
    .await;
    assert_eq!(out.status, StatusCode::OK);
    assert!(out.spans.is_empty());
    assert_eq!(out.audit_trace_id, REMOTE_TRACE_ID);
}

#[tokio::test]
async fn server_error_marks_span_as_error() {
    let out = call(get_req(&format!("/boom/{RAW_ID}"), None)).await;
    assert_eq!(out.status, StatusCode::INTERNAL_SERVER_ERROR);
    let span = request_span(&out.spans);
    assert_eq!(span.name, "GET /boom/{id}");
    assert_eq!(
        attr(span, "http.response.status_code"),
        Some(&Value::I64(500))
    );
    assert!(matches!(span.status, Status::Error { .. }));
}

#[tokio::test]
async fn unmatched_route_uses_method_only_name() {
    let out = call(get_req(&format!("/nope/{RAW_ID}"), None)).await;
    assert_eq!(out.status, StatusCode::NOT_FOUND);
    let span = request_span(&out.spans);
    assert_eq!(span.name, "GET");
    assert!(attr(span, "http.route").is_none());
    for text in all_exported_text(span) {
        assert!(!text.contains(RAW_ID), "生パスの ID が出ている: {text}");
    }
    // 4xx は span の status を ERROR にしない（semconv）。
    assert_eq!(span.status, Status::Unset);
}

#[test]
fn span_name_follows_semconv() {
    assert_eq!(span_name("POST", Some("/files/{id}")), "POST /files/{id}");
    assert_eq!(span_name("GET", None), "GET");
}

#[tokio::test]
async fn health_check_creates_no_span() {
    let out = call_trusted(get_req("/healthz", Some(traceparent("01")))).await;
    assert_eq!(out.status, StatusCode::OK);
    assert!(out.spans.is_empty(), "{:?}", out.spans);
    assert_eq!(
        out.audit_trace_id, "",
        "span が無いので trace_id も載らない"
    );
}

#[tokio::test]
async fn auth_attributes_land_on_request_span() {
    let out = call(get_req("/authed", None)).await;
    let span = request_span(&out.spans);
    assert_eq!(attr(span, "tenant_id"), Some(&Value::from("tenant-a")));
    assert_eq!(attr(span, "enduser.id"), Some(&Value::from("user-1")));
}
