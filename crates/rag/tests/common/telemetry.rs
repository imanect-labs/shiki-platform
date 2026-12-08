//! 観測（メトリクス・span・ログ）をテストで捕まえるヘルパ。
//!
//! rag と agent-core の結合テストが `#[path]` で読み込む（`common/mod.rs` からは読まない）。
//!
//! - メトリクス: プロセス全体の global MeterProvider をインメモリ exporter 付きで 1 回だけ置く。
//!   同じプロセスの並行テストの計上も混ざるので、比べるときは前後の差分で見る。
//! - span・ログ: スレッドローカルの subscriber（`set_default`）。`#[tokio::test]`（current_thread）
//!   の中でだけ使う。OTel の layer も重ね、span の trace_id とログの trace_id を突き合わせられる。

#![allow(
    dead_code,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::pedantic
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData};
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::Layer;

// ---- メトリクス ----

struct Meters {
    provider: SdkMeterProvider,
    exporter: InMemoryMetricExporter,
}

fn meters() -> &'static Meters {
    static M: OnceLock<Meters> = OnceLock::new();
    M.get_or_init(|| {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_reader(PeriodicReader::builder(exporter.clone()).build())
            .build();
        opentelemetry::global::set_meter_provider(provider.clone());
        Meters { provider, exporter }
    })
}

/// global MeterProvider を置く（計上より前に呼ぶ）。
pub fn install_meter() {
    let _ = meters();
}

/// カウンタ `name` の各データ点（属性 → 値）の現在の累計。
pub fn counter_points(name: &str) -> Vec<(BTreeMap<String, String>, u64)> {
    let m = meters();
    m.provider.force_flush().unwrap();
    let finished = m.exporter.get_finished_metrics().unwrap();
    // 累積（cumulative）なので最後のエクスポートだけ見ればよい。
    let Some(last) = finished.last() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for scope in last.scope_metrics() {
        for metric in scope.metrics() {
            if metric.name() != name {
                continue;
            }
            if let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() {
                for p in sum.data_points() {
                    let attrs = p
                        .attributes()
                        .map(|kv| (kv.key.to_string(), kv.value.to_string()))
                        .collect();
                    out.push((attrs, p.value()));
                }
            }
        }
    }
    out
}

/// `rag.search.results{outcome, reason, source}` の累計。
pub fn search_results(outcome: &str, reason: &str, source: &str) -> u64 {
    counter_points("rag.search.results")
        .into_iter()
        .filter(|(a, _)| {
            a.get("outcome").map(String::as_str) == Some(outcome)
                && a.get("reason").map(String::as_str) == Some(reason)
                && a.get("source").map(String::as_str) == Some(source)
        })
        .map(|(_, v)| v)
        .sum()
}

/// カウンタ `name` の全データ点の属性の値（本文が漏れていないかの検査用）。
pub fn counter_attr_values(name: &str) -> Vec<String> {
    counter_points(name)
        .into_iter()
        .flat_map(|(a, _)| a.into_values())
        .collect()
}

// ---- span・ログ ----

/// 捕まえた span（名前と属性）。
#[derive(Debug, Clone, Default)]
pub struct CapturedSpan {
    pub name: String,
    pub fields: BTreeMap<String, String>,
}

/// 捕まえたログ（target・本文・フィールド）。
#[derive(Debug, Clone, Default)]
pub struct CapturedEvent {
    pub message: String,
    pub fields: BTreeMap<String, String>,
}

#[derive(Default, Clone)]
pub struct Captured {
    spans: Arc<Mutex<BTreeMap<u64, CapturedSpan>>>,
    events: Arc<Mutex<Vec<CapturedEvent>>>,
}

impl Captured {
    pub fn spans(&self, name: &str) -> Vec<CapturedSpan> {
        self.spans
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.name == name)
            .cloned()
            .collect()
    }

    pub fn events(&self) -> Vec<CapturedEvent> {
        self.events.lock().unwrap().clone()
    }

    /// 捕まえた span 属性・ログのフィールドと本文の全値（本文が漏れていないかの検査用）。
    pub fn all_values(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .spans
            .lock()
            .unwrap()
            .values()
            .flat_map(|s| s.fields.values().cloned())
            .collect();
        for e in self.events() {
            v.push(e.message.clone());
            v.extend(e.fields.values().cloned());
        }
        v
    }
}

struct Fields<'a>(&'a mut BTreeMap<String, String>, Option<&'a mut String>);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.put(field, format!("{value:?}"));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, value.to_string());
    }
}

impl Fields<'_> {
    fn put(&mut self, field: &Field, value: String) {
        if field.name() == "message" {
            if let Some(m) = self.1.as_deref_mut() {
                *m = value;
                return;
            }
        }
        self.0.insert(field.name().to_string(), value);
    }
}

struct CaptureLayer(Captured);

impl<S> Layer<S> for CaptureLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _ctx: Context<'_, S>) {
        let mut span = CapturedSpan {
            name: attrs.metadata().name().to_string(),
            ..CapturedSpan::default()
        };
        attrs.record(&mut Fields(&mut span.fields, None));
        self.0.spans.lock().unwrap().insert(id.into_u64(), span);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _ctx: Context<'_, S>) {
        if let Some(span) = self.0.spans.lock().unwrap().get_mut(&id.into_u64()) {
            values.record(&mut Fields(&mut span.fields, None));
        }
    }

    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut e = CapturedEvent::default();
        event.record(&mut Fields(&mut e.fields, Some(&mut e.message)));
        self.0.events.lock().unwrap().push(e);
    }
}

/// スレッドローカルに span・ログの捕捉と OTel の tracer を置く。返り値を持っている間だけ有効。
pub struct Capture {
    pub captured: Captured,
    pub spans: InMemorySpanExporter,
    _provider: SdkTracerProvider,
    _guard: tracing::subscriber::DefaultGuard,
}

#[must_use]
pub fn capture() -> Capture {
    let captured = Captured::default();
    let spans = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(spans.clone())
        .build();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::registry()
            .with(CaptureLayer(captured.clone()))
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("it"))),
    );
    Capture {
        captured,
        spans,
        _provider: provider,
        _guard: guard,
    }
}

impl Capture {
    /// OTel 側に出た span `name` の trace_id（16 進）。
    pub fn otel_trace_ids(&self, name: &str) -> Vec<String> {
        self.spans
            .get_finished_spans()
            .unwrap()
            .into_iter()
            .filter(|s| s.name == name)
            .map(|s| s.span_context.trace_id().to_string())
            .collect()
    }
}
