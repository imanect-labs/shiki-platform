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

const INQUIRY_ID: &str = "3f2b8c1e-9d4a-4e7b-a1c2-5d6e7f8a9b0c";

fn get_with_inquiry(values: &[&str]) -> Request<Body> {
    let mut b = Request::get("/items/1");
    for v in values {
        b = b.header("x-shiki-inquiry-id", *v);
    }
    b.body(Body::empty()).unwrap()
}

/// span 属性 `shiki.inquiry_id` と、完了ログ（span event `request`）の `inquiry_id`。
fn inquiry_fields(span: &SpanData) -> (Option<String>, Option<String>) {
    let ev = span
        .events
        .iter()
        .find(|e| e.name == "request")
        .expect("observe の完了ログが span event に出ること");
    let ev_val = ev
        .attributes
        .iter()
        .find(|kv| kv.key.as_str() == "inquiry_id")
        .map(|kv| kv.value.as_str().into_owned());
    let span_val = attr(span, "shiki.inquiry_id").map(|v| v.as_str().into_owned());
    (span_val, ev_val)
}

#[tokio::test]
async fn valid_inquiry_id_reaches_span_and_completion_log() {
    let out = call(get_with_inquiry(&[INQUIRY_ID])).await;
    assert_eq!(out.status, StatusCode::OK);
    let span = request_span(&out.spans);
    let (span_val, ev_val) = inquiry_fields(span);
    assert_eq!(span_val.as_deref(), Some(INQUIRY_ID));
    assert_eq!(ev_val.as_deref(), Some(INQUIRY_ID));
    // 監査ログへ渡る trace_id は api 発行のまま（番号は使わない）。
    assert_eq!(out.audit_trace_id, span.span_context.trace_id().to_string());
    assert!(!out.audit_trace_id.contains(&INQUIRY_ID.replace('-', "")));
}

#[tokio::test]
async fn invalid_inquiry_ids_are_dropped() {
    let too_long = format!("{INQUIRY_ID}0");
    let injected = format!("{INQUIRY_ID} status=500");
    let cases: &[&[&str]] = &[
        // 大文字
        &["3F2B8C1E-9D4A-4E7B-A1C2-5D6E7F8A9B0C"],
        // 版が 4 でない（v1）
        &["3f2b8c1e-9d4a-1e7b-a1c2-5d6e7f8a9b0c"],
        // variant が 8/9/a/b でない
        &["3f2b8c1e-9d4a-4e7b-c1c2-5d6e7f8a9b0c"],
        // ハイフン無し・位置違い・16 進以外
        &["3f2b8c1e9d4a4e7ba1c25d6e7f8a9b0c"],
        &["3f2b8c1e9-d4a-4e7b-a1c2-5d6e7f8a9b0c"],
        &["3f2b8c1e-9d4a-4e7b-a1c2-5d6e7f8a9b0g"],
        // 長すぎる・後ろに任意文字列
        &[too_long.as_str()],
        &[injected.as_str()],
        // 空
        &[""],
        // 複数値（どちらも正しい形式でも採用しない）
        &[INQUIRY_ID, "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d"],
    ];
    for values in cases {
        let out = call(get_with_inquiry(values)).await;
        assert_eq!(out.status, StatusCode::OK);
        let span = request_span(&out.spans);
        assert_eq!(inquiry_fields(span), (None, None), "採用された: {values:?}");
        assert_eq!(out.audit_trace_id, span.span_context.trace_id().to_string());
    }
}

#[tokio::test]
async fn inquiry_id_does_not_change_trusted_trace_continuation() {
    // 信頼済み経路でも、番号は trace_id の継続に影響しない（traceparent に従う）。
    let mut req = get_with_inquiry(&[INQUIRY_ID]);
    req.headers_mut()
        .insert("traceparent", traceparent("01").parse().unwrap());
    let out = call_trusted(req).await;
    assert_eq!(out.audit_trace_id, REMOTE_TRACE_ID);
    let (span_val, _) = inquiry_fields(request_span(&out.spans));
    assert_eq!(span_val.as_deref(), Some(INQUIRY_ID));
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
    // span が無くても trace_id は採番される（受信 traceparent の値は使わない）。
    assert_is_trace_id(&out.audit_trace_id);
    assert_ne!(out.audit_trace_id, REMOTE_TRACE_ID);
}

fn assert_is_trace_id(s: &str) {
    assert_eq!(s.len(), 32, "{s}");
    assert!(
        s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "{s}"
    );
    assert_ne!(s, "0".repeat(32));
}

/// 完了ログ行（`request` イベント）の `trace_id` を集めるレイヤ。
#[derive(Clone, Default)]
struct RequestLogTraceIds(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for RequestLogTraceIds {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct V(Option<String>);
        impl tracing::field::Visit for V {
            fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                if f.name() == "trace_id" {
                    self.0 = Some(format!("{v:?}"));
                }
            }
        }
        let mut v = V(None);
        event.record(&mut v);
        if let Some(t) = v.0 {
            self.0.lock().unwrap().push(t);
        }
    }
}

/// OTel 無効（tracing-opentelemetry レイヤ無し・OTLP_ENDPOINT 空の既定構成）でも、
/// ハンドラ（監査・LLM 会計・Langfuse）にリクエストごとの trace_id が渡り、完了ログ行と一致する（#646）。
#[tokio::test]
async fn trace_id_is_issued_without_otel() {
    let logs = RequestLogTraceIds::default();
    let subscriber = tracing_subscriber::registry().with(logs.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let mut ids = Vec::new();
    for _ in 0..2 {
        let resp = router(false)
            .oneshot(get_req("/items/x", Some(traceparent("01"))))
            .await
            .expect("infallible");
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.expect("body").to_bytes();
        let id = String::from_utf8_lossy(&body).into_owned();
        assert_is_trace_id(&id);
        assert_ne!(id, REMOTE_TRACE_ID, "受信 traceparent は使わない");
        ids.push(id);
    }
    assert_ne!(ids[0], ids[1], "リクエストごとに別の値");
    assert_eq!(*logs.0.lock().unwrap(), ids, "完了ログ行の trace_id と一致");
}

#[tokio::test]
async fn auth_attributes_land_on_request_span() {
    let out = call(get_req("/authed", None)).await;
    let span = request_span(&out.spans);
    assert_eq!(attr(span, "tenant_id"), Some(&Value::from("tenant-a")));
    assert_eq!(attr(span, "enduser.id"), Some(&Value::from("user-1")));
}
