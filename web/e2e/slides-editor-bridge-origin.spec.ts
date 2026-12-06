import { createServer, type Server } from "node:http";
import { join } from "node:path";

import { expect, test, type Page } from "@playwright/test";
import { build } from "esbuild";

/// スライド砂箱ブリッジの送信先オリジン（#716）。
///
/// 実際の `EditorBridge`（親側）と砂箱側の `acceptPort` をそれぞれバンドルし、別オリジンの
/// 2 つのローカルサーバから配信して、MessagePort が**設定したオリジンにだけ**届くことを確かめる。
/// targetOrigin を `"*"` に戻すと「不一致なら届かない」のテストが落ちる。
/// アプリ本体・ログインは使わない（ブラウザの配送の仕様とブリッジの組み合わせだけを見る）。

const WEB = join(__dirname, "..");

async function bundle(contents: string): Promise<string> {
  const out = await build({
    stdin: { contents, resolveDir: WEB, loader: "ts" },
    bundle: true,
    format: "iife",
    write: false,
    logLevel: "silent",
    tsconfig: join(WEB, "tsconfig.json"),
  });
  return out.outputFiles[0].text;
}

/// 親ページ: 実際の EditorBridge と isolatedEditorOrigin を window に出す。
const PARENT_ENTRY = `
import { EditorBridge, isolatedEditorOrigin } from "@/components/slides/editor-bridge";
(window as any).isolatedEditorOrigin = isolatedEditorOrigin;
(window as any).connect = (src: string, targetOrigin: string, waitMs: number) =>
  new Promise<string[]>((resolve) => {
    const iframe = document.createElement("iframe");
    iframe.setAttribute("sandbox", "allow-scripts allow-same-origin");
    const got: string[] = [];
    iframe.addEventListener("load", () => {
      const bridge = new EditorBridge(iframe, targetOrigin, (msg) => got.push(msg.type));
      setTimeout(() => { bridge.close(); resolve(got); }, waitMs);
    });
    iframe.src = src;
    document.body.appendChild(iframe);
  });
`;

/// 砂箱ページ: 実際の acceptPort で port を受け取り、ready を返す（main.ts と同じ手順）。
const SANDBOX_ENTRY = `
import { acceptPort } from "./editor-sandbox/src/bridge";
void acceptPort(() => {}).then((port) => port.postMessage({ type: "ready" }));
`;

function serve(script: string): Server {
  return createServer((_req, res) => {
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    res.end(`<!doctype html><meta charset="utf-8"><body><script>${script}</script></body>`);
  });
}

async function listen(server: Server): Promise<string> {
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const addr = server.address();
  if (!addr || typeof addr === "string") throw new Error("listen に失敗");
  return `http://127.0.0.1:${addr.port}`;
}

let parent: Server;
let sandbox: Server;
let other: Server;
let parentOrigin: string;
let sandboxOrigin: string;
let otherOrigin: string;

test.beforeAll(async () => {
  const [parentJs, sandboxJs] = await Promise.all([bundle(PARENT_ENTRY), bundle(SANDBOX_ENTRY)]);
  parent = serve(parentJs);
  sandbox = serve(sandboxJs);
  other = serve(sandboxJs);
  [parentOrigin, sandboxOrigin, otherOrigin] = await Promise.all([
    listen(parent),
    listen(sandbox),
    listen(other),
  ]);
});

test.afterAll(async () => {
  await Promise.all(
    [parent, sandbox, other].map((s) => new Promise<void>((resolve) => s.close(() => resolve()))),
  );
});

async function openParent(page: Page) {
  await page.goto(`${parentOrigin}/`);
  await page.waitForFunction(() => "connect" in window);
}

test("送信先が砂箱のオリジンと一致すれば port が届き ready が返る", async ({ page }) => {
  await openParent(page);
  const got = await page.evaluate(
    ([src, origin]) =>
      (window as unknown as { connect: (s: string, o: string, w: number) => Promise<string[]> })
        .connect(src, origin, 2000),
    [`${sandboxOrigin}/sandbox`, sandboxOrigin] as const,
  );
  expect(got).toContain("ready");
});

test("送信先と砂箱のオリジンが違えば port は届かない（\"*\" への回帰を検出する）", async ({
  page,
}) => {
  await openParent(page);
  const got = await page.evaluate(
    ([src, origin]) =>
      (window as unknown as { connect: (s: string, o: string, w: number) => Promise<string[]> })
        .connect(src, origin, 2000),
    [`${sandboxOrigin}/sandbox`, otherOrigin] as const,
  );
  expect(got).toEqual([]);
});

test("砂箱の配信オリジンが親と同じ設定では起動しない（null）", async ({ page }) => {
  await openParent(page);
  const result = await page.evaluate(
    ([parentO, sandboxO]) => {
      const f = (window as unknown as { isolatedEditorOrigin: (b: string, p: string) => string | null })
        .isolatedEditorOrigin;
      return {
        same: f(`${parentO}/`, parentO),
        other: f(`${sandboxO}/`, parentO),
      };
    },
    [parentOrigin, sandboxOrigin] as const,
  );
  expect(result.same).toBeNull();
  expect(result.other).toBe(sandboxOrigin);
});
