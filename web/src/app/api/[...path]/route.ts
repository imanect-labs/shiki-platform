/// `/api/*` の BFF 中継（shiki-server の `/*` へ素通しする・2-D-P3-6）。
///
/// next.config.mjs の rewrites の素通しは、shiki-server に届かない（停止・再起動中）と本文なしの **500** を返し、
/// 画面は「サーバーエラー（500）」としか言えなかった。このルートで中継し、上流に繋がらないときは
/// **503 ＋ `Retry-After`** と構造化した本文（`code: "upstream_unavailable"`）を返す。届いた応答は状態・本文・
/// ヘッダをそのまま返す（認可・検証はすべて shiki-server 側。中身は読まない・書き換えない）。
///
/// 個別の中継（購読の SSE・CSV 取込）は、より具体的なルートとして先に解決される。
///
/// 1 リクエストごとに問い合わせ番号（`x-shiki-inquiry-id`・UUID v4）を発行する。ブラウザが送ってきた同名ヘッダは
/// 捨てて付け直し、上流へ渡し、応答ヘッダでブラウザへ返す（503 の置き換えにも付ける）。ドライブの名前検索・本文検索と、
/// 全ルートの中継エラーだけ JSON のログ行を 1 行出す（`lib/inquiry.ts`・docs/guides/tracing.md）。

import { trace } from "@opentelemetry/api";

import { isGatewayFailure, upstreamUnavailable } from "@/lib/bff-upstream";
import {
  classifyFetchFailure,
  classifyOperation,
  INQUIRY_HEADER,
  newInquiryId,
  shouldRecord,
  writeLogLine,
  type RelayOutcome,
} from "@/lib/inquiry";
import { dropTraceHeaders } from "@/lib/trace-headers";

export const dynamic = "force-dynamic";
export const runtime = "nodejs";

const BACKEND = process.env.BACKEND_ORIGIN ?? "http://localhost:8080";
/// 上流へ渡さないヘッダ（接続ごとのもの・宛先で変わるもの）。圧縮は上流に任せず、ここで展開した本文を返す。
const HOP_REQ = ["host", "connection", "keep-alive", "transfer-encoding", "upgrade", "accept-encoding", "content-length"];
/// 返さないヘッダ（fetch が本文を展開済みなので長さ・符号化は付け直させる）。
const HOP_RES = ["connection", "keep-alive", "transfer-encoding", "upgrade", "content-encoding", "content-length", "set-cookie"];

async function proxy(req: Request): Promise<Response> {
  const url = new URL(req.url);
  // `/api` を外した残り（エンコードはブラウザが送ったまま）。
  const path = url.pathname.replace(/^\/api(?=\/|$)/, "") || "/";
  const target = `${BACKEND}${path}${url.search}`;
  const headers = new Headers(req.headers);
  for (const h of HOP_REQ) headers.delete(h);
  // 外部のトレース文脈は引き継がない（OTel が有効なら fetch の計装が Shiki 発行の traceparent を付ける）。
  dropTraceHeaders(headers);
  // 問い合わせ番号はここで発行する（ブラウザが送ってきた値は使わない）。
  const inquiryId = newInquiryId();
  headers.set(INQUIRY_HEADER, inquiryId);
  const operation = classifyOperation(req.method, path, url.searchParams);
  const startedAt = performance.now();
  // 記録する操作と中継エラーだけ 1 行書く（生 URL・クエリは書かない）。
  const record = (status: number, outcome: RelayOutcome) => {
    if (!shouldRecord(operation, outcome)) return;
    const ctx = trace.getActiveSpan()?.spanContext();
    writeLogLine("bff.relay", {
      inquiry_id: inquiryId,
      operation,
      status,
      outcome,
      upstream_ms: Math.round(performance.now() - startedAt),
      ...(ctx && trace.isSpanContextValid(ctx) ? { trace_id: ctx.traceId } : {}),
    });
  };
  const hasBody = req.method !== "GET" && req.method !== "HEAD";
  let upstream: Response;
  try {
    upstream = await fetch(target, {
      method: req.method,
      headers,
      body: hasBody ? req.body : undefined,
      // 本文を流したまま送る（大きなアップロードを手元に溜めない）。
      ...(hasBody ? { duplex: "half" } : {}),
      redirect: "manual",
      cache: "no-store",
      signal: req.signal,
    } as RequestInit & { duplex?: "half" });
  } catch (e) {
    // ブラウザが離れた（中止）なら返す先は無い。
    if (req.signal.aborted) {
      record(499, "client_aborted");
      return new Response(null, { status: 499, headers: { [INQUIRY_HEADER]: inquiryId } });
    }
    // 接続できなかった（届いていない）か、送信後に切れた（届いている場合がある）かを分けて記録する。応答はどちらも 503。
    record(503, classifyFetchFailure(e));
    return upstreamUnavailable(inquiryId);
  }
  const out = new Headers();
  upstream.headers.forEach((v, k) => {
    if (!HOP_RES.includes(k.toLowerCase())) out.set(k, v);
  });
  // HEAD の長さは本文の代わりの答え（地図データの大きさなど）なので、圧縮されていなければそのまま返す。
  const length = upstream.headers.get("content-length");
  if (req.method === "HEAD" && length !== null && !upstream.headers.has("content-encoding")) out.set("content-length", length);
  for (const c of upstream.headers.getSetCookie()) out.append("set-cookie", c);
  // 上流の手前の経路（ロードバランサ等）の 502/504 も、届かなかったものとして同じ案内にする。
  if (isGatewayFailure(upstream)) {
    // 置き換えるので、経路が返した本文は読まずに捨てる。
    void upstream.body?.cancel().catch(() => {});
    record(503, "gateway_failure");
    return upstreamUnavailable(inquiryId);
  }
  // 上流が同名ヘッダを返しても、この中継が発行した番号で上書きする。
  out.set(INQUIRY_HEADER, inquiryId);
  record(upstream.status, "upstream");
  return new Response(req.method === "HEAD" ? null : upstream.body, {
    status: upstream.status,
    statusText: upstream.statusText,
    headers: out,
  });
}

export const GET = proxy;
export const HEAD = proxy;
export const POST = proxy;
export const PUT = proxy;
export const PATCH = proxy;
export const DELETE = proxy;
export const OPTIONS = proxy;
