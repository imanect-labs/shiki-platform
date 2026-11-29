/// Web（Next.js サーバ）の span を Tempo へ出す前に整える部品。`instrumentation-node.ts` から使う。
///
/// - **受信のトレース文脈を読まない伝搬器**（`IngressTraceContextPropagator`）: 公開入口なので、外部の
///   `traceparent` / `tracestate` は信頼しない。Next.js の計装がヘッダを読むのは全てグローバルの伝搬器の
///   `extract` 経由なので、ここで何も取り出さなければ、span は常に Shiki が発行した新しい trace_id で始まる。
///   上流（shiki-server）へ送る `inject` は W3C Trace Context のまま。
/// - **URL 情報をルートテンプレートだけにするエクスポータ**（`SanitizingSpanExporter`）: span 名・属性・イベント
///   から生パスとクエリを落とし、サーバ span には `http.route`・`http.request.method`・整数の
///   `http.response.status_code` を揃える（api 側 #1380 と同じ語彙。design.md §4.9）。Next.js は `http.route` を
///   span の終了間際に付けるので、終了後（エクスポートの直前）に整える。
import type { Context, TextMapPropagator, TextMapSetter } from "@opentelemetry/api";
import { SpanKind, type Attributes, type AttributeValue } from "@opentelemetry/api";
import { W3CTraceContextPropagator, type ExportResult } from "@opentelemetry/core";
import type { ReadableSpan, SpanExporter, TimedEvent } from "@opentelemetry/sdk-trace-base";

/// 受信は捨て、送信だけ W3C Trace Context で書く伝搬器。
export class IngressTraceContextPropagator implements TextMapPropagator {
  private readonly w3c = new W3CTraceContextPropagator();

  inject(context: Context, carrier: unknown, setter: TextMapSetter): void {
    this.w3c.inject(context, carrier, setter);
  }

  /// 外部のヘッダからは何も取り出さない（受け取った context をそのまま返す）。
  extract(context: Context): Context {
    return context;
  }

  fields(): string[] {
    return this.w3c.fields();
  }
}

/// 生のパス・URL・クエリを持つ属性。値ごと落とす。
const RAW_URL_KEYS = new Set([
  "http.target",
  "http.url",
  "url.full",
  "url.path",
  "url.query",
  "url.fragment",
  "url.original",
  // 参照元（ブラウザの前のページの URL）。
  "http.referer",
  "http.request.header.referer",
  // @vercel/otel が fetch・サーバ span に付ける（値は URL・生パス）。
  "resource.name",
  // Next.js の span 名の控え（`GET /drive/0f3a…` の形）。
  "next.span_name",
]);

/// ルートテンプレートを持つ属性。値は生パスではないので残す。
const ROUTE_KEYS = ["http.route", "next.route"] as const;

/// span 1 本を、URL 情報がルートテンプレートだけの形にする。
export function sanitizeSpan(span: ReadableSpan): ReadableSpan {
  const route = routeOf(span.attributes);
  const attributes = sanitizeAttributes(span.attributes, route);
  let name: string;
  if (span.kind === SpanKind.SERVER) {
    const method = stringAttr(span.attributes, "http.request.method") ?? stringAttr(span.attributes, "http.method");
    if (method) attributes["http.request.method"] = method;
    const status = span.attributes["http.response.status_code"] ?? span.attributes["http.status_code"];
    const code = typeof status === "string" ? Number.parseInt(status, 10) : status;
    if (typeof code === "number" && Number.isInteger(code)) attributes["http.response.status_code"] = code;
    if (route) attributes["http.route"] = route;
    name = [method, route].filter(Boolean).join(" ") || scrubText(span.name, route);
  } else {
    name = scrubText(span.name, route);
  }
  const events = span.events.map((e) => sanitizeEvent(e, route));
  // ReadableSpan は getter を持つ実装もあるので、展開せず必要なものを明示して写す。
  return {
    name,
    kind: span.kind,
    spanContext: () => span.spanContext(),
    parentSpanContext: span.parentSpanContext,
    startTime: span.startTime,
    endTime: span.endTime,
    status: span.status.message ? { ...span.status, message: scrubText(span.status.message, route) } : span.status,
    attributes,
    links: span.links,
    events,
    duration: span.duration,
    ended: span.ended,
    resource: span.resource,
    instrumentationScope: span.instrumentationScope,
    droppedAttributesCount: span.droppedAttributesCount,
    droppedEventsCount: span.droppedEventsCount,
    droppedLinksCount: span.droppedLinksCount,
  };
}

function sanitizeEvent(event: TimedEvent, route: string | undefined): TimedEvent {
  if (!event.attributes) return { ...event, name: scrubText(event.name, route) };
  return { ...event, name: scrubText(event.name, route), attributes: sanitizeAttributes(event.attributes, route) };
}

function sanitizeAttributes(src: Attributes, route: string | undefined): Attributes {
  const out: Attributes = {};
  for (const [key, value] of Object.entries(src)) {
    if (RAW_URL_KEYS.has(key)) continue;
    if ((ROUTE_KEYS as readonly string[]).includes(key)) {
      out[key] = value;
      continue;
    }
    out[key] = scrubValue(value, route);
  }
  return out;
}

function scrubValue(value: AttributeValue | undefined, route: string | undefined): AttributeValue | undefined {
  if (typeof value === "string") return scrubText(value, route);
  if (Array.isArray(value)) {
    return value.map((v) => (typeof v === "string" ? scrubText(v, route) : v)) as AttributeValue;
  }
  return value;
}

/// 文字列に埋め込まれた URL・生パス・クエリ・フラグメントを落とす（span 名・属性・イベント・status の message に使う）。
///
/// - 絶対 URL（`scheme://user:pass@host:port/path?query#frag`）は `scheme://host:port` だけにする。
/// - `/` で始まる語（生パス）は落とす。語の始まりは行頭か、英数字・`.`・`~`・`%`・`-`・`_` 以外の文字の直後
///   （空白・括弧・引用符・`=`・`:`・`,`・`>` など。例外メッセージの `(GET /files/…)`・`url="/x?y"` に当たる）。
///   `text/html` のような語の途中の `/` は残す。ルートテンプレートと同じパスは残す（クエリ・フラグメントは落とす）。
/// - クエリ・フラグメント（`?…`・`#…`）は、括弧・カンマ・波括弧を含んでも空白・引用符・`<>` まで丸ごと落とす。
///   パスの付かないクエリ（`?code=…`）も落とす。
/// `/` で始まらない相対パス（`files/0f3a…`）は普通の文と区別できないので対象外（属性のキーで落とす）。
export function scrubText(text: string, route?: string): string {
  return text
    .replace(SCRUB_PATTERN, (_whole, scheme?: string, host?: string, lead?: string, path?: string) => {
      if (scheme !== undefined) return `${scheme}${host}`;
      if (path !== undefined) return path === route ? `${lead}${path}` : (lead ?? "");
      return "";
    })
    .replace(/\s{2,}/g, " ")
    .trim();
}

/// 1) 絶対 URL（＋パス・クエリ・フラグメント）、2) 語の始まりの `/` から続く生パス（＋クエリ・フラグメント）、
/// 3) パスの付かないクエリ。クエリ・フラグメントの部分は空白・引用符・`<>` までを丸ごと含める。
const SCRUB_PATTERN =
  /\b([a-z][a-z0-9+.-]*:\/\/)(?:[^\s/?#@]*@)?([^\s/?#@"'`<>()]+)[^\s"'`<>?#()]*(?:[?#][^\s"'`<>]*)?|(^|[^\w.~%-])(\/[^\s"'`()<>{},?#]*)(?:[?#][^\s"'`<>]*)?|\?[^\s"'`<>]+/gi;

function routeOf(attributes: Attributes): string | undefined {
  for (const key of ROUTE_KEYS) {
    const value = stringAttr(attributes, key);
    if (value) return value;
  }
  return undefined;
}

function stringAttr(attributes: Attributes, key: string): string | undefined {
  const value = attributes[key];
  return typeof value === "string" && value ? value : undefined;
}

/// 送る前に span を `sanitizeSpan` で整えるエクスポータ。
export class SanitizingSpanExporter implements SpanExporter {
  constructor(private readonly inner: SpanExporter) {}

  export(spans: ReadableSpan[], resultCallback: (result: ExportResult) => void): void {
    this.inner.export(spans.map(sanitizeSpan), resultCallback);
  }

  shutdown(): Promise<void> {
    return this.inner.shutdown();
  }

  forceFlush(): Promise<void> {
    return this.inner.forceFlush?.() ?? Promise.resolve();
  }
}
