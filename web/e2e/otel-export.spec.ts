import { spawn, type ChildProcess } from "node:child_process";
import { createServer, type IncomingHttpHeaders, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import path from "node:path";

import { SpanKind } from "@opentelemetry/api";
import type { ReadableSpan } from "@opentelemetry/sdk-trace-base";
import { expect, test } from "@playwright/test";
import { NextRequest } from "next/server";

import { sanitizeSpan, scrubText } from "../src/instrumentation-sanitize";
import { middleware } from "../src/middleware";

/// Web（Next.js サーバ）のトレースの信頼境界とエクスポートの中身を確かめる（docs/guides/tracing.md「信頼境界」）。
///
/// ビルド済みの web を、偽の OTLP collector（http/json）と偽の上流（shiki-server の代わり）に向けて別ポートで
/// 起動し、外部の `traceparent` / `tracestate` / `baggage` 付きでリクエストを送る。確かめること:
///   - Next.js の span は外部の trace_id を使わず、Shiki が発行した trace_id で始まる
///   - 中継が上流へ送る `traceparent` は Shiki 発行（Next.js の span と同じ trace_id）。外部の値は送らない
///   - span 名・属性・イベントに生パスとクエリが出ず、`http.route` と整数の `http.response.status_code` で絞れる
/// compose（Keycloak・shiki-server）は使わない。

const WEB_DIR = path.resolve(__dirname, "..");
const EXT_TRACE_ID = "0af7651916cd43dd8448eb211c80319c";
const EXT_SPAN_ID = "b7ad6b7169203331";
const EXT_HEADERS = {
  traceparent: `00-${EXT_TRACE_ID}-${EXT_SPAN_ID}-01`,
  tracestate: "ext=leak",
  baggage: "user=leak",
};

type OtlpValue = { stringValue?: string; intValue?: number | string; boolValue?: boolean; doubleValue?: number };
type OtlpAttr = { key: string; value: OtlpValue };
type OtlpSpan = {
  traceId: string;
  spanId: string;
  parentSpanId?: string;
  name: string;
  kind: number;
  attributes?: OtlpAttr[];
  events?: { name: string; attributes?: OtlpAttr[] }[];
};

/// OTLP/JSON の ID は hex（仕様）か base64（古い実装）。比べやすいよう hex に揃える。
function hexId(id: string | undefined): string {
  if (!id) return "";
  if (/^[0-9a-f]+$/i.test(id)) return id.toLowerCase();
  return Buffer.from(id, "base64").toString("hex");
}

function attr(span: OtlpSpan, key: string): OtlpValue | undefined {
  return span.attributes?.find((a) => a.key === key)?.value;
}

async function listen(server: Server): Promise<number> {
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return (server.address() as AddressInfo).port;
}

async function freePort(): Promise<number> {
  const s = createServer();
  const port = await listen(s);
  await new Promise((r) => s.close(r));
  return port;
}

/// 偽の OTLP collector。受け取った span をためる。
async function startCollector(): Promise<{ port: number; spans: OtlpSpan[]; server: Server }> {
  const spans: OtlpSpan[] = [];
  const server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c));
    req.on("end", () => {
      const body = JSON.parse(Buffer.concat(chunks).toString("utf8")) as {
        resourceSpans?: { scopeSpans?: { spans?: OtlpSpan[] }[] }[];
      };
      for (const rs of body.resourceSpans ?? []) for (const ss of rs.scopeSpans ?? []) spans.push(...(ss.spans ?? []));
      res.writeHead(200, { "content-type": "application/json" }).end("{}");
    });
  });
  return { port: await listen(server), spans, server };
}

/// 偽の上流（shiki-server の代わり）。受け取ったリクエストのヘッダをためる。
async function startBackend(): Promise<{ port: number; seen: IncomingHttpHeaders[]; server: Server }> {
  const seen: IncomingHttpHeaders[] = [];
  const server = createServer((req, res) => {
    seen.push(req.headers);
    req.resume();
    res.writeHead(200, { "content-type": "application/json" }).end("{}");
  });
  return { port: await listen(server), seen, server };
}

/// ビルド済みの web を別ポートで起動し、応答が返るまで待つ。
async function startWeb(env: Record<string, string>): Promise<{ origin: string; proc: ChildProcess }> {
  const port = await freePort();
  const proc = spawn(path.join(WEB_DIR, "node_modules/.bin/next"), ["start", "-p", String(port)], {
    cwd: WEB_DIR,
    env: { ...process.env, NODE_ENV: "production", ...env },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let log = "";
  proc.stdout?.on("data", (c: Buffer) => (log += c.toString()));
  proc.stderr?.on("data", (c: Buffer) => (log += c.toString()));
  const origin = `http://127.0.0.1:${port}`;
  const deadline = Date.now() + 60_000;
  for (;;) {
    try {
      await fetch(`${origin}/login`, { redirect: "manual" });
      return { origin, proc };
    } catch {
      if (Date.now() > deadline || proc.exitCode !== null) throw new Error(`web が起動しません:\n${log}`);
      await new Promise((r) => setTimeout(r, 250));
    }
  }
}

function stop(proc: ChildProcess | undefined) {
  if (proc && proc.exitCode === null) proc.kill("SIGTERM");
}

function traceIdOf(traceparent: string | string[] | undefined): string {
  return String(traceparent ?? "").split("-")[1] ?? "";
}

test.describe("Web のトレース（OTel 有効）", () => {
  let collector: Awaited<ReturnType<typeof startCollector>>;
  let backend: Awaited<ReturnType<typeof startBackend>>;
  let web: Awaited<ReturnType<typeof startWeb>>;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    collector = await startCollector();
    backend = await startBackend();
    web = await startWeb({
      OTEL_EXPORTER_OTLP_ENDPOINT: `http://127.0.0.1:${collector.port}`,
      OTEL_EXPORTER_OTLP_PROTOCOL: "http/json",
      OTEL_BSP_SCHEDULE_DELAY: "200",
      BACKEND_ORIGIN: `http://127.0.0.1:${backend.port}`,
    });
  });

  test.afterAll(async () => {
    stop(web?.proc);
    collector?.server.close();
    backend?.server.close();
  });

  test("外部のトレース文脈を捨て、URL 情報はルートテンプレートだけを出す", async () => {
    test.setTimeout(60_000);
    // 中継（/api/* の route handler）。生の ID とクエリを持つ。
    const relayed = await fetch(`${web.origin}/api/files/RAWID-relay?q=SECRET-relay`, { headers: EXT_HEADERS });
    expect(relayed.status).toBe(200);
    // ページ（クエリ付き）・ログイン誘導（middleware の 307）・存在しないパス。
    const page = await fetch(`${web.origin}/login?next=%2Fdrive%2FRAWID-page`, { headers: EXT_HEADERS });
    expect(page.status).toBe(200);
    const redirect = await fetch(`${web.origin}/drive/RAWID-redirect?x=SECRET-redirect`, {
      headers: EXT_HEADERS,
      redirect: "manual",
    });
    expect(redirect.status).toBe(307);
    // 存在しないパスは、ログイン済み扱い（Cookie あり）にして middleware を通し、404 まで描画させる。
    const missing = await fetch(`${web.origin}/no-such-RAWID-missing?y=SECRET-missing`, {
      headers: { ...EXT_HEADERS, cookie: "shiki_session=dummy" },
    });
    expect(missing.status).toBe(404);

    // 上流には Shiki 発行の traceparent だけが届く（外部の値・tracestate・baggage は届かない）。
    expect(backend.seen).toHaveLength(1);
    const upstream = backend.seen[0];
    expect(upstream.traceparent).toMatch(/^00-[0-9a-f]{32}-[0-9a-f]{16}-0[01]$/);
    const shikiTraceId = traceIdOf(upstream.traceparent);
    expect(shikiTraceId).not.toBe(EXT_TRACE_ID);
    expect(upstream.tracestate ?? "").not.toContain("ext=leak");
    expect(upstream.baggage).toBeUndefined();

    // 各ルートのサーバ span がエクスポートされるまで待つ。
    const serverSpan = (route: string) =>
      collector.spans.find((s) => s.kind === 2 && attr(s, "http.route")?.stringValue === route);
    // middleware を通ったリクエスト（ログイン誘導の 307 と、Cookie 付きの 404）は、それぞれ middleware のサーバ span
    // （`next.bubble`。ルートを持たないので名前はメソッドだけ）を出す。全部が届いてから中身を調べる
    // （届く前に調べると、漏れていても見逃す）。
    const middlewareSpans = () =>
      collector.spans.filter((s) => s.kind === 2 && attr(s, "next.bubble")?.boolValue === true);
    await expect
      .poll(
        () => ({
          routes: ["/api/[...path]/route", "/login", "/404"].filter((r) => serverSpan(r)),
          middleware: middlewareSpans().length,
        }),
        { timeout: 20_000 },
      )
      .toEqual({ routes: ["/api/[...path]/route", "/login", "/404"], middleware: 2 });

    // どの span も外部の trace_id・親を使わない。
    for (const s of collector.spans) {
      expect(hexId(s.traceId)).not.toBe(EXT_TRACE_ID);
      expect(hexId(s.parentSpanId)).not.toBe(EXT_SPAN_ID);
    }

    // 中継のサーバ span: ルートテンプレート（app router の route handler は Next.js が `/route` を付けて名乗る）・
    // 整数の status・上流と同じ trace_id。
    const relay = serverSpan("/api/[...path]/route")!;
    expect(relay.name).toBe("GET /api/[...path]/route");
    expect(attr(relay, "http.request.method")?.stringValue).toBe("GET");
    expect(Number(attr(relay, "http.response.status_code")?.intValue)).toBe(200);
    expect(attr(relay, "http.response.status_code")?.stringValue).toBeUndefined();
    expect(hexId(relay.traceId)).toBe(shikiTraceId);

    // 404 はルート `/404` と整数の 404 で絞れる。middleware の span は生パスを持たずメソッドだけ。
    const notFound = serverSpan("/404")!;
    expect(notFound.name).toBe("GET /404");
    expect(Number(attr(notFound, "http.response.status_code")?.intValue)).toBe(404);
    for (const s of middlewareSpans()) expect(s.name).toBe("GET");

    const login = serverSpan("/login")!;
    expect(login.name).toBe("GET /login");
    expect(Number(attr(login, "http.response.status_code")?.intValue)).toBe(200);

    // 名前・属性・イベントのどこにも生パス・クエリ・外部の値が出ない。
    const dump = JSON.stringify(collector.spans);
    for (const raw of ["RAWID-", "SECRET-", "no-such-", "/api/files", "/drive/", EXT_TRACE_ID, "leak"]) {
      expect(dump, `span に ${raw} が出ている`).not.toContain(raw);
    }
  });
});

test.describe("Web のトレース（OTel 無効）", () => {
  let backend: Awaited<ReturnType<typeof startBackend>>;
  let web: Awaited<ReturnType<typeof startWeb>>;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    backend = await startBackend();
    web = await startWeb({
      OTEL_EXPORTER_OTLP_ENDPOINT: "",
      OTEL_EXPORTER_OTLP_TRACES_ENDPOINT: "",
      BACKEND_ORIGIN: `http://127.0.0.1:${backend.port}`,
    });
  });

  test.afterAll(async () => {
    stop(web?.proc);
    backend?.server.close();
  });

  test("中継は外部のトレース文脈ヘッダを上流へ渡さない", async () => {
    const res = await fetch(`${web.origin}/api/me`, { headers: EXT_HEADERS });
    expect(res.status).toBe(200);
    expect(backend.seen).toHaveLength(1);
    expect(backend.seen[0].traceparent).toBeUndefined();
    expect(backend.seen[0].tracestate).toBeUndefined();
    expect(backend.seen[0].baggage).toBeUndefined();
  });
});

test.describe("middleware（rewrites の素通し）", () => {
  /// `NextResponse.next({ request: { headers } })` は上流へ渡すヘッダを `x-middleware-override-headers` に並べる。
  function forwarded(res: Response): string[] {
    return (res.headers.get("x-middleware-override-headers") ?? "").split(",").filter(Boolean);
  }

  for (const pathname of ["/auth/callback?code=x", "/api/collab/docs/d1/ws"]) {
    test(`${pathname} は外部のトレース文脈ヘッダを落として素通しする`, () => {
      const req = new NextRequest(`http://web.test${pathname}`, { headers: { ...EXT_HEADERS, accept: "*/*" } });
      const res = middleware(req);
      expect(res.headers.get("location")).toBeNull();
      expect(res.headers.get("x-middleware-next")).toBe("1");
      expect(forwarded(res)).toContain("accept");
      for (const h of Object.keys(EXT_HEADERS)) expect(forwarded(res)).not.toContain(h);
    });
  }

  test("トレース文脈ヘッダが無ければヘッダを書き換えない", () => {
    const res = middleware(new NextRequest("http://web.test/auth/session"));
    expect(res.headers.get("x-middleware-next")).toBe("1");
    expect(res.headers.get("x-middleware-override-headers")).toBeNull();
  });

  test("保護ルートのログイン誘導は変わらない", () => {
    const res = middleware(new NextRequest("http://web.test/drive?x=1"));
    expect(res.status).toBe(307);
    expect(res.headers.get("location")).toBe("http://web.test/login?next=%2Fdrive%3Fx%3D1");
  });
});

test.describe("span の URL 情報の整形", () => {
  test("文字列に埋め込まれた生パス・クエリ・URL の認証情報を落とす", () => {
    const cases: [string, string, string?][] = [
      // クエリは閉じ括弧ごと落とす（クエリの中の括弧と区別できないので、取りこぼさない側に倒す）。
      ["fetch failed (GET /files/RAWID?x=SECRET)", "fetch failed (GET"],
      ["fetch failed (GET /files/RAWID)", "fetch failed (GET )"],
      ['url="/x/RAWID?y=SECRET" path=/p/RAWID, next', 'url="" path=, next'],
      ["http://user:pass@host:8080/p/RAWID?q=SECRET end", "http://host:8080 end"],
      ["fetch GET https://h.example/a/RAWID?b=SECRET", "fetch GET https://h.example"],
      ["callback ?code=SECRET done", "callback done"],
      // クエリ・フラグメントは括弧・カンマを含んでも丸ごと落とす。
      ["GET /files/RAWID?a=(SECRET),b=SECRET#frag-SECRET end", "GET end"],
      ["see http://h/p/RAWID?x=(SECRET)#SECRET.", "see http://h"],
      // 括弧・引用符以外の区切り（`>`・`|`・`;`）の後ろの生パスも落とす。
      ["a>/x/RAWID|/y/RAWID;/z/RAWID", "a>"],
      // ルートと同じパスでも、付いたクエリは落とす。
      ["render /drive/[id]?x=SECRET", "render /drive/[id]", "/drive/[id]"],
      // 語の途中の `/` とルートテンプレートは残す。
      ["text/html; charset=utf-8", "text/html; charset=utf-8"],
      ["render route (app) /drive/[id]", "render route (app) /drive/[id]", "/drive/[id]"],
    ];
    for (const [input, expected, route] of cases) expect(scrubText(input, route), input).toBe(expected);
  });

  test("例外イベント・status の message・属性から生パスを落とし、サーバ span をルートに揃える", () => {
    const span = {
      name: "GET /drive/RAWID",
      kind: SpanKind.SERVER,
      spanContext: () => ({ traceId: "1".repeat(32), spanId: "2".repeat(16), traceFlags: 1 }),
      startTime: [0, 0],
      endTime: [0, 1],
      duration: [0, 1],
      ended: true,
      status: { code: 2, message: "failed: GET /drive/RAWID?x=SECRET" },
      attributes: {
        "http.method": "GET",
        "http.status_code": 500,
        "http.target": "/drive/RAWID?x=SECRET",
        "next.route": "/drive/[id]",
        "error.detail": "at handler (/drive/RAWID)",
        "url.fragment": "token=SECRET",
        "http.request.header.referer": "https://web.example/drive/RAWID?x=SECRET",
      },
      links: [],
      events: [
        {
          name: "exception",
          time: [0, 0],
          attributes: { "exception.message": "fetch http://u:p@api:8080/files/RAWID?SECRET failed" },
        },
      ],
      resource: {},
      instrumentationScope: { name: "next.js" },
      droppedAttributesCount: 0,
      droppedEventsCount: 0,
      droppedLinksCount: 0,
    } as unknown as ReadableSpan;
    const out = sanitizeSpan(span);
    expect(out.name).toBe("GET /drive/[id]");
    expect(out.attributes["http.route"]).toBe("/drive/[id]");
    expect(out.attributes["http.response.status_code"]).toBe(500);
    expect(out.attributes["http.target"]).toBeUndefined();
    expect(out.attributes["url.fragment"]).toBeUndefined();
    expect(out.events[0].attributes?.["exception.message"]).toBe("fetch http://api:8080 failed");
    const dump = JSON.stringify({ name: out.name, attributes: out.attributes, events: out.events, status: out.status });
    for (const raw of ["RAWID", "SECRET", "u:p@"]) expect(dump).not.toContain(raw);
  });
});
