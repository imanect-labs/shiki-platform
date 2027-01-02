import { execFileSync, spawn, type ChildProcess } from "node:child_process";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";

import { chromium, expect, test, type BrowserContext, type Page } from "@playwright/test";

import { sourcePositions, withSourcePosition } from "../src/lib/source-position";
import { errorPositionOf, errorTypeOf, parseClientError, routeTemplate, serverErrorRecord } from "../src/lib/web-error";

/// 画面で起きたエラーの記録と、日本語のエラー画面（docs/guides/tracing.md「画面で起きたエラーを調べる」）。
///
/// ビルド済みの web を偽の上流（shiki-server の代わり）に向けて別ポートで起動し、本物のブラウザで例外を起こして、
/// 送信の本文と web の標準出力の記録を確かめる。製品のコードには失敗用の入口を作らず、ブラウザの標準の関数を
/// テスト側で差し替えて、実際の画面のコードの中で例外を起こす。compose（Keycloak・shiki-server）は使わない。

const WEB_DIR = path.resolve(__dirname, "..");
/// 起動するビルドの出力先と、対応表を作ったかどうか。next.config.mjs と同じ決め方で、本番ビルドと同じ環境ファイル
/// （`.env.local` など）も読む。Playwright の環境変数を書き換えないよう、別のプロセスで読む。
const BUILD_ENV = JSON.parse(
  execFileSync(
    process.execPath,
    [
      "-e",
      `const { loadEnvConfig } = require(require.resolve("@next/env", { paths: [require.resolve("next/package.json")] }));
       loadEnvConfig(process.cwd(), false, { info() {}, error: console.error });
       console.log(JSON.stringify({ dist: process.env.NEXT_DIST_DIR, maps: process.env.SHIKI_SOURCE_MAPS }));`,
    ],
    { cwd: WEB_DIR, env: { ...process.env, NODE_ENV: "production" }, encoding: "utf8" },
  ),
) as { dist?: string; maps?: string };
const DIST_DIR = path.join(WEB_DIR, BUILD_ENV.dist || ".next");
const SOURCE_MAPS = BUILD_ENV.maps !== "0";
const PORT_HOST = "127.0.0.1";
const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const FILE = /^chunks\/.+[-.][0-9a-f]{16}\.js$/;
/// 例外の文言・URL・クエリに入れる合成の秘密。送信の本文にも記録にも出てはいけない。
const SECRET = "synthetic-secret";
const TITLE = "画面を表示できませんでした";

type Line = Record<string, unknown>;

async function listen(server: Server): Promise<number> {
  await new Promise<void>((resolve) => server.listen(0, PORT_HOST, resolve));
  return (server.address() as AddressInfo).port;
}

const ME = { id: "u-synthetic", roles: [], org: "o-synthetic", tenant_id: "t-synthetic", is_admin: false, can_view_audit: false };
const REPORT = { id: "r1", title: "合成の報告", status: "sent" };
const POLICY = { destination_available: true, destination_version: 1, policy: { enabled: true, allow_content_sharing: true, require_approval: false, rev: 1 } };

/// `fail` に入れたパス（`/api` を外したもの）は、その status を秘密入りの本文で返す。`inquiries` は中継が付けた番号。
type Backend = { port: number; server: Server; fail: Map<string, number>; inquiries: Map<string, string[]> };

async function startBackend(): Promise<Backend> {
  const fail: Backend["fail"] = new Map();
  const inquiries: Backend["inquiries"] = new Map();
  const server = createServer((req, res) => {
    req.resume();
    const { pathname } = new URL(req.url ?? "/", "http://upstream");
    inquiries.set(pathname, [...(inquiries.get(pathname) ?? []), String(req.headers["x-shiki-inquiry-id"])]);
    const failStatus = fail.get(pathname);
    if (failStatus) {
      res.writeHead(failStatus, { "content-type": "application/json" }).end(JSON.stringify({ message: SECRET }));
      return;
    }
    let body: unknown = {};
    if (pathname === "/me") body = ME;
    else if (pathname === "/bug-reports") body = { items: [REPORT], next_cursor: null };
    else if (pathname === "/bug-reports/policy") body = POLICY;
    // 報告の詳細（`/bug-reports/{id}`）は無いことにする。
    const status = pathname.startsWith("/bug-reports/") && pathname !== "/bug-reports/policy" ? 404 : 200;
    res.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(body));
  });
  return { port: await listen(server), server, fail, inquiries };
}

type Web = { origin: string; proc: ChildProcess; records: () => Line[] };

/// ビルド済みの web を起動する。標準出力の JSON 行のうち、エラーの記録だけを読めるようにする。
async function startWeb(backendPort: number): Promise<Web> {
  const probe = createServer();
  const port = await listen(probe);
  await new Promise((r) => probe.close(r));
  const preload = path.join(__dirname, "fixtures/fail-server-render.cjs");
  const proc = spawn(path.join(WEB_DIR, "node_modules/.bin/next"), ["start", "-p", String(port)], {
    cwd: WEB_DIR,
    env: {
      ...process.env,
      NODE_ENV: "production",
      OTEL_EXPORTER_OTLP_ENDPOINT: "",
      BACKEND_ORIGIN: `http://${PORT_HOST}:${backendPort}`,
      NODE_OPTIONS: `--require ${JSON.stringify(preload)}`,
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let out = "";
  let err = "";
  proc.stdout?.on("data", (c: Buffer) => (out += c.toString()));
  proc.stderr?.on("data", (c: Buffer) => (err += c.toString()));
  const records = () =>
    out
      .split("\n")
      .filter((l) => l.startsWith('{"ts"') && l.endsWith("}"))
      .map((l) => JSON.parse(l) as Line)
      .filter((l) => l.event === "web.error.raised");
  const origin = `http://${PORT_HOST}:${port}`;
  const deadline = Date.now() + 60_000;
  for (;;) {
    try {
      await fetch(`${origin}/login`, { redirect: "manual" });
      return { origin, proc, records };
    } catch {
      if (Date.now() > deadline || proc.exitCode !== null) throw new Error(`web が起動しません:\n${out}\n${err}`);
      await new Promise((r) => setTimeout(r, 250));
    }
  }
}

/// 二重に出ないことを見るため、出てくるはずの時間を待ってから数える。
const settle = () => new Promise((r) => setTimeout(r, 700));

test.describe("画面で起きたエラーの記録（合成の上流）", () => {
  let backend: Backend;
  let web: Web;
  let context: BrowserContext;
  let page: Page;
  let beacons: string[];
  let statuses: number[];
  let before: number;

  const added = () => web.records().slice(before);

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    backend = await startBackend();
    web = await startWeb(backend.port);
  });

  test.afterAll(async () => {
    if (web?.proc.exitCode === null) web.proc.kill("SIGTERM");
    if (backend?.server.listening) {
      backend.server.closeAllConnections();
      await new Promise((r) => backend.server.close(r));
    }
  });

  test.beforeEach(async ({ browser }) => {
    backend.fail.clear();
    backend.inquiries.clear();
    context = await browser.newContext();
    await context.addCookies([{ name: "shiki_session", value: "synthetic", url: web.origin }]);
    page = await context.newPage();
    beacons = [];
    statuses = [];
    page.on("request", (r) => {
      if (new URL(r.url()).pathname === "/api/client-error") beacons.push(r.postData() ?? "");
    });
    page.on("response", (r) => {
      if (new URL(r.url()).pathname === "/api/client-error") statuses.push(r.status());
    });
    before = web.records().length;
  });

  test.afterEach(async () => {
    await context.close();
    // どのテストでも、秘密は送信の本文にも記録にも出ない。
    expect(beacons.join("\n") + JSON.stringify(web.records())).not.toContain(SECRET);
  });

  const fix = () => page.evaluate(() => sessionStorage.setItem("fixed", "1"));

  /// 報告の一覧の題名を読むと例外になるようにする（`fix()` の後の読み込みからは直る）。
  async function breakReportList() {
    await page.addInitScript((secret) => {
      if (sessionStorage.getItem("fixed")) return;
      const json = Response.prototype.json;
      Response.prototype.json = async function () {
        const body = await json.call(this);
        for (const item of Array.isArray(body?.items) ? body.items : []) {
          Object.defineProperty(item, "title", {
            get() {
              throw new TypeError(`${secret} at https://host.example/files/x?q=${secret}`);
            },
          });
        }
        return body;
      };
    }, SECRET);
  }

  test("描画中の例外: 日本語のエラー画面が出て記録は 1 行だけ。再試行で画面に戻り、同じエラーは送り直さない", async () => {
    await breakReportList();
    await page.goto(`${web.origin}/bug-reports?q=${SECRET}`);
    const alert = page.getByRole("alert").filter({ hasText: TITLE });
    await expect(alert).toBeVisible();
    // 例外の文言は画面に出ない。
    expect(await page.locator("body").innerText()).not.toContain(SECRET);

    await expect.poll(() => added().length).toBe(1);
    await settle();
    expect(added()).toHaveLength(1);
    const [line] = added();
    // 起動するビルドに埋めた版（渡さずにビルドしたら空）。CI は配布するイメージと同じく必ず埋める。
    const built = JSON.parse(await readFile(path.join(DIST_DIR, "required-server-files.json"), "utf8"));
    const release: string = built.config.env.SHIKI_BUILD_COMMIT;
    if (process.env.CI) expect(release).toMatch(/^[0-9a-f]{40}$/);
    expect(line.release).toBe(release || undefined);
    expect(line).toMatchObject({
      event: "web.error.raised",
      schema_version: 1,
      source: "render",
      error_type: "TypeError",
      route: "/bug-reports",
      file: expect.stringMatching(FILE),
      line: expect.any(Number),
      column: expect.any(Number),
      tab_id: expect.stringMatching(UUID_V4),
    });
    expect(statuses).toEqual([204]);
    if (SOURCE_MAPS) {
      // 位置は、例外を起こした所（一覧の題名を読む `item.title` の `title`）に戻っている。
      const src_file = "src/components/bug-reports/report-views.tsx";
      const before = (await readFile(path.join(WEB_DIR, src_file), "utf8")).split('<span className="break-words font-medium">{item.title}<');
      expect(before, "一覧の題名を読む所が 1 つに決まること").toHaveLength(2);
      const lines = `${before[0]}<span className="break-words font-medium">{item.`.split("\n");
      expect(line).toMatchObject({ src_file, src_line: lines.length, src_column: lines.at(-1)!.length + 1 });
    } else {
      // 対応表を作らないビルドでは、圧縮後の位置だけが残る。
      for (const key of ["src_file", "src_line", "src_column"]) expect(line).not.toHaveProperty(key);
    }

    // 直らないうちに再試行しても、同じエラーは送り直さない。
    for (let i = 0; i < 2; i++) {
      const reloaded = page.waitForEvent("load");
      await alert.getByRole("button", { name: "再試行" }).click();
      await reloaded;
      await expect(alert).toBeVisible();
    }
    await settle();
    expect(beacons).toHaveLength(1);

    // 同じ JS の同じ位置でも、別の版の画面から届いたものには、この版の行を付けない。
    const { tab_id, file, line: row, column } = line;
    const other = { schema_version: 1, source: "render", error_type: "TypeError", tab_id, file, line: row, column, release: "0".repeat(40) };
    const res = await fetch(`${web.origin}/api/client-error`, {
      method: "POST",
      headers: { cookie: "shiki_session=synthetic", "sec-fetch-site": "same-origin" },
      body: JSON.stringify(other),
    });
    expect(res.status).toBe(204);
    await expect.poll(() => added().length).toBe(2);
    expect(added()[1]).toMatchObject(other);
    for (const key of ["src_file", "src_line", "src_column"]) expect(added()[1]).not.toHaveProperty(key);

    // 直ってから再試行すると画面に戻る。
    await fix();
    await alert.getByRole("button", { name: "再試行" }).click();
    await expect(page.getByText(REPORT.title)).toBeVisible();
    await expect(alert).toBeHidden();
  });

  test("操作の中の例外: フォームの送信で落ちると記録は 1 行だけで、画面は残る", async () => {
    await page.goto(`${web.origin}/bug-reports/new`);
    // 必須入力が画面の状態に反映され、フォームが送れるようになってから例外を起こす。
    await expect(async () => {
      await page.getByLabel("題名（必須）").fill("合成の題名");
      await expect(page.getByLabel("題名（必須）")).toHaveValue("合成の題名", { timeout: 500 });
      expect(await page.locator("form").evaluate((f: HTMLFormElement) => f.checkValidity())).toBe(true);
    }).toPass();
    await page.evaluate((secret) => {
      const preventDefault = Event.prototype.preventDefault;
      Event.prototype.preventDefault = function () {
        preventDefault.call(this);
        if (this.type === "submit") throw new RangeError(`${secret} の送信に失敗`);
      };
    }, SECRET);
    await page.locator("form").evaluate((f: HTMLFormElement) => f.requestSubmit());
    await expect.poll(() => added().length).toBe(1);
    // 同じ操作をくり返しても増えない。
    for (let i = 0; i < 3; i++) await page.locator("form").evaluate((f: HTMLFormElement) => f.requestSubmit());
    await settle();
    expect(added()).toHaveLength(1);
    expect(added()[0]).toMatchObject({
      source: "uncaught",
      error_type: "RangeError",
      route: "/bug-reports/new",
      file: expect.stringMatching(FILE),
    });
    await expect(page.getByLabel("題名（必須）")).toHaveValue("合成の題名");
  });

  test("未処理の Promise の失敗: 記録は 1 行だけ。文言に入った利用者の文は出ない", async () => {
    await page.goto(`${web.origin}/bug-reports`);
    await expect(page.getByText(REPORT.title)).toBeVisible();
    await page.evaluate((secret) => {
      void Promise.resolve(secret).then((text) => JSON.parse(text));
    }, SECRET);
    await expect.poll(() => added().length).toBe(1);
    await settle();
    expect(added()).toHaveLength(1);
    expect(added()[0]).toMatchObject({ source: "unhandled_rejection", error_type: "SyntaxError", route: "/bug-reports" });
  });

  test("サーバー描画の失敗: サーバーの記録が 1 行だけで、ブラウザからは二重に送らない", async () => {
    await page.goto(`${web.origin}/bug-reports/ssr-boom-${SECRET}?q=${SECRET}`);
    await expect.poll(() => added().length).toBe(1);
    // ブラウザ側の描き直しで画面は出る。
    await expect(page.getByRole("heading", { name: "不具合の報告と要望" })).toBeVisible();
    await settle();
    expect(added()).toHaveLength(1);
    const [line] = added();
    expect(line).toMatchObject({
      schema_version: 1,
      source: "server_render",
      error_type: "RangeError",
      route: "/bug-reports/[id]",
      digest: expect.stringMatching(/^\d+$/),
    });
    expect(Object.keys(line).sort()).toEqual(
      ["digest", "error_type", "event", "route", "schema_version", "source", "ts", ...("release" in line ? ["release"] : [])].sort(),
    );
    expect(beacons).toHaveLength(0);
  });

  test("レイアウトごと落ちたとき: 最後のエラー画面が日本語で出て、記録は 1 行だけ。再試行で戻る", async () => {
    await page.addInitScript((secret) => {
      if (sessionStorage.getItem("fixed")) return;
      // 土台のテーマの部品だけを落とす（ほかの部品まで落とすと、読み込みごとに違う場所の例外になる）。
      const matchMedia = window.matchMedia.bind(window);
      window.matchMedia = (query) => {
        if (query.includes("prefers-color-scheme")) throw new TypeError(secret);
        return matchMedia(query);
      };
    }, SECRET);
    await page.goto(`${web.origin}/bug-reports`);
    await expect(page.getByRole("heading", { name: TITLE })).toBeVisible();
    expect(await page.locator("body").innerText()).not.toContain(SECRET);
    await expect.poll(() => added().length).toBe(1);
    await settle();
    expect(added()).toHaveLength(1);
    // 監視を始める前に落ちても、読み込み済みの JS の位置が付く。
    expect(added()[0]).toMatchObject({ source: "render", error_type: "TypeError", file: expect.stringMatching(FILE) });

    // 直らないうちに再試行をくり返しても、同じ位置は送り直さない。テーマの部品はビルドで 2 つの JS に複製されていて、
    // どちらが使われるかは読み込みの順で変わる。位置の種類はその数までで、再試行の回数では増えない。
    for (let i = 0; i < 4; i++) {
      const reloaded = page.waitForEvent("load");
      await page.getByRole("button", { name: "再試行" }).click();
      await reloaded;
      await expect(page.getByRole("heading", { name: TITLE })).toBeVisible();
    }
    await settle();
    const positions = added().map((l) => `${l.file}:${l.line}:${l.column}`);
    expect(new Set(positions).size).toBe(positions.length);
    expect(positions.length).toBeLessThanOrEqual(2);
    expect(beacons).toHaveLength(positions.length);

    await fix();
    await page.getByRole("button", { name: "再試行" }).click();
    await expect(page.getByText(REPORT.title)).toBeVisible();
  });

  for (const [name, setup] of [
    ["sendBeacon が無い", () => Object.defineProperty(Navigator.prototype, "sendBeacon", { value: undefined })],
    [
      "sendBeacon が例外を投げる",
      () => {
        Navigator.prototype.sendBeacon = () => {
          throw new TypeError("beacon");
        };
      },
    ],
    ["sendBeacon が送れない（false）", () => (Navigator.prototype.sendBeacon = () => false)],
  ] as [string, () => void][]) {
    test(`${name}: エラー画面と再試行はそのまま動く`, async () => {
      await page.addInitScript(setup);
      await breakReportList();
      await page.goto(`${web.origin}/bug-reports`);
      const alert = page.getByRole("alert").filter({ hasText: TITLE });
      await expect(alert).toBeVisible();
      await fix();
      await alert.getByRole("button", { name: "再試行" }).click();
      await expect(page.getByText(REPORT.title)).toBeVisible();
      expect(beacons).toHaveLength(0);
      expect(added()).toHaveLength(0);
    });
  }

  test("違うエラーが続いてもタブごとの上限で止まり、番号は同じ。値の無い error と実在しない画面の名前は載せない", async () => {
    await page.goto(`${web.origin}/bug-reports`);
    await expect(page.getByText(REPORT.title)).toBeVisible();
    await page.evaluate(() => {
      window.dispatchEvent(new ErrorEvent("error", { message: "ResizeObserver loop completed" }));
      // 実際に読み込んだ JS の、違う位置で起きたことにする。
      const { name } = performance.getEntriesByType("resource").find((r) => /\/chunks\/\d+-[0-9a-f]{16}\.js$/.test(r.name))!;
      for (let i = 1; i <= 40; i++) {
        const e = new Error("x");
        e.stack = `Error: x\n    at f (${name}:1:${i})`;
        window.dispatchEvent(new ErrorEvent("error", { error: e }));
      }
    });
    await expect.poll(() => added().length).toBe(20);
    await settle();
    expect(added()).toHaveLength(20);
    expect(new Set(added().map((l) => l.tab_id)).size).toBe(1);

    // 実在しない画面では、URL の文字をひな形として送らない。
    const other = await context.newPage();
    await other.goto(`${web.origin}/${SECRET}/name`);
    // 画面が動き出す（受け手が付く）まで、同じ例外の値で起こし直す。記録は 1 行で止まる。
    await expect
      .poll(async () => {
        await other.evaluate(() => {
          const w = window as unknown as { __same?: Error };
          void Promise.reject((w.__same ??= new Error("x")));
        });
        return added().length;
      })
      .toBe(21);
    expect(added()[20]).not.toHaveProperty("route");
  });

  test("位置が分からない別々の例外は 1 件にまとめない。読み込んでいない JS の名前は送信にも載せない", async () => {
    // 名前に `dropped` が付く取得は、応答の前に通信を切る（404 は web がそのまま返す）。
    await page.route(/-dropped-[0-9a-f]{16}\.js$/, (r) => r.abort("connectionreset"));
    await page.goto(`${web.origin}/bug-reports`);
    await expect(page.getByText(REPORT.title)).toBeVisible();
    const failures = await page.evaluate(async (secret) => {
      // JS ではない取得の URL に名前が現れても、読み込んだ JS とは見なさない。
      const name = `/_next/static/chunks/${secret}-0123456789abcdef.js`;
      const dropped = (kind: string) => `/_next/static/chunks/${secret}-${kind}-dropped-0123456789abcdef.js`;
      await fetch(`/api/me?u=${name}`);
      await fetch(`/api/me?u=${location.origin}${name}`);
      // 取得に失敗した（404・通信断の）先読みやスクリプトも、読み込んだとは見なさない。
      const preload = (href: string) => Object.assign(document.createElement("link"), { rel: "preload", as: "script", href });
      const script = (src: string) => Object.assign(document.createElement("script"), { src });
      const failing = [preload(name), script(name), preload(dropped("link")), script(dropped("script"))];
      await Promise.all(failing.map((el) => new Promise((done) => {
        el.onload = el.onerror = done;
        document.head.append(el);
      })));
      for (const file of [name, dropped("link"), dropped("script")]) {
        const e = new Error("x");
        e.stack = `Error: x\n    at f (${location.origin}${file}:1:1)`;
        void Promise.reject(e);
        // 同じ例外の値がもう一度届いても増えない。
        window.dispatchEvent(new ErrorEvent("error", { error: e }));
      }
      // ブラウザが実際に失敗の履歴を残していること（残していなければ、この確かめに意味が無い）。
      return performance
        .getEntriesByType("resource")
        .filter((r) => new URL(r.name).pathname.includes(secret))
        .map((r) => (r as PerformanceResourceTiming).responseStatus);
    }, SECRET);
    expect(failures).toEqual(expect.arrayContaining([0, 404]));
    await expect.poll(() => added().length).toBe(3);
    await settle();
    expect(added()).toHaveLength(3);
    for (const line of added()) expect(line).not.toHaveProperty("file");
  });

  test("取得の結果を返さないブラウザ: 位置を付けずに、エラーの記録だけを残す", async () => {
    await page.addInitScript(() => {
      Object.defineProperty(PerformanceResourceTiming.prototype, "responseStatus", { get: () => undefined });
    });
    await breakReportList();
    await page.goto(`${web.origin}/bug-reports`);
    await expect.poll(() => added().length).toBe(1);
    expect(added()[0]).toMatchObject({ source: "render", error_type: "TypeError", route: "/bug-reports" });
    expect(added()[0]).not.toHaveProperty("file");
    expect(beacons.join("\n")).not.toContain("chunks/");
  });

  test("対応表はブラウザから取れず、JS にも対応表の場所を書かない", async () => {
    const published = await readdir(path.join(DIST_DIR, "static"), { recursive: true });
    expect(published.filter((f) => f.endsWith(".map"))).toEqual([]);
    if (!SOURCE_MAPS) {
      const left = await readdir(path.join(DIST_DIR, "source-maps"), { recursive: true }).catch(() => []);
      expect(left, "作らないビルドに、前の対応表が残っていないこと").toEqual([]);
      return;
    }
    const maps = (await readdir(path.join(DIST_DIR, "source-maps"), { recursive: true })).filter((f) => f.endsWith(".js.map"));
    expect(maps.length).toBeGreaterThan(0);
    const map = maps.find((f) => /chunks\/\d+-[0-9a-f]{16}\.js\.map$/.test(f))!;
    const js = `${web.origin}/_next/${map.replace(/\.map$/, "")}`;
    const chunk = await fetch(js);
    expect(chunk.status).toBe(200);
    expect(chunk.headers.get("sourcemap")).toBeNull();
    expect(await chunk.text()).not.toContain("sourceMappingURL");
    for (const url of [
      `${js}.map`,
      `${web.origin}/_next/source-maps/${map}`,
      `${web.origin}/source-maps/${map}`,
      `${web.origin}/.next/source-maps/${map}`,
      `${web.origin}/_next/static/..%2fsource-maps/${map}`,
      `${web.origin}/_next/static/%2e%2e%2fsource-maps%2f${encodeURIComponent(map)}`,
    ]) {
      const res = await fetch(url, { headers: { cookie: "shiki_session=synthetic" } });
      expect(res.status, url).toBeGreaterThanOrEqual(400);
      expect(await res.text(), url).not.toContain('"mappings"');
    }
  });

  test("sendBeacon が一度断られても、受け付けられるようになれば同じエラーを送る", async () => {
    await page.addInitScript(() => {
      if (sessionStorage.getItem("accept")) return;
      Navigator.prototype.sendBeacon = () => false;
    });
    await breakReportList();
    await page.goto(`${web.origin}/bug-reports`);
    const alert = page.getByRole("alert").filter({ hasText: TITLE });
    await expect(alert).toBeVisible();
    await settle();
    expect(added()).toHaveLength(0);
    await page.evaluate(() => sessionStorage.setItem("accept", "1"));
    await alert.getByRole("button", { name: "再試行" }).click();
    await expect.poll(() => added().length).toBe(1);
    await settle();
    expect(added()).toHaveLength(1);
  });

  test("可変部分の値が固定の名前と同じ画面でも、ひな形を取り違えない", async () => {
    await page.goto(`${web.origin}/store/skills/store`);
    await page.waitForLoadState("networkidle");
    await page.evaluate(() => void Promise.reject(new Error("x")));
    await expect.poll(() => added().map((l) => l.route)).toContain("/store/skills/[name]");
  });

  /// ビルドした JS の中の `apiFetch` を画面で直接呼ぶ。`window.__api` に置く（製品にはテスト用の入口を作らない）。
  async function exposeApiFetch(target: Page = page) {
    await target.evaluate(() => {
      type Require = { (id: string): Record<string, unknown>; m: Record<string, unknown> };
      const w = window as unknown as { webpackChunk_N_E: { push(chunk: unknown[]): void }; __api?: unknown };
      w.webpackChunk_N_E.push([["e2e"], {}, (require: Require) => {
        const id = Object.keys(require.m).find((k) => {
          const source = String(require.m[k]);
          return source.includes("X-CSRF-Token") && source.includes("shiki_csrf");
        })!;
        w.__api = Object.values(require(id)).find((f) => typeof f === "function" && String(f).includes("X-CSRF-Token"));
      }]);
      if (!w.__api) throw new Error("apiFetch が見つかりません");
    });
  }

  type Api = (path: string, init?: RequestInit) => Promise<Response>;

  const openReports = async () => {
    await page.goto(`${web.origin}/bug-reports?q=${SECRET}`);
    await expect(page.getByText(REPORT.title)).toBeVisible();
    await page.waitForLoadState("networkidle");
  };

  test("API の 5xx: 問い合わせ番号つきの記録が 1 行だけ出て、番号は上流に渡ったものと同じ", async () => {
    backend.fail.set("/bug-reports", 500);
    await page.goto(`${web.origin}/bug-reports?q=${SECRET}`);
    await expect(page.getByRole("alert").filter({ hasText: "読み込み・保存ができませんでした" })).toBeVisible();
    await expect.poll(() => added().length).toBe(1);
    await settle();
    expect(added()).toHaveLength(1);
    const [line] = added();
    expect(line).toMatchObject({
      schema_version: 1,
      source: "api_5xx",
      method: "GET",
      status: 500,
      inquiry_id: backend.inquiries.get("/bug-reports")![0],
      route: "/bug-reports",
      tab_id: expect.stringMatching(UUID_V4),
    });
    // 決まった項目だけ（URL・本文・文言の欄は無い）。
    expect(Object.keys(line).filter((k) => k !== "release").sort()).toEqual(
      ["event", "inquiry_id", "method", "route", "schema_version", "source", "status", "tab_id", "ts"],
    );
    expect(statuses).toEqual([204]);
  });

  test("API の通信の失敗: 記録は 1 行だけ。例外が未処理のまま画面のエラーとして届いても二重にならない", async () => {
    await openReports();
    await exposeApiFetch();
    await page.route("**/api/files/**", (r) => r.abort("connectionreset"));
    await page.evaluate((secret) => {
      const w = window as unknown as { __api: Api; __unhandled: string[] };
      w.__unhandled = [];
      window.addEventListener("unhandledrejection", (e) => w.__unhandled.push(String(e.reason?.message)));
      void w.__api(`/files/${secret}?q=${secret}`, { method: "post", body: secret });
    }, SECRET);
    await expect.poll(() => added().length).toBe(1);
    await settle();
    // 未処理の失敗として実際に届いている（届いていなければ、この確かめに意味が無い）。
    const unhandled = await page.evaluate(() => (window as unknown as { __unhandled: string[] }).__unhandled);
    expect(unhandled).toEqual([expect.stringContaining("サーバーとの通信が切れたため")]);
    expect(added()).toHaveLength(1);
    expect(added()[0]).toMatchObject({ source: "api_network", method: "POST", route: "/bug-reports" });
    for (const key of ["status", "inquiry_id", "error_type"]) expect(added()[0]).not.toHaveProperty(key);
  });

  test("メソッドは決まった語彙だけを送る: OPTIONS は記録し、語彙に無い文字列は送信にも載せない", async () => {
    await openReports();
    await exposeApiFetch();
    backend.fail.set("/files/options", 500);
    await page.route("**/api/files/custom", (r) => r.abort("connectionreset"));
    await page.evaluate(async (secret) => {
      const api = (window as unknown as { __api: Api }).__api;
      await api("/files/custom", { method: secret }).catch(() => {});
      await api("/files/options", { method: "OPTIONS" });
    }, SECRET);
    await expect.poll(() => added().length).toBe(1);
    await settle();
    expect(added()).toHaveLength(1);
    expect(added()[0]).toMatchObject({ source: "api_5xx", method: "OPTIONS", status: 500 });
    // メソッドは大文字に揃えて扱うので、大文字にした秘密も探す。
    expect(beacons.join("\n").toLowerCase()).not.toContain(SECRET);
    expect(beacons).toHaveLength(1);
  });

  test("4xx と中断は記録しない（中断の例外が未処理のまま届いても）", async () => {
    await openReports();
    await exposeApiFetch();
    for (const status of [400, 401, 403, 404, 409, 429]) backend.fail.set(`/files/${status}`, status);
    await page.route("**/api/files/hang", () => {});
    const seen = await page.evaluate(async () => {
      const api = (window as unknown as { __api: Api }).__api;
      const out: unknown[] = [];
      for (const status of [400, 401, 403, 404, 409, 429]) out.push((await api(`/files/${status}`)).status);
      for (const reason of [undefined, new TypeError("中断の理由")]) {
        const c = new AbortController();
        const call = api("/files/hang", { signal: c.signal });
        c.abort(reason);
        out.push(await call.catch((e: unknown) => e === c.signal.reason));
        void api("/files/hang", { signal: c.signal });
      }
      return out;
    });
    expect(seen).toEqual([400, 401, 403, 404, 409, 429, true, true]);
    await settle();
    expect(beacons).toHaveLength(0);
  });

  test("画面の移動・再読み込みで切れた通信は記録しない。戻った後の失敗は記録する", async () => {
    await page.route("**/api/files/hang", () => {});
    // 応答待ちの通信が、移動で実際に失敗として届いたことを控える（届いていなければ、この確かめに意味が無い）。
    const hang = () =>
      page.evaluate(() => {
        const w = window as unknown as { __api: Api };
        w.__api("/files/hang").catch((e: Error) => localStorage.setItem("rejected", e.message));
      });
    await openReports();
    for (const leave of [() => page.reload(), () => page.goto(`${web.origin}/bug-reports/new`)]) {
      await exposeApiFetch();
      await hang();
      await leave();
      await page.waitForLoadState("networkidle");
      expect(await page.evaluate(() => localStorage.getItem("rejected"))).toContain("サーバーにつながりませんでした");
      await page.evaluate(() => localStorage.removeItem("rejected"));
    }
    await settle();
    // 離れていく画面からの送信は `beacons` に載らないことがあるので、記録の側で見る。
    expect(added()).toHaveLength(0);

    await page.goBack();
    // 同じページが復元されたときの知らせ（ブラウザの設定で復元されないこともあるので、知らせも起こす）。
    await page.evaluate(() => {
      window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true }));
      window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true }));
    });
    await exposeApiFetch();
    await page.route("**/api/files/cut", (r) => r.abort("connectionreset"));
    await page.evaluate(() => (window as unknown as { __api: Api }).__api("/files/cut").catch(() => {}));
    await expect.poll(() => added().map((l) => l.source)).toEqual(["api_network"]);
  });

  test("画面は、失敗が届いたときではなく呼び出しを始めたときのもの", async () => {
    await openReports();
    await exposeApiFetch();
    let release = () => {};
    const held = new Promise<void>((r) => (release = r));
    await page.route("**/api/files/late", async (r) => {
      await held;
      await r.abort("connectionreset");
    });
    await page.evaluate(() => void (window as unknown as { __api: Api }).__api("/files/late").catch(() => {}));
    await page.getByRole("link", { name: "新しく報告する" }).click();
    await expect(page.getByLabel("題名（必須）")).toBeVisible();
    release();
    await expect.poll(() => added().map((l) => l.route)).toEqual(["/bug-reports"]);
  });

  test("API が止まり続けても送信は上限で止まり、画面のエラーを送る枠は残る", async () => {
    await openReports();
    await exposeApiFetch();
    for (let s = 500; s < 508; s++) backend.fail.set(`/files/${s}`, s);
    const call = (path: string, times: number) =>
      page.evaluate(
        async ([p, n]) => {
          const api = (window as unknown as { __api: Api }).__api;
          for (let i = 0; i < Number(n); i++) await api(String(p));
        },
        [path, times],
      );
    // 同じ失敗のくり返しは 3 件まで。
    await call("/files/500", 30);
    await expect.poll(() => added().length).toBe(3);
    await settle();
    expect(added()).toHaveLength(3);
    expect(new Set(added().map((l) => l.inquiry_id)).size).toBe(3);
    // 違う失敗が続いても、5xx は 5 件まで。読み込み直しても増えない。
    for (let s = 501; s < 508; s++) await call(`/files/${s}`, 5);
    await expect.poll(() => added().length).toBe(5);
    await page.reload();
    await expect(page.getByText(REPORT.title)).toBeVisible();
    await exposeApiFetch();
    await call("/files/507", 5);
    await settle();
    expect(beacons).toHaveLength(5);
    // 画面のエラーはまだ送れる。
    await page.evaluate(() => void Promise.reject(new Error("x")));
    await expect.poll(() => added().at(-1)?.source).toBe("unhandled_rejection");
  });

  test("戻る操作でページが復元されても、同じタブの上限は別のページで送った分と合わせて数える", async ({ launchOptions }) => {
    // Playwright は戻る操作の復元（bfcache）を切って起動するので、このテストだけ有効にしたブラウザを使う。既定の
    // headless shell は復元そのものに対応していないため、一緒に入る通常の Chromium（`channel: "chromium"`）にする。
    const browser = await chromium.launch({
      ...launchOptions,
      channel: "chromium",
      ignoreDefaultArgs: ["--disable-back-forward-cache"],
    });
    try {
      const ctx = await browser.newContext();
      await ctx.addCookies([{ name: "shiki_session", value: "synthetic", url: web.origin }]);
      const tab = await ctx.newPage();
      for (let s = 500; s < 508; s++) backend.fail.set(`/files/${s}`, s);
      const fail = (from: number, times: number) =>
        tab.evaluate(
          async ([s, n]) => {
            const api = (window as unknown as { __api: Api }).__api;
            for (let i = 0; i < n; i++) await api(`/files/${s + i}`);
          },
          [from, times] as const,
        );
      const throwErrors = (label: string) =>
        tab.evaluate((l) => {
          for (let i = 0; i < 30; i++) void Promise.reject(new Error(`${l}${i}`));
        }, label);
      const open = async (p: string, text: string) => {
        await tab.goto(web.origin + p);
        await expect(tab.getByText(text).first()).toBeVisible();
        await exposeApiFetch(tab);
      };

      await open("/bug-reports", REPORT.title);
      await fail(500, 1);
      await expect.poll(() => added().length).toBe(1);
      await tab.evaluate(() => {
        window.addEventListener("pageshow", (e) => ((window as unknown as { __restored: boolean }).__restored = e.persisted));
      });
      // 同じタブの別のページで、残りの枠を使い切る。
      await open("/bug-reports/new", "題名（必須）");
      await fail(501, 7);
      await expect.poll(() => added().length).toBe(5);
      await throwErrors("b");
      await expect.poll(() => added().length).toBe(20);

      // `goBack()` は復元されたページの読み込みを待ち続けるので使わない。
      await tab.evaluate(() => void setTimeout(() => history.back(), 0));
      // 実際に復元されている（読み込み直しなら、この確かめに意味が無い）。
      await expect
        .poll(() => tab.evaluate(() => (window as unknown as { __restored?: boolean }).__restored).catch(() => undefined))
        .toBe(true);
      await fail(500, 8);
      await throwErrors("a");
      await settle();
      expect(added()).toHaveLength(20);
      expect(added().filter((l) => l.source === "api_5xx")).toHaveLength(5);
      expect(new Set(added().map((l) => l.tab_id)).size).toBe(1);
      const sent = await tab.evaluate(() => JSON.parse(sessionStorage.getItem("shiki.web-error")!).sent.length);
      expect(sent).toBe(20);
    } finally {
      await browser.close();
    }
  });

  test("記録が届かない間に失敗を重ねても、復旧した後の 5xx は番号つきで残る", async () => {
    await openReports();
    await exposeApiFetch();
    const cut = (methods: string[], times: number) =>
      page.evaluate(
        async ([ms, n]) => {
          const api = (window as unknown as { __api: Api }).__api;
          for (const method of ms as string[]) {
            for (let i = 0; i < Number(n); i++) await api("/files/cut", { method }).catch(() => {});
          }
        },
        [methods, times] as const,
      );
    const all = ["GET", "POST", "PUT", "PATCH", "DELETE"];
    // 端末が通信できない間は、送ろうとしない。
    await context.setOffline(true);
    await cut(all, 5);
    await context.setOffline(false);
    await settle();
    expect(beacons).toHaveLength(0);
    // 端末はつながっているのに web に届かない間は、記録も届かない（送ろうとするのは 5 件まで）。
    await page.route("**/api/{files,client-error}*{,/**}", (r) => r.abort("connectionrefused"));
    await cut(all, 5);
    await settle();
    expect(beacons).toHaveLength(5);
    expect(added()).toHaveLength(0);
    await page.unrouteAll();
    backend.fail.set("/files/500", 500);
    await page.evaluate(() => (window as unknown as { __api: Api }).__api("/files/500"));
    await expect.poll(() => added().length).toBe(1);
    expect(added()[0]).toMatchObject({ source: "api_5xx", inquiry_id: backend.inquiries.get("/files/500")![0] });
  });

  for (const [name, setup] of [
    ["sendBeacon が無い", () => Object.defineProperty(Navigator.prototype, "sendBeacon", { value: undefined })],
    [
      "sendBeacon が例外を投げる",
      () => {
        Navigator.prototype.sendBeacon = () => {
          throw new TypeError("beacon");
        };
      },
    ],
  ] as [string, () => void][]) {
    test(`${name}: API の失敗の案内と、apiFetch の返り値・例外は変わらない`, async () => {
      await page.addInitScript(setup);
      backend.fail.set("/bug-reports", 503);
      await page.goto(`${web.origin}/bug-reports`);
      const alert = page.getByRole("alert").filter({ hasText: "読み込み・保存ができませんでした" });
      await expect(alert).toBeVisible();
      await exposeApiFetch();
      await page.route("**/api/files/cut", (r) => r.abort("connectionreset"));
      const seen = await page.evaluate(async () => {
        const api = (window as unknown as { __api: Api }).__api;
        const res = await api("/bug-reports");
        const err = await api("/files/cut").catch((e: Error) => e);
        const cause = (err as Error).cause as Error;
        return { status: res.status, body: await res.json(), message: (err as Error).message, cause: cause.name };
      });
      expect(seen).toEqual({
        status: 503,
        body: { message: SECRET },
        message: "サーバーにつながりませんでした。通信の状態を確かめて、もう一度お試しください。",
        cause: "TypeError",
      });
      backend.fail.clear();
      await alert.getByRole("button", { name: "もう一度読み込む" }).click();
      await expect(page.getByText(REPORT.title)).toBeVisible();
      expect(beacons).toHaveLength(0);
    });
  }

  test("普通に使っている間は何も送らない（ログイン前の画面の例外も送らない）", async () => {
    for (const p of ["/", "/drive", "/bug-reports", "/settings/appearance"]) await page.goto(web.origin + p);
    await page.goto(`${web.origin}/login`);
    await page.waitForLoadState("networkidle");
    await page.evaluate(() => void Promise.reject(new Error("x")));
    await settle();
    expect(beacons).toHaveLength(0);
  });

  test("受け口: 決まったキー・語彙・形だけを受け、それ以外は 400 で記録しない", async () => {
    // 実在するファイル名（ブラウザが読み込んだもの）で確かめる。
    await page.goto(`${web.origin}/bug-reports`);
    const file = await page.evaluate(
      () => performance.getEntriesByType("resource").map((r) => /\/(chunks\/\d+-[0-9a-f]{16}\.js)$/.exec(r.name)?.[1]).find(Boolean),
    );
    const ok = {
      schema_version: 1,
      source: "render",
      error_type: "TypeError",
      tab_id: "22222222-2222-4222-9222-222222222222",
      route: "/drive",
      file,
      line: 1,
      column: 234,
    };
    const post = (body: unknown, headers: Record<string, string> = {}) =>
      fetch(`${web.origin}/api/client-error`, {
        method: "POST",
        headers: { cookie: "shiki_session=synthetic", "sec-fetch-site": "same-origin", ...headers },
        body: typeof body === "string" ? body : JSON.stringify(body),
      }).then((r) => r.status);
    expect(await post(ok)).toBe(204);
    await expect.poll(() => added().length).toBe(1);
    expect(added()[0]).toMatchObject(ok);

    expect(await post(ok, { cookie: "" })).toBe(400);
    expect(await post(ok, { origin: "https://evil.example" })).toBe(400);
    expect(await post(ok, { "sec-fetch-site": "cross-site" })).toBe(400);
    for (const bad of [
      { ...ok, message: SECRET },
      { ...ok, error_type: SECRET },
      { ...ok, source: "server_render" },
      { ...ok, route: [SECRET] },
      { ...ok, file: `chunks/${SECRET}.js` },
      { ...ok, line: -1 },
      { ...ok, tab_id: SECRET },
      { ...ok, release: SECRET },
      { ...ok, schema_version: 2 },
      { ...ok, pad: "a".repeat(3000) },
      [ok],
      "null",
      "not json",
    ]) {
      expect(await post(bad), JSON.stringify(bad).slice(0, 80)).toBe(400);
    }
    await settle();
    expect(added()).toHaveLength(1);

    // 実在しないひな形・ビルドに無いファイル名は落とし、残りは記録する。
    for (const route of [`/${SECRET}`, `/drive?q=${SECRET}`]) expect(await post({ ...ok, route })).toBe(204);
    expect(await post({ ...ok, file: `chunks/${SECRET}-0123456789abcdef.js` })).toBe(204);
    await expect.poll(() => added().length).toBe(4);
    for (const line of added().slice(1, 3)) expect(line).not.toHaveProperty("route");
    for (const key of ["file", "line", "column", "src_file", "src_line", "src_column"]) expect(added()[3]).not.toHaveProperty(key);
    expect(added()[3]).toMatchObject({ route: "/drive", error_type: "TypeError" });

    // 置き場所の外を指す名前は、形が合っていても位置として使わない。元の位置を送り付けることもできない。
    const hash = "0123456789abcdef";
    const outside = [`chunks/../../server/app-${hash}.js`, `chunks/../../../../etc/x-${hash}.js`, `chunks/./${file!.slice(7)}`];
    for (const name of outside) expect(await post({ ...ok, file: name })).toBe(204);
    for (const name of [`../${file}`, `/etc/passwd`, `chunks/%2e%2e/x-${hash}.js`, `chunks/a\\..\\x-${hash}.js`]) {
      expect(await post({ ...ok, file: name })).toBe(400);
    }
    expect(await post({ ...ok, src_file: "src/x.ts" })).toBe(400);
    await expect.poll(() => added().length).toBe(4 + outside.length);
    for (const line of added().slice(4)) for (const key of ["file", "src_file"]) expect(line).not.toHaveProperty(key);
    // 受け口は動き続け、実在する名前なら記録する（行の無い位置では、圧縮後の位置だけ）。
    expect(await post({ ...ok, line: 9_999_999 })).toBe(204);
    await expect.poll(() => added().length).toBe(5 + outside.length);
    expect(added().at(-1)).toMatchObject({ file, line: 9_999_999 });
    expect(added().at(-1)).not.toHaveProperty("src_file");
  });
});

test.describe("記録の値の作り方", () => {
  const routes = new Set(["/", "/c/[id]", "/file/[id]/chunks", "/notes/[id]", "/notes/draft", "/store/skills/[name]"]);
  const file = "chunks/app/(auth)/c/[id]/page-0123456789abcdef.js";
  const chunks = new Set([file]);

  // 版の付かない形で比べる（テストを動かす環境に渡されていても影響されないようにする）。
  test.beforeAll(() => {
    delete process.env.SHIKI_BUILD_COMMIT;
  });

  test("種類は語彙だけ: 書き換えた name・Error 以外の値は置き換える", () => {
    expect(errorTypeOf(new TypeError("x"))).toBe("TypeError");
    expect(errorTypeOf(Object.assign(new Error("x"), { name: SECRET }))).toBe("Other");
    expect(errorTypeOf(new DOMException("x", "AbortError"))).toBe("AbortError");
    for (const v of [SECRET, null, undefined, 1, {}]) expect(errorTypeOf(v)).toBe("NonError");
    const hostile = Object.defineProperty(new Error("x"), "name", {
      get() {
        throw new Error("x");
      },
    });
    expect(errorTypeOf(hostile)).toBe("Other");
  });

  test("位置はスタックの行から取り、文言に書かれた位置らしい文字は拾わない", () => {
    const at = (stack: string, message = "m") => errorPositionOf(Object.assign(new Error(message), { stack }), loaded);
    const loaded = new Set([`https://h/_next/static/${file}`]);
    const url = file.replace("[id]", "%5Bid%5D");
    const position = { file, line: 1, column: 23 };
    expect(at(`Error: m\n    at a (https://h/x.js:1:1)\n    at b (https://h/_next/static/${url}:1:23)`)).toEqual(position);
    expect(at(`b@https://h/_next/static/${url}:1:23\n`)).toEqual(position);
    // Firefox・Safari のスタックには文言が無い。文言と同じ文字が URL にあっても、行を切らない。
    expect(at(`b@https://h/_next/static/${url}:1:23\nc@https://h/_next/static/chunks/1-ffffffffffffffff.js:1:9`, "app")).toEqual(position);
    const fake = "boom\n    at x (https://h/_next/static/chunks/fake-ffffffffffffffff.js:9:9)";
    expect(at(`Error: ${fake}\n    at b (https://h/_next/static/${url}:1:23)`, fake)).toEqual(position);
    // 別のオリジンや、別の URL のクエリに現れた同じ名前は使わない。
    expect(at(`Error: m\n    at b (https://other/_next/static/${url}:1:23)`)).toBeUndefined();
    expect(at(`Error: m\n    at b (https://other/x?u=https://h/_next/static/${url}:1:23)`)).toBeUndefined();
    // 別のスクリプトのクエリの中に、`@` などに続けて現れた URL を位置と取り違えない。
    for (const q of ["", "@", "(", "&v=@"]) {
      const outer = `https://h/other.js?u=${q}https://h/_next/static/${url}`;
      for (const line of [`    at f (${outer}:1:23)`, `    at ${outer}:1:23`, `f@${outer}:1:23`, `@${outer}:1:23`]) {
        expect(at(`Error: m\n${line}`), line).toBeUndefined();
      }
    }
    expect(at(`Error: m\n    at f (https://h/_next/static/${url}?x=1:1:23)`)).toBeUndefined();
    // 名前のない行・非同期の行・メソッド名に括弧がある行も読める。
    for (const head of ["at ", "at async ", "at Object.get [as title] (", "at new Foo ("]) {
      const line = `    ${head}https://h/_next/static/${url}:1:23${head.endsWith("(") ? ")" : ""}`;
      expect(at(`Error: m\n${line}`), line).toEqual(position);
    }
    // 読み込んでいない JS の名前は、形が合っていても使わない。
    expect(at(`Error: m\n    at b (https://h/_next/static/chunks/${SECRET}-0123456789abcdef.js:1:23)`)).toBeUndefined();
    expect(errorPositionOf(SECRET, loaded)).toBeUndefined();
  });

  test("画面のひな形: 可変部分は名前に置き換え、実在する画面に当てはまらなければ出さない", () => {
    const of = (segments: string[], params: Record<string, string>) => routeTemplate(segments, params, routes);
    expect(of([], {})).toBe("/");
    expect(of(["(auth)", "file", "RAWID", "chunks"], { id: "RAWID" })).toBe("/file/[id]/chunks");
    expect(of(["(auth)", "notes", "draft"], {})).toBe("/notes/draft");
    expect(of(["(auth)", "notes", "draft"], { id: "draft" })).toBe("/notes/[id]");
    // 可変部分の値が、固定の名前と同じ。
    expect(of(["(auth)", "store", "skills", "store"], { name: "store" })).toBe("/store/skills/[name]");
    expect(of(["/_not-found"], {})).toBeUndefined();
    expect(of(["(auth)", SECRET], {})).toBeUndefined();
  });

  test("サーバー描画の記録: 文言を載せず、数字でない digest と実在しないひな形は落とす", () => {
    const e = Object.assign(new TypeError(SECRET), { digest: "123" });
    expect(serverErrorRecord(e, "/(auth)/c/[id]/page", routes)).toEqual({
      schema_version: 1,
      source: "server_render",
      error_type: "TypeError",
      route: "/c/[id]",
      digest: "123",
    });
    expect(serverErrorRecord(Object.assign(new Error(SECRET), { digest: SECRET }), "/nope/page", routes)).toEqual({
      schema_version: 1,
      source: "server_render",
      error_type: "Error",
    });
  });

  test("API の失敗: 決まった項目・語彙・形だけを受ける", () => {
    const id = "22222222-2222-4222-9222-222222222222";
    const network = { schema_version: 1, source: "api_network", method: "POST", tab_id: id };
    const failed = { ...network, source: "api_5xx", status: 503 };
    const parse = (v: unknown) => parseClientError(v, routes, chunks);
    for (const ok of [
      network,
      failed,
      { ...failed, inquiry_id: id, route: "/c/[id]", release: "a".repeat(40) },
    ]) expect(parse(ok)).toEqual(ok);
    // 実在しない画面のひな形だけは、落として残りを受ける。
    expect(parse({ ...network, route: `/${SECRET}` })).toEqual(network);
    for (const bad of [
      { ...network, status: 503 },
      { ...network, inquiry_id: id },
      { ...network, method: SECRET },
      { ...network, method: "post" },
      { ...network, tab_id: SECRET },
      { ...network, schema_version: 2 },
      { ...network, route: [SECRET] },
      { ...network, release: SECRET },
      { ...network, url: SECRET },
      { ...network, error_type: "TypeError" },
      { ...failed, status: 404 },
      { ...failed, status: 600 },
      { ...failed, status: 500.5 },
      { ...failed, status: "503" },
      { ...failed, inquiry_id: SECRET },
      { ...failed, message: SECRET },
      { schema_version: 1, source: "api_5xx", method: "GET", tab_id: id },
    ]) expect(parse(bad), JSON.stringify(bad)).toBeNull();
  });

  test("位置は 3 つ揃ったときだけ受ける", () => {
    const base = { schema_version: 1, source: "render", error_type: "Error", tab_id: "22222222-2222-4222-9222-222222222222" };
    const parse = (v: unknown) => parseClientError(v, routes, chunks);
    expect(parse(base)).toEqual(base);
    expect(parse({ ...base, line: 1 })).toBeNull();
    expect(parse({ ...base, file, line: 1, column: 2 })).toEqual({ ...base, file, line: 1, column: 2 });
    expect(parse({ ...base, release: "a".repeat(40) })).toEqual({ ...base, release: "a".repeat(40) });
  });
});

test.describe("圧縮後の位置を元の行に戻す", () => {
  const LIMITS = { maxFileBytes: 10_000, maxCachedBytes: 10_000, maxLoadsPerMinute: 100, maxWaiting: 8, maxWaitMs: 5_000 };
  // 1 行目の 1 列目 → src/a.tsx の 3 行 5 列、11 列目 → src/a.tsx の 4 行 1 列。
  const MAP = { version: 3, sources: ["./src/a.tsx"], names: [], mappings: "AAEI,UACJ" };
  const at = (name: string, column = 1, line = 1) => ({ file: `chunks/${name}`, line, column });
  let root: string;

  const put = (name: string, body: unknown) =>
    writeFile(path.join(root, "static/chunks", `${name}.map`), typeof body === "string" ? body : JSON.stringify(body));

  test.beforeEach(async () => {
    root = await mkdtemp(path.join(tmpdir(), "source-maps-"));
    await mkdir(path.join(root, "static/chunks"), { recursive: true });
  });
  test.afterEach(() => rm(root, { recursive: true, force: true }));

  test("元のファイルと行・列（どちらも 1 から）に戻す", async () => {
    await put("a.js", MAP);
    const of = sourcePositions(root, LIMITS);
    expect(await of(at("a.js"))).toEqual({ src_file: "src/a.tsx", src_line: 3, src_column: 5 });
    expect(await of(at("a.js", 10))).toEqual({ src_file: "src/a.tsx", src_line: 3, src_column: 5 });
    expect(await of(at("a.js", 11))).toEqual({ src_file: "src/a.tsx", src_line: 4, src_column: 1 });
    for (const [column, line] of [[1, 2], [0, 1], [1, 0]]) expect(await of(at("a.js", column, line))).toBeUndefined();
  });

  test("画面と受け口の版が同じときだけ戻す（同じ名前の JS でも、版が違えば行が違うことがある）", async () => {
    await put("a.js", MAP);
    const of = sourcePositions(root, LIMITS);
    const [mine, other] = ["a".repeat(40), "b".repeat(40)];
    const report = { schema_version: 1, source: "render", error_type: "Error", tab_id: "t", ...at("a.js") } as const;
    const src = { src_file: "src/a.tsx", src_line: 3, src_column: 5 };
    expect(await withSourcePosition({ ...report, release: mine }, mine, of)).toEqual({ ...report, release: mine, ...src });
    expect(await withSourcePosition(report, undefined, of)).toEqual({ ...report, ...src });
    expect(await withSourcePosition({ ...report, release: other }, mine, of)).toEqual({ ...report, release: other });
    expect(await withSourcePosition(report, mine, of)).toEqual(report);
    expect(await withSourcePosition({ ...report, release: other }, undefined, of)).toEqual({ ...report, release: other });
  });

  test("src/ の外（部品・Next.js の中・おかしな名前）には戻さない", async () => {
    const of = sourcePositions(root, LIMITS);
    const names = ["./node_modules/react/index.js", "webpack/runtime", "../../etc/passwd", "src/../../x.ts", "src/a\nb.ts", "/src/a.ts"];
    for (const [i, source] of names.entries()) {
      await put(`${i}.js`, { ...MAP, sources: [source] });
      expect(await of(at(`${i}.js`)), source).toBeUndefined();
    }
  });

  test("無い・壊れている・大きすぎる対応表では、例外にせず元の位置のままにする", async () => {
    await put("broken.js", "{");
    await put("null.js", "null");
    await put("mappings.js", { ...MAP, mappings: 1 });
    // 例外にはならず、元の行・列が負になるもの。
    await put("line.js", { ...MAP, mappings: "AADI" });
    await put("column.js", { ...MAP, mappings: "AAEJ" });
    await put("large.js", { ...MAP, pad: "x".repeat(LIMITS.maxFileBytes) });
    const of = sourcePositions(root, LIMITS);
    for (const name of ["none.js", "broken.js", "null.js", "mappings.js", "line.js", "column.js", "large.js"]) {
      expect(await of(at(name)), name).toBeUndefined();
    }
    await put("a.js", MAP);
    expect(await of(at("a.js"))).toBeDefined();
    expect(await sourcePositions(path.join(root, "none"), LIMITS)(at("a.js"))).toBeUndefined();
  });

  test("読んだ対応表は使い回し、合計の上限を超えたら長く使っていないものから忘れる", async () => {
    const size = JSON.stringify(MAP).length;
    for (const name of ["a.js", "b.js", "c.js"]) await put(name, MAP);
    const of = sourcePositions(root, { ...LIMITS, maxCachedBytes: size * 2 });
    await Promise.all([of(at("a.js")), of(at("b.js")), of(at("a.js"))]);
    // c を読むと、最後に使った a は残り、b を忘れる。
    expect(await of(at("c.js"))).toBeDefined();
    await rm(path.join(root, "static"), { recursive: true });
    expect(await of(at("a.js"))).toBeDefined();
    expect(await of(at("c.js"))).toBeDefined();
    expect(await of(at("b.js"))).toBeUndefined();
  });

  test("対応表の読み込みが止まっても、覚えたものはすぐ使え、ほかは上限まで待って元の位置のままにする", async () => {
    await put("a.js", MAP);
    // 書き手が来るまで読み終わらないファイル。
    const stuck = path.join(root, "static/chunks/stuck.js.map");
    execFileSync("mkfifo", [stuck]);
    const patient = sourcePositions(root, { ...LIMITS, maxWaiting: 1, maxWaitMs: 60_000 });
    const hasty = sourcePositions(root, { ...LIMITS, maxWaitMs: 50 });
    expect(await patient(at("a.js"))).toBeDefined();
    const pending = patient(at("stuck.js"));
    let done = false;
    void pending.then(() => (done = true));
    // 覚えたものは待たない。待つ数の上限を超えた新しいものは、待たずに諦める。
    expect(await patient(at("a.js"))).toBeDefined();
    expect(await patient(at("b.js"))).toBeUndefined();
    expect(done).toBe(false);
    await writeFile(stuck, JSON.stringify(MAP));
    expect(await pending).toBeDefined();
    // 待つ時間の上限を超えても、読み込みは続き、終わった後は使える。
    expect(await hasty(at("stuck.js"))).toBeUndefined();
    await writeFile(stuck, JSON.stringify(MAP));
    await expect.poll(() => hasty(at("stuck.js"))).toBeDefined();
  });

  test("1 分間に新しく読む数を超えたら読まない。読み終えたものは使える", async () => {
    for (const name of ["a.js", "b.js"]) await put(name, MAP);
    const of = sourcePositions(root, { ...LIMITS, maxLoadsPerMinute: 1 });
    expect(await of(at("a.js"))).toBeDefined();
    expect(await of(at("b.js"))).toBeUndefined();
    expect(await of(at("a.js"))).toBeDefined();
  });
});
