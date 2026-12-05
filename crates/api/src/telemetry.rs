//! 可観測性の初期化（docs/roadmap phase-0 Task 0.8, docs/design.md §4.9）。
//!
//! - `tracing` + OpenTelemetry を OTLP(gRPC) でエクスポート（オンプレ既定の
//!   Tempo/Prometheus へ collector 経由）。
//! - リクエスト span に trace_id を載せ、ログ行にも trace_id を注入して突合可能にする。
//! - `otlp_endpoint` 未設定や collector 未起動でも**起動を妨げない**（ログのみ）。
//! - OTLP 有効時は DB クエリごとの client span も出す（[`db_spans`]）。
//! - 受信した W3C `traceparent` / `tracestate` は既定では読まない（trace_id は常に Shiki が
//!   発行する）。`trust_incoming_trace_context` を有効にした信頼済みの内部経路でだけ継続する。
//! - span・ログに載せる URL 情報はルートテンプレート（`http.route`）だけ（生パス・クエリは載せない）。
//! - BFF が渡す問い合わせ番号（`x-shiki-inquiry-id`）は [`inquiry_id`] で形式を検査し、
//!   リクエスト span と完了ログ行にだけ載せる（監査ログの突合には使わない）。
//! - サンプラは [`sampler::LocalDecisionSampler`]: 外部の親の sampled フラグには従わず、
//!   api 側の root サンプラで決める（既定は全量）。比率は OTel 標準の環境変数
//!   `OTEL_TRACES_SAMPLER` / `OTEL_TRACES_SAMPLER_ARG`（例: `traceidratio` / `0.1`）で変える。

use std::{sync::OnceLock, time::Instant};

use axum::{extract::Request, middleware::Next, response::Response};
use opentelemetry::{
    global,
    metrics::{Counter, Histogram},
    trace::{TraceContextExt, TracerProvider as _},
    KeyValue,
};
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::{
    metrics::SdkMeterProvider, propagation::TraceContextPropagator, trace::SdkTracerProvider,
    Resource,
};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{
    filter::FilterExt as _, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer,
};

use crate::config::{LogFormat, TelemetryConfig};

mod sampler;
pub(crate) use sampler::LocalDecisionSampler;

mod db_spans;

/// ログ・トレースの絞り込み（`RUST_LOG`。未設定なら既定）。fmt・OTel の各レイヤに per-layer で掛ける。
fn env_filter() -> EnvFilter {
    EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,shiki_api=debug,authz=debug"))
}

/// BFF（Web 中継）が 1 リクエストごとに発行して渡す問い合わせ番号のヘッダ名。
pub(crate) const INQUIRY_ID_HEADER: &str = "x-shiki-inquiry-id";

/// 受信ヘッダから問い合わせ番号を取り出す。
///
/// ヘッダがちょうど 1 つで、値が UUID v4 の小文字ハイフン区切り（36 文字）のときだけ返す。
/// それ以外（形式違い・大文字・複数値）は捨てる（ログ・span への任意文字列の注入を防ぐ）。
/// 調査の手がかりにだけ使い、監査ログの突合には使わない（鍵は api 発行の trace_id。
/// docs/design.md §4.9）。
pub(crate) fn inquiry_id(headers: &axum::http::HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(INQUIRY_ID_HEADER).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let s = value.to_str().ok()?;
    is_lower_uuid_v4(s).then_some(s)
}

/// `xxxxxxxx-xxxx-4xxx-[89ab]xxx-xxxxxxxxxxxx`（16 進は小文字のみ）に一致するか。
fn is_lower_uuid_v4(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, &c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(&c),
        })
        && b[14] == b'4'
        && matches!(b[19], b'8' | b'9' | b'a' | b'b')
}

/// プロセス終了時に span/metric をフラッシュするためのガード。
pub struct TelemetryGuard {
    tracer_provider: Option<SdkTracerProvider>,
    meter_provider: Option<SdkMeterProvider>,
}

impl Drop for TelemetryGuard {
    fn drop(&mut self) {
        if let Some(p) = &self.tracer_provider {
            let _ = p.shutdown();
        }
        if let Some(p) = &self.meter_provider {
            let _ = p.shutdown();
        }
    }
}

/// OTLP 有効時に足すレイヤ（OTel ＋ DB クエリの client span）。
///
/// DB span のレイヤだけが `sqlx::query` の debug を受ける（OTel・fmt レイヤは `RUST_LOG` のまま）。
fn otel_layers<S>(tracer: opentelemetry_sdk::trace::SdkTracer) -> impl Layer<S>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    let db_layer =
        db_spans::DbSpanLayer::new(tracer.clone()).with_filter(db_spans::filter(env_filter()));
    // OTel レイヤには `sqlx::query` のイベントを通さない。sqlx は 1 秒超のクエリを WARN で SQL 本文
    // （`db.statement`）付きで出すので、通すと親 span のイベント属性として SQL が OTLP に出る。
    // `RUST_LOG=sqlx::query=debug` のような設定でも同じ。遅いクエリは DB span の長さで見る。
    let no_sqlx_events = tracing_subscriber::filter::filter_fn(|m| {
        !(m.is_event() && m.target() == db_spans::SQLX_QUERY_TARGET)
    });
    tracing_opentelemetry::layer()
        .with_tracer(tracer)
        .with_filter(env_filter().and(no_sqlx_events))
        .and_then(db_layer)
}

/// プロセス全体の subscriber。OTLP 無効（`tracer` が `None`）なら従来どおり fmt レイヤだけで、
/// `sqlx::query` の debug も有効にならない。
///
/// 無効時に `Option::<L>::None` のレイヤを足さないこと。`None` のレイヤは「何でも有効」と答えるので、
/// per-layer フィルタと組むと `enabled!` が真になり、sqlx がクエリごとに SQL を整形してイベントを出す。
fn subscriber(
    fmt_layer: Box<dyn Layer<tracing_subscriber::Registry> + Send + Sync>,
    tracer: Option<opentelemetry_sdk::trace::SdkTracer>,
) -> Box<dyn tracing::Subscriber + Send + Sync> {
    let base = tracing_subscriber::registry().with(fmt_layer.with_filter(env_filter()));
    match tracer {
        Some(tracer) => Box::new(base.with(otel_layers(tracer))),
        None => Box::new(base),
    }
}

/// tracing / OpenTelemetry を初期化する。
pub fn init(cfg: &TelemetryConfig) -> anyhow::Result<TelemetryGuard> {
    let fmt_layer = match cfg.log_format {
        LogFormat::Json => tracing_subscriber::fmt::layer().json().boxed(),
        LogFormat::Pretty => tracing_subscriber::fmt::layer().pretty().boxed(),
    };

    let mut guard = TelemetryGuard {
        tracer_provider: None,
        meter_provider: None,
    };

    // 空文字列は「無効」扱い（compose の `${OTLP_ENDPOINT:-}` のような env 経由の
    // 未設定表現を許す。監視スタックは observability profile でオプトイン起動）。
    let otlp_endpoint = cfg
        .otlp_endpoint
        .as_deref()
        .filter(|e| !e.trim().is_empty());
    let otel_layer: Option<opentelemetry_sdk::trace::SdkTracer> =
        if let Some(endpoint) = otlp_endpoint {
            let resource = Resource::builder()
                .with_service_name(cfg.service_name.clone())
                .build();

            // トレース
            let span_exporter = opentelemetry_otlp::SpanExporter::builder()
                .with_tonic()
                .with_endpoint(endpoint)
                .build()?;
            let tracer_provider = SdkTracerProvider::builder()
                .with_sampler(LocalDecisionSampler::from_env())
                .with_batch_exporter(span_exporter)
                .with_resource(resource.clone())
                .build();
            let tracer = tracer_provider.tracer(cfg.service_name.clone());
            global::set_tracer_provider(tracer_provider.clone());
            global::set_text_map_propagator(TraceContextPropagator::new());

            // メトリクス
            let metric_exporter = opentelemetry_otlp::MetricExporter::builder()
                .with_tonic()
                .with_endpoint(endpoint)
                .build()?;
            let meter_provider = SdkMeterProvider::builder()
                .with_periodic_exporter(metric_exporter)
                .with_resource(resource)
                .build();
            global::set_meter_provider(meter_provider.clone());

            guard.tracer_provider = Some(tracer_provider);
            guard.meter_provider = Some(meter_provider);

            Some(tracer)
        } else {
            tracing::warn!("telemetry.otlp_endpoint 未設定: OpenTelemetry エクスポートは無効");
            None
        };

    subscriber(fmt_layer, otel_layer).init();

    Ok(guard)
}

struct HttpMetrics {
    requests: Counter<u64>,
    duration: Histogram<f64>,
}

fn http_metrics() -> &'static HttpMetrics {
    static METRICS: OnceLock<HttpMetrics> = OnceLock::new();
    METRICS.get_or_init(|| {
        let meter = global::meter("shiki-server");
        HttpMetrics {
            requests: meter.u64_counter("http.server.requests").build(),
            duration: meter
                .f64_histogram("http.server.duration")
                .with_unit("s")
                .build(),
        }
    })
}

/// OTel の trace が無いとき（OTLP 無効・span 無し）の代わりの trace_id を採番する。
///
/// 形式は OTel と同じ 128 bit（小文字 16 進 32 桁）で、全 0（INVALID）にはしない。
/// 監査ログ・LLM 会計・Langfuse の突合の鍵は OTel の有無に関係なくこれで揃う。
fn generate_trace_id() -> opentelemetry::trace::TraceId {
    use rand::RngCore;
    loop {
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        let id = opentelemetry::trace::TraceId::from_bytes(bytes);
        if id != opentelemetry::trace::TraceId::INVALID {
            return id;
        }
    }
}

/// リクエストの trace_id を決める。OTel の span に trace があればそれを、無ければ採番する。
fn resolve_trace_id(span_trace_id: opentelemetry::trace::TraceId) -> opentelemetry::trace::TraceId {
    if span_trace_id == opentelemetry::trace::TraceId::INVALID {
        generate_trace_id()
    } else {
        span_trace_id
    }
}

/// リクエスト span に trace_id を記録し、基本メトリクス（件数/レイテンシ）を計上する。
/// span は `make_request_span` で `trace_id` フィールドを Empty 宣言済みである前提。
///
/// trace_id は OTel が無効でも必ず採番する（[`resolve_trace_id`]）。監査ログ・Langfuse は
/// これが無いと記録されない・突合できない（#646）。
pub async fn observe(mut req: Request, next: Next) -> Response {
    let span = tracing::Span::current();
    let trace_id = resolve_trace_id(span.context().span().span_context().trace_id());
    span.record("trace_id", tracing::field::display(trace_id));
    // ハンドラ（監査ログ・LLM 会計・Langfuse）が trace_id を参照できるよう extension に載せる。
    req.extensions_mut()
        .insert(crate::extract::TraceId(trace_id.to_string()));

    let method = req.method().as_str().to_owned();
    // 生パスは記録しない（この event は span event として Tempo にも出る）。ルートテンプレート
    // だけを載せ、ルート不一致（404 など）は空にする。
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    // 形式を検査済みの問い合わせ番号だけ（無ければフィールドごと出さない）。
    let inquiry = inquiry_id(req.headers()).map(str::to_owned);
    let start = Instant::now();
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    let latency_ms = start.elapsed().as_secs_f64() * 1000.0;

    let metrics = http_metrics();
    let attrs = metric_attrs(&method, status, &route);
    metrics.requests.add(1, &attrs);
    metrics
        .duration
        .record(start.elapsed().as_secs_f64(), &attrs);

    // ログにも trace_id を直接載せ、Tempo のトレースと突合できるようにする。
    tracing::info!(
        trace_id = %trace_id,
        method = %method,
        http.route = %route,
        inquiry_id = inquiry.as_deref(),
        status = i64::from(status),
        latency_ms,
        "request"
    );

    resp
}

/// HTTP メトリクスの属性。`http.route`（ルートテンプレート）はルートに一致したときだけ付ける
/// （404 など不一致は付けない）。生パスは系列が際限なく増えるので載せない。
fn metric_attrs(method: &str, status: u16, route: &str) -> Vec<KeyValue> {
    let mut attrs = vec![
        KeyValue::new("method", method.to_owned()),
        KeyValue::new("status", i64::from(status)),
    ];
    if !route.is_empty() {
        attrs.push(KeyValue::new("http.route", route.to_owned()));
    }
    attrs
}

/// 認証済みのリクエストの root span に、テナントとプリンシパルの ID を OTel 属性として載せる。
///
/// 認証ミドルウェアが `Principal` を解決した直後に呼ぶ（リクエスト span の中で動く前提）。
/// 載せるのは `tenant_id` と `enduser.id`（OIDC の `sub` 等の不透明な ID）だけで、
/// メールや氏名は載せない。OTel が無効なら何もしない。
pub fn record_auth_on_span(tenant_id: &str, principal_id: &str) {
    let span = tracing::Span::current();
    span.set_attribute("tenant_id", tenant_id.to_owned());
    span.set_attribute("enduser.id", principal_id.to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `init` 内の fmt レイヤ選択ロジックを、グローバル初期化を伴わずに再現する。
    /// `.init()` はプロセス共有のため呼ばず、レイヤ構築（=分岐到達）のみ検証する。
    /// subscriber 型 `S` は実コード同様 registry に対するもので、ここでは明示する。
    fn build_fmt_layer(
        format: LogFormat,
    ) -> Box<dyn Layer<tracing_subscriber::Registry> + Send + Sync> {
        match format {
            LogFormat::Json => tracing_subscriber::fmt::layer().json().boxed(),
            LogFormat::Pretty => tracing_subscriber::fmt::layer().pretty().boxed(),
        }
    }

    #[test]
    fn metric_attrs_carry_route_template_not_raw_path() {
        let attrs = metric_attrs("GET", 200, "/files/{id}");
        let route = attrs.iter().find(|kv| kv.key.as_str() == "http.route");
        assert_eq!(
            route.map(|kv| kv.value.as_str().into_owned()).as_deref(),
            Some("/files/{id}")
        );
        // ルート不一致（404 等）は http.route を付けない。生パスの属性はどちらにも無い。
        let unmatched = metric_attrs("GET", 404, "");
        assert!(unmatched.iter().all(|kv| kv.key.as_str() != "http.route"));
        assert!(attrs
            .iter()
            .chain(unmatched.iter())
            .all(|kv| kv.key.as_str() != "path"));
    }

    #[test]
    fn resolve_trace_id_generates_when_otel_has_none() {
        use opentelemetry::trace::TraceId;
        let a = resolve_trace_id(TraceId::INVALID);
        let b = resolve_trace_id(TraceId::INVALID);
        assert_ne!(a, TraceId::INVALID);
        assert_ne!(a, b, "リクエストごとに別の値になる");
        let s = a.to_string();
        assert_eq!(s.len(), 32);
        assert!(s
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
    }

    #[test]
    fn resolve_trace_id_keeps_otel_trace_id() {
        use opentelemetry::trace::TraceId;
        let otel = TraceId::from_hex("4bf92f3577b34da6a3ce929d0e0e4736").unwrap();
        assert_eq!(resolve_trace_id(otel), otel);
    }

    #[test]
    fn fmt_layer_builds_for_both_formats() {
        // json / pretty いずれの選択でもレイヤ構築がパニックしないこと。
        let _json = build_fmt_layer(LogFormat::Json);
        let _pretty = build_fmt_layer(LogFormat::Pretty);
    }

    #[test]
    fn telemetry_guard_drop_is_safe_when_empty() {
        // OTLP 未設定相当（provider 無し）のガード drop が安全（no-op）であること。
        let guard = TelemetryGuard {
            tracer_provider: None,
            meter_provider: None,
        };
        drop(guard);
    }

    fn telemetry_config(otlp_endpoint: Option<&str>, log_format: LogFormat) -> TelemetryConfig {
        TelemetryConfig {
            otlp_endpoint: otlp_endpoint.map(str::to_string),
            service_name: "shiki-server-test".into(),
            log_format,
            trust_incoming_trace_context: false,
        }
    }

    #[test]
    fn telemetry_config_otlp_absent_is_none() {
        // otlp_endpoint 未設定（OTel 無効）の構成を表現できること。
        let cfg = telemetry_config(None, LogFormat::Json);
        assert!(cfg.otlp_endpoint.is_none());
        assert_eq!(cfg.log_format, LogFormat::Json);
    }
}
