import { expect, test, type Page, type WebSocketRoute } from "@playwright/test";
import * as decoding from "lib0/decoding";
import * as encoding from "lib0/encoding";
import * as syncProtocol from "y-protocols/sync";
import * as Y from "yjs";

import { cleanupQueue, loginViaKeycloak, trackCreatedResources, uniqueName } from "./helpers";

/// ノートの WebSocket が切れて、同じ画面のまま再接続したときの表示:
/// - 切れている間に退席した人が、参加者に残らない（まだいる人は戻る）
/// - 古い形（BigInt）の見出しの段を持つ文書が、再接続の後も正しい段で表示される

const cleanup = cleanupQueue();
test.beforeEach(({ page }) => trackCreatedResources(page, cleanup));
test.afterEach(() => cleanup.run());

const COLLAB_WS = /\/collab\/docs\/[^/]+\/ws$/;

async function createNote(page: Page): Promise<string> {
  return page.evaluate(async (name) => {
    const csrf = document.cookie.match(/(?:^|;\s*)shiki_csrf=([^;]+)/)?.[1] ?? "";
    const res = await fetch("/api/notes", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({ name, parent_id: null, markdown: null }),
    });
    if (!res.ok) throw new Error(`ノート作成に失敗: ${res.status}`);
    return ((await res.json()) as { id: string }).id;
  }, uniqueName("reconnect"));
}

async function expectSynced(page: Page) {
  await expect(page.getByTestId("note-sync-status")).toHaveText("同期済み", { timeout: 20_000 });
}

function participants(page: Page, count: number) {
  return page.getByRole("group", { name: `参加者 ${count} 人` });
}

test("再接続: 切れている間に退席した人は残らず、まだいる人は戻る", async ({ page }) => {
  let online = true;
  let current: WebSocketRoute | null = null;
  await page.routeWebSocket(COLLAB_WS, (ws) => {
    if (!online) {
      void ws.close();
      return;
    }
    current = ws;
    const server = ws.connectToServer();
    ws.onClose(() => void server.close());
  });
  const disconnect = async () => {
    online = false;
    await current?.close();
    await expect(page.getByTestId("note-sync-status")).not.toHaveText("同期済み");
  };

  await loginViaKeycloak(page);
  const id = await createNote(page);
  await page.goto(`/notes/${id}`);
  await expectSynced(page);
  const other = await page.context().newPage();
  await other.goto(`/notes/${id}`);
  await expectSynced(other);
  await expect(participants(page, 2)).toBeVisible();

  // 相手がまだいれば、再接続で戻る。
  await disconnect();
  await expect(participants(page, 1)).toBeVisible();
  online = true;
  await expectSynced(page);
  await expect(participants(page, 2)).toBeVisible();

  // 切れている間に相手が閉じる（文書を開いている人がいなくなる）。
  await disconnect();
  await other.close();
  online = true;
  await expectSynced(page);
  await expect(participants(page, 1)).toBeVisible();
});

test("再接続: 古い形の見出しの段を持つ文書も、正しい段で表示し続ける", async ({ page }) => {
  const doc = new Y.Doc();
  const heading = new Y.XmlElement("heading");
  // 以前のサーバーが書いた形。型の上は文字列だが、値はそのまま送られる。
  heading.setAttribute("level", 2n as unknown as string);
  heading.insert(0, [new Y.XmlText("古い見出し")]);
  doc.getXmlFragment("default").insert(0, [heading]);

  let current: WebSocketRoute | null = null;
  let connections = 0;
  await page.routeWebSocket(COLLAB_WS, (ws) => {
    current = ws;
    connections += 1;
    ws.onMessage((message) => {
      const decoder = decoding.createDecoder(new Uint8Array(message as Buffer));
      if (decoding.readVarUint(decoder) !== 0) return; // sync だけに答える
      const encoder = encoding.createEncoder();
      encoding.writeVarUint(encoder, 0);
      syncProtocol.readSyncMessage(decoder, encoder, doc, null);
      if (encoding.length(encoder) > 1) ws.send(Buffer.from(encoding.toUint8Array(encoder)));
    });
  });

  await loginViaKeycloak(page);
  const id = await createNote(page);
  await page.goto(`/notes/${id}`);
  await expectSynced(page);
  const shown = page.getByRole("heading", { level: 2, name: "古い見出し" });
  await expect(shown).toBeVisible();

  const before = connections;
  await (current as WebSocketRoute | null)?.close();
  await expect.poll(() => connections, { timeout: 15_000 }).toBeGreaterThan(before);
  await expectSynced(page);
  await expect(shown).toBeVisible();
  // 表示のために文書を書き換えない。
  expect(typeof heading.getAttribute("level")).toBe("bigint");
});
