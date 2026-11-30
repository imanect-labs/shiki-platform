/// Next.js サーバ（nodejs ランタイム）の OpenTelemetry 計装。`instrumentation.ts` の `register` から読み込む。
///
/// - `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` か `OTEL_EXPORTER_OTLP_ENDPOINT` が空なら**何もしない**（エクスポートしない・
///   fetch も差し替えない＝計装前と同じ動き）。宛先は OTLP/HTTP（collector の 4318）。
/// - **公開入口なので、外部の `traceparent` / `tracestate` は読まない**（`IngressTraceContextPropagator`）。Next.js の
///   span は常に Shiki が発行した trace_id で始まる。中継の route handler と middleware（rewrites の素通し）は、
///   上流へ送るヘッダからも外部の値を落とす（`lib/trace-headers.ts`）。
/// - BFF の中継（`/api/*` の route handler）が shiki-server に送る fetch に、Shiki 発行の W3C `traceparent` を付け、
///   shiki-server のリクエスト span が Next.js の span の下につながるようにする。付けるのは `BACKEND_ORIGIN` 宛てだけ
///   （外部にはトレースの識別子を漏らさない）。api が受信値を継続するのは `telemetry.trust_incoming_trace_context` を
///   有効にしたときだけ（docs/guides/tracing.md「信頼境界」）。
/// - span の URL 情報はルートテンプレートだけにして出す（`SanitizingSpanExporter`）。
/// - next.config.mjs の rewrites（`/auth/*` の素通し・共同編集の WebSocket）は route handler を通らないので、
///   Next.js のリクエスト span の下には入らない。内部プロキシの送信（node:http）にこの計装が `http GET` の span を
///   張り、その span を親とする `traceparent` が付く（Next.js のリクエスト span とは別のトレースになる）。
/// - ブラウザ側の計装は対象外。
import { parseKeyPairsIntoRecord } from "@opentelemetry/core";
import { BatchSpanProcessor, type SpanExporter } from "@opentelemetry/sdk-trace-base";
import { OTLPHttpJsonTraceExporter, OTLPHttpProtoTraceExporter, registerOTel } from "@vercel/otel";

import { IngressTraceContextPropagator, SanitizingSpanExporter } from "./instrumentation-sanitize";

/// 呼ぶ側（`instrumentation.ts`）が OTLP の宛先の有無を確かめてから呼ぶ。
export function registerNodeOTel(): void {
  const backend = backendOrigin(process.env.BACKEND_ORIGIN);
  registerOTel({
    serviceName: process.env.OTEL_SERVICE_NAME || "shiki-web",
    // 受信のトレース文脈は読まず、送信（BACKEND_ORIGIN 宛ての fetch）にだけ書く。
    propagators: [new IngressTraceContextPropagator()],
    // "auto"（素のエクスポート）は使わず、URL 情報を整えてから出す。
    spanProcessors: [new BatchSpanProcessor(new SanitizingSpanExporter(otlpTraceExporter(process.env)))],
    instrumentationConfig: {
      // 前方一致で比べるので、末尾の `/` まで含めて別ポート・別ホストの取り違えを防ぐ。
      // 宛先が読めないときは、どこにも付けない（span のエクスポートは続ける）。
      fetch: { propagateContextUrls: backend ? [`${backend}/`] : [] },
    },
  });
}

/// `BACKEND_ORIGIN` の origin。中継（`app/api/**/route.ts`）と同じく、未設定なら既定の `http://localhost:8080`。
/// 空（空白だけ）なら中継先が無いので、どこにも付けない。
/// URL として読めない値でもサーバの起動は止めない（計装は観測のための付け足しなので）。
function backendOrigin(raw: string | undefined): string | null {
  if (raw === undefined) return "http://localhost:8080";
  if (!raw.trim()) return null;
  try {
    return new URL(raw.trim()).origin;
  } catch {
    console.warn("[instrumentation] BACKEND_ORIGIN を URL として読めません。traceparent は付けません。");
    return null;
  }
}

/// OTLP/HTTP のエクスポータ。@vercel/otel の "auto" と同じ環境変数を同じ優先順で読む
/// （宛先・プロトコル・ヘッダ。トレース専用の値が共通の値より優先）。
export function otlpTraceExporter(env: NodeJS.ProcessEnv): SpanExporter {
  const url =
    env.OTEL_EXPORTER_OTLP_TRACES_ENDPOINT?.trim() ||
    `${(env.OTEL_EXPORTER_OTLP_ENDPOINT ?? "").trim().replace(/\/+$/, "")}/v1/traces`;
  const headers = {
    ...(env.OTEL_EXPORTER_OTLP_HEADERS ? parseKeyPairsIntoRecord(env.OTEL_EXPORTER_OTLP_HEADERS) : {}),
    ...(env.OTEL_EXPORTER_OTLP_TRACES_HEADERS ? parseKeyPairsIntoRecord(env.OTEL_EXPORTER_OTLP_TRACES_HEADERS) : {}),
  };
  const protocol = env.OTEL_EXPORTER_OTLP_TRACES_PROTOCOL ?? env.OTEL_EXPORTER_OTLP_PROTOCOL ?? "http/protobuf";
  if (protocol === "http/json") return new OTLPHttpJsonTraceExporter({ url, headers });
  if (protocol !== "http/protobuf") {
    console.warn(`[instrumentation] 未対応の OTLP プロトコル ${protocol} です。http/protobuf で送ります。`);
  }
  return new OTLPHttpProtoTraceExporter({ url, headers });
}
