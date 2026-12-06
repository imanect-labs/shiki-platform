//! HTTP ミドルウェア補助（CORS・リクエスト span）。server.rs の行数ゲート対応で分離。

use std::time::Duration;

use axum::extract::{MatchedPath, Request};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method};
use axum::response::Response;
use opentelemetry::propagation::Extractor;
use tower_http::cors::CorsLayer;
use tower_http::trace::{DefaultOnResponse, OnResponse};
use tracing::field::Empty;
use tracing_opentelemetry::OpenTelemetrySpanExt;

/// 設定されたオリジンに限定した CORS レイヤを構築する（空なら `None` = レイヤ無効）。
pub(super) fn cors_layer(origins: &[String]) -> Option<CorsLayer> {
    if origins.is_empty() {
        return None;
    }
    let parsed: Vec<HeaderValue> = origins
        .iter()
        .filter_map(|o| o.parse::<HeaderValue>().ok())
        .collect();
    if parsed.is_empty() {
        tracing::warn!("cors_allowed_origins が全て不正なため CORS を無効化");
        return None;
    }
    Some(
        CorsLayer::new()
            .allow_origin(parsed)
            .allow_credentials(true)
            .allow_methods([
                Method::GET,
                Method::POST,
                Method::PUT,
                Method::PATCH,
                Method::DELETE,
                Method::OPTIONS,
            ])
            .allow_headers([
                header::CONTENT_TYPE,
                HeaderName::from_static("x-csrf-token"),
            ]),
    )
}

/// span を作らない疎通確認のパス（オーケストレータ・ロードバランサが数秒おきに叩くため、
/// トレースの量を食うだけで調べる価値が無い）。
const UNTRACED_PATHS: &[&str] = &["/healthz", "/readyz"];

/// リクエスト span（OTel の HTTP server span）を作る関数を返す。
///
/// - **URL 情報はルートテンプレート（`http.route`、例 `/files/{id}`）だけを載せる。** 生パス
///   （ファイル ID などを含む）もクエリ（WOPI の `access_token` など資格情報が来うる）も、
///   span 名・属性・イベントのどこにも載せない（span は Tempo にそのまま残るため。
///   `axum-tracing-opentelemetry` の既定 span は `url.path`/`url.query` を載せるので使わない）。
/// - `trust_incoming` が `false`（既定）のあいだは受信した `traceparent` / `tracestate` を読まず、
///   trace_id は常に Shiki が発行する（OTel 有効時はこの span の trace_id、OTLP 無効時は
///   [`telemetry::observe`] が同じ形式で採番する。ブラウザが持ち込んだ ID を監査ログの突合に使わない。
///   docs/design.md §4.9）。`true` は公開入口が外部ヘッダを捨てて Shiki 発行の ID を渡す
///   信頼済みの内部経路でだけ使う。
/// - BFF が渡す問い合わせ番号（`x-shiki-inquiry-id`）は、形式を検査したうえで属性
///   `shiki.inquiry_id` に載せる（[`telemetry::inquiry_id`]。不正な値は載せない）。trace_id の
///   発行・継続には影響しない。
/// - `trace_id` は [`telemetry::observe`] が、status は [`record_response`] が後から記録する。
/// - `/healthz`・`/readyz`（[`UNTRACED_PATHS`]）は span を作らない（`Span::none()`）。
///
/// [`telemetry::observe`]: crate::telemetry::observe
/// [`telemetry::inquiry_id`]: crate::telemetry::inquiry_id
pub(super) fn make_request_span(
    trust_incoming: bool,
) -> impl Fn(&Request) -> tracing::Span + Clone {
    move |req: &Request| {
        if UNTRACED_PATHS.contains(&req.uri().path()) {
            return tracing::Span::none();
        }
        let method = req.method().as_str();
        let route = req
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str);
        let span = tracing::info_span!(
            "http_request",
            otel.name = %span_name(method, route),
            otel.kind = "server",
            otel.status_code = Empty,
            http.request.method = %method,
            http.route = route,
            http.response.status_code = Empty,
            // 変更前からある名前。ログ（JSON の span 欄）の検索・集計が参照しうるので残す。
            method = %method,
            trace_id = Empty,
            shiki.inquiry_id = crate::telemetry::inquiry_id(req.headers()),
        );
        if trust_incoming {
            span.set_parent(extract_parent(req.headers()));
        }
        span
    }
}

/// semconv の span 名（`{method} {route}`）。ルート不一致（404 など）は method だけにする
/// （生のパスを名前に入れると span 名の種類が際限なく増えるため）。
fn span_name(method: &str, route: Option<&str>) -> String {
    match route {
        Some(route) => format!("{method} {route}"),
        None => method.to_owned(),
    }
}

/// 受信ヘッダから親のトレース文脈を取り出す（global propagator 経由）。
/// 信頼済みの内部経路（`trust_incoming`）でだけ呼ぶ。sampled フラグはそのまま渡し、従うかどうかはサンプラ（`telemetry::LocalDecisionSampler`）
/// が決める（外部の親のフラグは無視する）。
fn extract_parent(headers: &HeaderMap) -> opentelemetry::Context {
    opentelemetry::global::get_text_map_propagator(|p| p.extract(&HeaderExtractor(headers)))
}

struct HeaderExtractor<'a>(&'a HeaderMap);

impl Extractor for HeaderExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|v| v.to_str().ok())
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(HeaderName::as_str).collect()
    }
}

/// 応答の status を span に記録する。5xx は span の status を ERROR にする
/// （semconv: server span では 4xx は ERROR にしない）。
/// 既定の応答ログ（`tower_http::trace` の DEBUG「finished processing request」、
/// latency・status 付き）もこれまでどおり出す。
pub(super) fn record_response(res: &Response, latency: Duration, span: &tracing::Span) {
    DefaultOnResponse::new().on_response(res, latency, span);
    let status = res.status();
    span.record("http.response.status_code", i64::from(status.as_u16()));
    if status.is_server_error() {
        span.record("otel.status_code", "error");
    }
}

#[cfg(test)]
#[path = "http_util_tests.rs"]
mod tests;
