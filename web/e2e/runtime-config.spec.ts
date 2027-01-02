import { spawn, type ChildProcess } from "node:child_process";
import { createHash } from "node:crypto";
import { createServer, request, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import path from "node:path";

import { expect, test } from "@playwright/test";

import { publicConfigFromEnv } from "../src/lib/runtime-config";

/// 接続先が起動時の環境変数で決まること（同じビルドを、ホスト名の違う環境で使えること）。
///
/// 1 つのビルドを、宛先の違う 2 つの環境変数で同時に起動し、API・認証・共同編集の WebSocket がそれぞれの上流へ届くことと、
/// ブラウザが受け取る接続先が混ざらないことを、合成の上流で確かめる。

const WEB_DIR = path.resolve(__dirname, "..");

async function listen(server: Server): Promise<number> {
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return (server.address() as AddressInfo).port;
}

/// 名乗る上流。HTTP は名前と届いたパスを返し、`/auth/login` はログイン画面へのリダイレクトと Cookie を返す。
/// WebSocket は upgrade を受け、101 の応答に名前と届いたパスを載せる。
async function startBackend(name: string): Promise<{ port: number; server: Server }> {
  const server = createServer((req, res) => {
    req.resume();
    if (req.url?.startsWith("/auth/login")) {
      res
        .writeHead(302, {
          location: `https://idp.${name}.test/authorize`,
          "set-cookie": [`flow=${name}; Path=/; HttpOnly`, "second=1; Path=/"],
        })
        .end();
      return;
    }
    res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ name, url: req.url }));
  });
  server.on("upgrade", (req, socket) => {
    const accept = createHash("sha1")
      .update(`${req.headers["sec-websocket-key"]}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
      .digest("base64");
    socket.end(
      `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n` +
        `x-backend: ${name}\r\nx-url: ${req.url}\r\nx-cookie: ${req.headers.cookie}\r\n\r\n`,
    );
  });
  return { port: await listen(server), server };
}

type Env = { name: string; origin: string; proc: ChildProcess; server: Server };

async function startEnv(name: string): Promise<Env> {
  const backend = await startBackend(name);
  const probe = createServer();
  const port = await listen(probe);
  await new Promise((r) => probe.close(r));
  const proc = spawn(path.join(WEB_DIR, "node_modules/.bin/next"), ["start", "-p", String(port)], {
    cwd: WEB_DIR,
    env: {
      ...process.env,
      NODE_ENV: "production",
      OTEL_EXPORTER_OTLP_ENDPOINT: "",
      BACKEND_ORIGIN: `http://127.0.0.1:${backend.port}`,
      NEXT_PUBLIC_GATEWAY_ORIGIN: `https://${name}.test`,
      NEXT_PUBLIC_B1_ORIGIN: `https://apps.${name}.test/`,
      NEXT_PUBLIC_OIDC_ISSUER: `https://auth.${name}.test/realms/shiki`,
      NEXT_PUBLIC_COLLAB_WS_ORIGIN: "",
    },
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
      return { name, origin, proc, server: backend.server };
    } catch {
      if (Date.now() > deadline || proc.exitCode !== null) throw new Error(`web が起動しません:\n${log}`);
      await new Promise((r) => setTimeout(r, 250));
    }
  }
}

/// WebSocket の upgrade を送り、101 の応答ヘッダを返す。
function upgrade(url: string): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    const req = request(url, {
      headers: {
        connection: "Upgrade",
        upgrade: "websocket",
        "sec-websocket-version": "13",
        "sec-websocket-key": "dGhlIHNhbXBsZSBub25jZQ==",
        cookie: "shiki_session=s1",
      },
    });
    req.on("upgrade", (res, socket) => {
      socket.destroy();
      resolve(res.headers);
    });
    req.on("response", (res) => reject(new Error(`upgrade されず ${res.statusCode} が返った`)));
    req.on("error", reject);
    req.setTimeout(10_000, () => req.destroy(new Error("upgrade の応答が無い")));
    req.end();
  });
}

test.describe("接続先を起動時に渡す（同じビルドを 2 つの環境で起動）", () => {
  let envs: Env[] = [];

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    envs = await Promise.all(["alpha", "beta"].map(startEnv));
  });

  test.afterAll(() => {
    for (const e of envs) {
      e.proc.kill("SIGTERM");
      e.server.close();
    }
  });

  test("API・認証・WebSocket が、それぞれの環境の上流へ届く", async () => {
    for (const { name, origin } of envs) {
      const api = await fetch(`${origin}/api/nodes/a%2Fb?q=%E3%81%82`);
      expect(await api.json()).toEqual({ name, url: "/nodes/a%2Fb?q=%E3%81%82" });

      const auth = await fetch(`${origin}/auth/session?x=1%2F2`);
      expect(await auth.json()).toEqual({ name, url: "/auth/session?x=1%2F2" });
      // POST（ログアウト）も本文ごと通る。
      const post = await fetch(`${origin}/auth/logout`, { method: "POST", body: "a=1" });
      expect(await post.json()).toEqual({ name, url: "/auth/logout" });

      const login = await fetch(`${origin}/auth/login?next=%2Fdrive`, { redirect: "manual" });
      expect(login.status).toBe(302);
      expect(login.headers.get("location")).toBe(`https://idp.${name}.test/authorize`);
      expect(login.headers.getSetCookie()).toEqual([`flow=${name}; Path=/; HttpOnly`, "second=1; Path=/"]);

      // 内部の宛先をブラウザへ出さない。
      const plainWs = await fetch(`${origin}/api/collab/docs/d1/ws`);
      for (const res of [api, auth, login, plainWs]) {
        expect([...res.headers].filter(([k, v]) => k.startsWith("x-middleware") || v.includes("127.0.0.1"))).toEqual([]);
      }

      const ws = await upgrade(`${origin}/api/collab/docs/d1/ws`);
      expect(ws).toMatchObject({ "x-backend": name, "x-url": "/collab/docs/d1/ws", "x-cookie": "shiki_session=s1" });
    }
  });

  test("ブラウザが画面の前に受け取る接続先は、その環境のものだけ", async ({ browser }) => {
    for (const { name, origin } of envs) {
      const page = await browser.newPage();
      // `error` が無いと、画面が自動でログインへ送り、設定を読む前に文書が入れ替わることがある。
      await page.goto(`${origin}/login?error=fixture`);
      await expect(page.getByText("もう一度ログイン")).toBeVisible();
      expect(await page.evaluate(() => window.__SHIKI_PUBLIC_CONFIG__)).toEqual({
        gatewayOrigin: `https://${name}.test`,
        b1Origin: `https://apps.${name}.test`,
        oidcIssuer: `https://auth.${name}.test/realms/shiki`,
        collabWsOrigin: "",
      });
      await page.close();
      const script = await fetch(`${origin}/runtime-config.js`);
      expect(script.headers.get("cache-control")).toBe("no-store");
      expect(script.headers.get("content-type")).toContain("text/javascript");
      // サーバー側だけの宛先は渡さない。
      expect(await script.text()).not.toContain("127.0.0.1");
    }
  });
});

test("空の値は未設定として既定に倒し、末尾の / を落とす", () => {
  const config = publicConfigFromEnv({ NEXT_PUBLIC_B1_ORIGIN: " ", NEXT_PUBLIC_GATEWAY_ORIGIN: "https://g.test//" });
  expect(config).toEqual({
    gatewayOrigin: "https://g.test",
    b1Origin: "http://localhost:8091",
    oidcIssuer: "http://localhost:8081/realms/shiki",
    collabWsOrigin: "",
  });
});
