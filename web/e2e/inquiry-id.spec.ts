import { spawn, type ChildProcess } from "node:child_process";
import { createServer, type IncomingHttpHeaders, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import path from "node:path";

import { expect, test, type Request } from "@playwright/test";

import { loginViaKeycloak } from "./helpers";

/// 問い合わせ番号（`x-shiki-inquiry-id`）とブラウザ計測（docs/guides/tracing.md「問い合わせ番号から調べる」）。
///
/// - 合成の上流: ビルド済みの web を偽の上流（shiki-server の代わり）に向けて別ポートで起動し、正常応答・送信後の切断・
///   上流停止で番号が返ること、ブラウザが送った同名ヘッダが使われないこと、受け口の検査、Web の記録（標準出力の JSON 行）の
///   中身を確かめる。ドライブ画面を実際に開き、名前検索・本文検索のブラウザ計測が番号つきで Web の記録になることも確かめる。
/// - 実スタック: compose（Keycloak・shiki-server）でドライブを検索し、受け口への beacon が名前検索・本文検索の別と
///   2 つの時間（応答ヘッダ受信まで・本文受信完了まで）を持ち、受け付けられることを確かめる。

const WEB_DIR = path.resolve(__dirname, "..");
const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
/// ブラウザが持ち込む偽の番号（形式としては正しい UUID v4）。上流にもログにも出てはいけない。
const FORGED = "11111111-1111-4111-8111-111111111111";
/// 記録に出てはいけない検索語・ファイル名（合成）。
const SECRET_QUERY = "synthetic-secret-term";
/// ブラウザ計測のテストで画面から打つ検索語（記録・beacon に出てはいけない）。
const PROBE = "inquiry-probe";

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

/// ブラウザ計測のテストで画面が読む最小限の応答（それ以外のパスは空のオブジェクト）。
const ME = { id: "u-synthetic", roles: [], org: "o-synthetic", tenant_id: "t-synthetic", is_admin: false, can_view_audit: false };

/// 偽の上流。受け取ったヘッダをため、同名ヘッダを返して上書きされることも確かめる。
/// クエリに `drop-connection` を含む要求は、受け取った後で応答せずに接続を切る（送信後の切断）。
async function startBackend(): Promise<{ port: number; seen: IncomingHttpHeaders[]; server: Server }> {
  const seen: IncomingHttpHeaders[] = [];
  const server = createServer((req, res) => {
    seen.push(req.headers);
    req.resume();
    const url = new URL(req.url ?? "/", "http://upstream");
    if (url.search.includes("drop-connection")) {
      req.socket.destroy();
      return;
    }
    let body: unknown = {};
    if (url.pathname === "/me") body = ME;
    else if (url.pathname === "/search") body = { results: [] };
    else if (url.pathname === "/nodes")
      body = url.searchParams.get("q") === SECRET_QUERY
        ? { items: [{ name: `${SECRET_QUERY}.pdf` }], next_cursor: null }
        : { items: [], next_cursor: null };
    res
      .writeHead(200, { "content-type": "application/json", "x-shiki-inquiry-id": FORGED })
      .end(JSON.stringify(body));
  });
  return { port: await listen(server), seen, server };
}

type Web = { origin: string; proc: ChildProcess; lines: () => Record<string, unknown>[] };

/// ビルド済みの web を別ポートで起動する。標準出力の JSON 行を記録として読めるようにする。
async function startWeb(env: Record<string, string>): Promise<Web> {
  const port = await freePort();
  const proc = spawn(path.join(WEB_DIR, "node_modules/.bin/next"), ["start", "-p", String(port)], {
    cwd: WEB_DIR,
    env: { ...process.env, NODE_ENV: "production", OTEL_EXPORTER_OTLP_ENDPOINT: "", ...env },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let log = "";
  proc.stdout?.on("data", (c: Buffer) => (log += c.toString()));
  proc.stderr?.on("data", (c: Buffer) => (log += c.toString()));
  const lines = () =>
    log
      .split("\n")
      .filter((l) => l.startsWith("{"))
      .flatMap((l) => {
        try {
          return [JSON.parse(l) as Record<string, unknown>];
        } catch {
          return [];
        }
      });
  const origin = `http://127.0.0.1:${port}`;
  const deadline = Date.now() + 60_000;
  for (;;) {
    try {
      await fetch(`${origin}/login`, { redirect: "manual" });
      return { origin, proc, lines };
    } catch {
      if (Date.now() > deadline || proc.exitCode !== null) throw new Error(`web が起動しません:\n${log}`);
      await new Promise((r) => setTimeout(r, 250));
    }
  }
}

async function relayLine(web: Web, inquiryId: string): Promise<Record<string, unknown>> {
  await expect.poll(() => web.lines().filter((l) => l.inquiry_id === inquiryId).length).toBe(1);
  return web.lines().find((l) => l.inquiry_id === inquiryId)!;
}

test.describe("問い合わせ番号（合成の上流）", () => {
  let backend: Awaited<ReturnType<typeof startBackend>>;
  let web: Web;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    backend = await startBackend();
    web = await startWeb({ BACKEND_ORIGIN: `http://127.0.0.1:${backend.port}` });
  });

  test.afterAll(async () => {
    if (web?.proc.exitCode === null) web.proc.kill("SIGTERM");
    if (backend?.server.listening) await new Promise((r) => backend.server.close(r));
  });

  test("正常応答: 番号を発行して上流へ渡し、応答で返す。ブラウザの同名ヘッダは使わない", async () => {
    const res = await fetch(`${web.origin}/api/nodes?q=${SECRET_QUERY}&limit=6`, {
      headers: { "x-shiki-inquiry-id": FORGED, cookie: "shiki_session=synthetic" },
    });
    expect(res.status).toBe(200);
    const id = res.headers.get("x-shiki-inquiry-id") ?? "";
    expect(id).toMatch(UUID_V4);
    expect(id).not.toBe(FORGED);
    // 上流へは発行した番号だけが渡る（ブラウザの値は残らない）。
    expect(backend.seen.at(-1)?.["x-shiki-inquiry-id"]).toBe(id);

    const line = await relayLine(web, id);
    expect(line).toMatchObject({ event: "bff.relay", operation: "drive_name_search", status: 200, outcome: "upstream" });
    expect(typeof line.upstream_ms).toBe("number");
    // 生 URL・検索語・ファイル名は記録に入らない。
    const all = JSON.stringify(web.lines());
    expect(all).not.toContain(SECRET_QUERY);
    expect(all).not.toContain("/nodes");
    expect(all).not.toContain(FORGED);
  });

  test("本文検索は content_search、記録しない操作（一覧表示）はログ行を出さない", async () => {
    const search = await fetch(`${web.origin}/api/search`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ query: SECRET_QUERY }),
    });
    const searchId = search.headers.get("x-shiki-inquiry-id") ?? "";
    expect(searchId).toMatch(UUID_V4);
    expect(await relayLine(web, searchId)).toMatchObject({ operation: "content_search", outcome: "upstream" });

    const list = await fetch(`${web.origin}/api/nodes?limit=6`);
    const listId = list.headers.get("x-shiki-inquiry-id") ?? "";
    expect(listId).toMatch(UUID_V4);
    await new Promise((r) => setTimeout(r, 300));
    expect(web.lines().some((l) => l.inquiry_id === listId)).toBe(false);
  });

  test("受け口: 形式どおりの計測だけ受けてログ行にし、それ以外は 400", async () => {
    const ok = {
      kind: "content_search",
      inquiry_id: "22222222-2222-4222-9222-222222222222",
      status: 200,
      outcome: "received",
      headers_ms: 12,
      received_ms: 34,
    };
    const post = (body: string, headers: Record<string, string> = {}) =>
      fetch(`${web.origin}/api/client-timing`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          cookie: "shiki_session=synthetic",
          "sec-fetch-site": "same-origin",
          ...headers,
        },
        body,
      });
    const seenBefore = backend.seen.length;
    expect((await post(JSON.stringify(ok))).status).toBe(204);
    await expect.poll(() => web.lines().find((l) => l.event === "web.client_timing")).toMatchObject(ok);

    // Cookie なし・別オリジン・余計なキー・語彙外・形式違い・2KB 超はすべて 400。
    const noCookie = await fetch(`${web.origin}/api/client-timing`, { method: "POST", body: JSON.stringify(ok) });
    expect(noCookie.status).toBe(400);
    expect((await post(JSON.stringify(ok), { origin: "https://evil.example" })).status).toBe(400);
    expect((await post(JSON.stringify(ok), { "sec-fetch-site": "cross-site" })).status).toBe(400);
    // オリジンの情報（Sec-Fetch-Site・Origin）が無い要求（ブラウザ以外）は受けない。
    const noOriginInfo = await fetch(`${web.origin}/api/client-timing`, {
      method: "POST",
      headers: { cookie: "shiki_session=synthetic" },
      body: JSON.stringify(ok),
    });
    expect(noOriginInfo.status).toBe(400);
    // Origin だけ（Sec-Fetch-Site なし）でも自分と同じなら受ける。
    const originOnly = await fetch(`${web.origin}/api/client-timing`, {
      method: "POST",
      headers: { cookie: "shiki_session=synthetic", origin: web.origin },
      body: JSON.stringify(ok),
    });
    expect(originOnly.status).toBe(204);
    expect((await post(JSON.stringify({ ...ok, q: SECRET_QUERY }))).status).toBe(400);
    expect((await post(JSON.stringify({ ...ok, kind: SECRET_QUERY }))).status).toBe(400);
    expect((await post(JSON.stringify({ ...ok, inquiry_id: "x" }))).status).toBe(400);
    expect((await post(JSON.stringify({ ...ok, headers_ms: 50, received_ms: 10 }))).status).toBe(400);
    expect((await post(JSON.stringify({ ...ok, pad: "a".repeat(3000) }))).status).toBe(400);
    expect((await post("not json")).status).toBe(400);
    // 上流へは中継しない。
    expect(backend.seen.length).toBe(seenBefore);
    expect(JSON.stringify(web.lines())).not.toContain(SECRET_QUERY);
  });

  test("ブラウザ計測: ドライブ検索で名前検索・本文検索を区別し、2 つの時間を番号つきで送り、Web の記録になる", async ({
    browser,
  }) => {
    const context = await browser.newContext();
    await context.addCookies([{ name: "shiki_session", value: "synthetic", url: web.origin }]);
    const page = await context.newPage();
    const accepted: number[] = [];
    page.on("response", (r) => {
      if (new URL(r.url()).pathname === "/api/client-timing") accepted.push(r.status());
    });
    const nameRes = page.waitForResponse((r) => new URL(r.url()).pathname === "/api/nodes" && r.url().includes("q="));
    const contentRes = page.waitForResponse((r) => new URL(r.url()).pathname === "/api/search");
    await page.goto(`${web.origin}/drive?q=${encodeURIComponent(PROBE)}`);
    const ids = {
      drive_name_search: (await nameRes).headers()["x-shiki-inquiry-id"],
      content_search: (await contentRes).headers()["x-shiki-inquiry-id"],
    };
    for (const kind of ["drive_name_search", "content_search"] as const) {
      expect(ids[kind]).toMatch(UUID_V4);
      // 受け口が受けて Web の記録（web.client_timing）になり、BFF の記録（bff.relay）と同じ番号で突き合わせられる。
      await expect
        .poll(() => web.lines().find((l) => l.event === "web.client_timing" && l.inquiry_id === ids[kind]))
        .toMatchObject({ kind, status: 200, outcome: "received" });
      const t = web.lines().find((l) => l.event === "web.client_timing" && l.inquiry_id === ids[kind])!;
      expect(typeof t.headers_ms).toBe("number");
      expect(t.received_ms as number).toBeGreaterThanOrEqual(t.headers_ms as number);
      expect(web.lines().find((l) => l.event === "bff.relay" && l.inquiry_id === ids[kind])).toMatchObject({
        operation: kind,
        outcome: "upstream",
      });
    }
    // 受け口はログ行を書いてから 204 を返すので、行が見えた時点でブラウザにはまだ応答が届いていないことがある。届くのを待つ。
    await expect.poll(() => accepted.filter((s) => s === 204).length).toBeGreaterThanOrEqual(2);
    expect(accepted.every((s) => s === 204)).toBe(true);
    expect(JSON.stringify(web.lines())).not.toContain(PROBE);
    await context.close();
  });

  test("送信後の切断: 503 と番号が返り、記録は upstream_disconnected（届いた可能性あり）になる", async () => {
    const res = await fetch(`${web.origin}/api/nodes?q=drop-connection`);
    expect(res.status).toBe(503);
    const id = res.headers.get("x-shiki-inquiry-id") ?? "";
    expect(id).toMatch(UUID_V4);
    expect(await relayLine(web, id)).toMatchObject({
      operation: "drive_name_search",
      status: 503,
      outcome: "upstream_disconnected",
    });
  });

  test("上流停止: 503 と番号が返り、Web の記録の結果が upstream_unavailable になる", async () => {
    const closed = new Promise((r) => backend.server.close(r));
    backend.server.closeAllConnections();
    await closed;
    const res = await fetch(`${web.origin}/api/nodes?q=${SECRET_QUERY}`, {
      headers: { "x-shiki-inquiry-id": FORGED },
    });
    expect(res.status).toBe(503);
    expect(((await res.json()) as { code: string }).code).toBe("upstream_unavailable");
    const id = res.headers.get("x-shiki-inquiry-id") ?? "";
    expect(id).toMatch(UUID_V4);
    expect(id).not.toBe(FORGED);
    expect(await relayLine(web, id)).toMatchObject({
      event: "bff.relay",
      operation: "drive_name_search",
      status: 503,
      outcome: "upstream_unavailable",
    });

    // 記録しない操作でも、中継エラーは記録する。
    const other = await fetch(`${web.origin}/api/me`);
    expect(other.status).toBe(503);
    const otherId = other.headers.get("x-shiki-inquiry-id") ?? "";
    expect(await relayLine(web, otherId)).toMatchObject({ operation: "other", outcome: "upstream_unavailable" });
    expect(JSON.stringify(web.lines())).not.toContain(SECRET_QUERY);
  });
});

test.describe("ブラウザ計測（実スタック）", () => {
  test("ドライブ検索で名前検索・本文検索を区別し、2 つの時間を番号つきで送る", async ({ page }) => {
    await loginViaKeycloak(page);
    const beacons: Record<string, unknown>[] = [];
    const accepted: number[] = [];
    page.on("request", (r: Request) => {
      if (new URL(r.url()).pathname === "/api/client-timing") beacons.push(r.postDataJSON() as Record<string, unknown>);
    });
    page.on("response", (r) => {
      if (new URL(r.url()).pathname === "/api/client-timing") accepted.push(r.status());
    });
    const nameRes = page.waitForResponse((r) => new URL(r.url()).pathname === "/api/nodes" && r.url().includes("q="));
    const contentRes = page.waitForResponse((r) => new URL(r.url()).pathname === "/api/search");
    await page.goto(`/drive?q=${encodeURIComponent("inquiry-probe")}`);
    const ids = {
      drive_name_search: (await nameRes).headers()["x-shiki-inquiry-id"],
      content_search: (await contentRes).headers()["x-shiki-inquiry-id"],
    };
    expect(ids.drive_name_search).toMatch(UUID_V4);
    expect(ids.content_search).toMatch(UUID_V4);

    for (const kind of ["drive_name_search", "content_search"] as const) {
      await expect.poll(() => beacons.find((b) => b.kind === kind)).toBeTruthy();
      const b = beacons.find((x) => x.kind === kind)!;
      expect(b.inquiry_id).toBe(ids[kind]);
      expect(b.outcome).toBe("received");
      expect(typeof b.headers_ms).toBe("number");
      expect(typeof b.received_ms).toBe("number");
      expect(b.received_ms as number).toBeGreaterThanOrEqual(b.headers_ms as number);
      // 検索語は送らない。
      expect(JSON.stringify(b)).not.toContain("inquiry-probe");
    }
    // 受け口が 2 件とも受け付けた（形式の検査を通った）。
    await expect.poll(() => accepted.filter((s) => s === 204).length).toBeGreaterThanOrEqual(2);
    expect(accepted.every((s) => s === 204)).toBe(true);
  });
});

/// 中継は、HEAD の答えの長さ（本文の代わりに知らせる大きさ）を落とさない。
test("中継を通した HEAD は、本文なしで GET と同じ長さを返す", async ({ page }) => {
  await loginViaKeycloak(page);
  const got = await page.evaluate(async () => {
    const get = await fetch("/api/map/config");
    const size = (await get.arrayBuffer()).byteLength;
    const head = await fetch("/api/map/config", { method: "HEAD" });
    return { size, status: head.status, length: head.headers.get("content-length"), body: (await head.arrayBuffer()).byteLength };
  });
  expect(got.status).toBe(200);
  expect(got.size).toBeGreaterThan(0);
  expect(got.length).toBe(String(got.size));
  expect(got.body).toBe(0);
});
