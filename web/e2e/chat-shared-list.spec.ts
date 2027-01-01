import { expect, test, type Page } from "@playwright/test";

import { cleanupQueue, loginAs, loginViaKeycloak, uniqueName } from "./helpers";

/// 自分に共有された会話の一覧（左の履歴の種類「共有」・#649）:
/// - 会話を共有すると相手の一覧に出て、そこから開ける。共有を外すと消える。自分の履歴（すべて）には混ざらない。
/// - 行に持ち主だけの操作（スレッドの操作のメニュー）を出さない。
/// - 読み込みに失敗したら「ありません」と出さず、失敗ともう一度読み込む操作を出す。
/// 作った会話（共有のタプルも）とブラウザーの文脈は最後に片付ける。`E2E_SHOTS_DIR` があれば画面を撮る。

const SHOTS = process.env.E2E_SHOTS_DIR;
const LIST = /\/api\/threads\/shared-with-me(\?.*)?$/;
const cleanup = cleanupQueue();
test.afterEach(() => cleanup.run());

async function csrf(page: Page): Promise<Record<string, string>> {
  const token = (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
  return { "x-csrf-token": token, "content-type": "application/json" };
}

async function createThread(page: Page, title: string): Promise<string> {
  const res = await page.request.post("/api/threads", { headers: await csrf(page), data: { title } });
  expect(res.status(), await res.text()).toBe(200);
  const { id } = (await res.json()) as { id: string };
  cleanup.add(async () => {
    await page.request.delete(`/api/threads/${id}`, { headers: await csrf(page) });
  });
  return id;
}

async function setShare(page: Page, method: "POST" | "DELETE", id: string, target: { type: "user" | "role"; id: string }, role: string) {
  const res = await page.request.fetch(`/api/threads/${id}/shares`, {
    method,
    headers: await csrf(page),
    data: { target, role },
  });
  expect(res.status(), await res.text()).toBe(204);
}

test("共有された会話が相手の履歴の「共有」に出て、開ける。外すと消える（#649）", async ({ page, browser }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const bobCtx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 });
  cleanup.add(() => bobCtx.close());
  const bob = await bobCtx.newPage();
  await loginAs(bob, "bob");
  const bobId = ((await (await bob.request.get("/api/me")).json()) as { id: string }).id;

  const viewTitle = uniqueName("来期の販売計画の相談");
  const editTitle = uniqueName("定例会の議題");
  const viewId = await createThread(page, viewTitle);
  const editId = await createThread(page, editTitle);
  await setShare(page, "POST", viewId, { type: "user", id: bobId }, "viewer");
  // bob が入っている部署への共有（dev のシードの営業部）。
  await setShare(page, "POST", editId, { type: "role", id: "sales" }, "editor");

  await bob.goto("/");
  // 自分の履歴には混ざらない。
  await expect(bob.getByRole("tab", { name: "すべて" })).toHaveAttribute("aria-selected", "true");
  await expect(bob.getByRole("link", { name: viewTitle })).toHaveCount(0);

  await bob.getByRole("tab", { name: "共有された会話" }).click();
  const viewRow = bob.getByRole("listitem").filter({ hasText: viewTitle });
  await expect(viewRow).toBeVisible({ timeout: 20_000 });
  await expect(viewRow).toContainText(/Alice.*閲覧/);
  await expect(bob.getByRole("listitem").filter({ hasText: editTitle })).toContainText(/Alice.*編集/);
  // 持ち主だけの操作は出さない。
  await viewRow.hover();
  await expect(viewRow.getByRole("button")).toHaveCount(0);

  await viewRow.getByRole("link").click();
  await expect(bob).toHaveURL(new RegExp(`/c/${viewId}$`), { timeout: 30_000 });
  await expect(viewRow.getByRole("link")).toHaveAttribute("aria-current", "page");
  if (SHOTS) await bob.screenshot({ path: `${SHOTS}/shared-threads-pc.png` });

  // 開いたままでも、タブが表に戻ると、あとから増えた共有が出る。
  const laterTitle = uniqueName("あとから共有した会話");
  const laterId = await createThread(page, laterTitle);
  await setShare(page, "POST", laterId, { type: "user", id: bobId }, "viewer");
  await bob.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  // 直前に取り直していると、次は最短の間隔（30 秒）の後になる。
  await expect(bob.getByRole("listitem").filter({ hasText: laterTitle })).toBeVisible({ timeout: 40_000 });
  await expect(bob.getByRole("listitem").filter({ hasText: viewTitle })).toBeVisible();

  // スマホのドロワでも同じ一覧が出て、横にはみ出さない。
  const phoneCtx = await browser.newContext({
    storageState: await bobCtx.storageState(),
    viewport: { width: 390, height: 844 },
    deviceScaleFactor: 2,
    isMobile: true,
    hasTouch: true,
    reducedMotion: "reduce",
  });
  cleanup.add(() => phoneCtx.close());
  const phone = await phoneCtx.newPage();
  await phone.goto("/");
  await phone.getByRole("button", { name: "メニューを開く", exact: true }).tap();
  const drawer = phone.getByRole("dialog", { name: "ナビゲーション" });
  await drawer.getByRole("tab", { name: "共有された会話" }).tap();
  await expect(drawer.getByText(viewTitle)).toBeVisible({ timeout: 20_000 });
  const box = await drawer.boundingBox();
  const tab = await drawer.getByRole("tab", { name: "共有された会話" }).boundingBox();
  expect(tab!.x + tab!.width).toBeLessThanOrEqual(box!.x + box!.width);
  if (SHOTS) await phone.screenshot({ path: `${SHOTS}/shared-threads-phone.png` });
  // 行を選ぶとドロワが閉じて会話が開く。
  await drawer.getByRole("link").filter({ hasText: viewTitle }).tap();
  await expect(phone).toHaveURL(new RegExp(`/c/${viewId}$`), { timeout: 30_000 });
  await expect(drawer).toHaveCount(0);

  // 外すと、読み直したときに消える（選んだ種類は覚えている）。
  await setShare(page, "DELETE", viewId, { type: "user", id: bobId }, "viewer");
  await bob.goto("/");
  await expect(bob.getByRole("listitem").filter({ hasText: editTitle })).toBeVisible({ timeout: 20_000 });
  await expect(bob.getByText(viewTitle)).toHaveCount(0);
});

test("共有された会話を読み込めないときは、失敗ともう一度読み込む操作を出す（#649）", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  let served: "fail" | "empty" | "pending" = "fail";
  await page.route(LIST, (route) => {
    if (served === "fail") return route.fulfill({ status: 500, contentType: "application/json", body: '{"status":500}' });
    return route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ items: [], next_cursor: served === "pending" ? "c1" : null }),
    });
  });
  await page.goto("/");
  await page.getByRole("tab", { name: "共有された会話" }).click();
  const alert = page.getByRole("alert").filter({ hasText: "共有された会話を読み込めませんでした。" });
  await expect(alert).toBeVisible();
  await expect(page.getByText("共有された会話はありません。")).toHaveCount(0);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/shared-threads-error-pc.png` });

  // 見つからないまま続きだけがあるときは、「ありません」と出さずに続きを探せる。
  served = "pending";
  await alert.getByRole("button", { name: "もう一度読み込む" }).click();
  await expect(page.getByText("まだ見つかっていません。")).toBeVisible();
  await expect(page.getByText("共有された会話はありません。")).toHaveCount(0);

  served = "empty";
  await page.getByRole("button", { name: "さらに読み込む" }).click();
  await expect(page.getByText("共有された会話はありません。")).toBeVisible();
});

test("続きの読み込みに失敗しても、読み込み済みの会話は残り、失敗したところから読み直せる（#649）", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  const row = (n: number) => ({
    id: `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`,
    title: `共有の会話 ${n}`,
    owner_name: n === 1 ? null : "Alice",
    my_role: "commenter",
    updated_at: new Date(Date.now() - n * 60_000).toISOString(),
  });
  let failing = true;
  await page.route(LIST, (route) => {
    const cursor = new URL(route.request().url()).searchParams.get("cursor");
    if (cursor && failing) return route.fulfill({ status: 500, contentType: "application/json", body: '{"status":500}' });
    const body = cursor ? { items: [row(2)], next_cursor: null } : { items: [row(1)], next_cursor: "c1" };
    return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(body) });
  });
  await page.goto("/");
  await page.getByRole("tab", { name: "共有された会話" }).click();
  const alert = page.getByRole("alert").filter({ hasText: "続きを読み込めませんでした。" });
  await expect(alert).toBeVisible();
  // 名前が引けない持ち主は出さない。コメントの権限は「閲覧」と出す。
  const first = page.getByRole("listitem").filter({ hasText: "共有の会話 1" });
  await expect(first).toContainText("閲覧");
  await expect(first).not.toContainText("・");

  failing = false;
  await alert.getByRole("button", { name: "もう一度読み込む" }).click();
  await expect(page.getByRole("listitem").filter({ hasText: "共有の会話 2" })).toContainText("Alice・閲覧");
  await expect(first).toHaveCount(1);
  await expect(alert).toHaveCount(0);
});

test("続きまで読み込んだ後に表へ戻ると、途中に増えた共有が出て、外れた共有が消える（#649）", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  const base = Date.now();
  // n 分前に更新された会話（一覧は新しい順）。続きの位置は「最後に返した n」。
  let shared = Array.from({ length: 50 }, (_, i) => (i + 1) * 2);
  await page.route(LIST, (route) => {
    const q = new URL(route.request().url()).searchParams;
    const after = Number(q.get("cursor")?.slice(1) ?? 0);
    const limit = Number(q.get("limit"));
    const rest = shared.filter((n) => n > after).sort((a, b) => a - b);
    const got = rest.slice(0, limit);
    return route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        items: got.map((n) => ({
          id: `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`,
          title: `共有の会話 ${n} 番`,
          owner_name: "Alice",
          my_role: "viewer",
          updated_at: new Date(base - n * 60_000).toISOString(),
        })),
        next_cursor: rest.length > limit ? `c${got[got.length - 1]}` : null,
      }),
    });
  });
  await page.goto("/");
  await page.getByRole("tab", { name: "共有された会話" }).click();
  await page.getByText("共有の会話 60 番").scrollIntoViewIfNeeded();
  await expect(page.getByText("共有の会話 100 番")).toHaveCount(1);

  shared = [...shared.filter((n) => n !== 90), 81];
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByText("共有の会話 81 番")).toHaveCount(1);
  await expect(page.getByText("共有の会話 90 番")).toHaveCount(0);
  await expect(page.getByText("共有の会話 100 番")).toHaveCount(1);
});

test("取り直しに失敗しても表示中の一覧は残り、失敗ともう一度読み込む操作が出る。続けては頼まない（#649）", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  let failing = false;
  let title = "取り直す前の題名";
  let asked = 0;
  await page.route(LIST, (route) => {
    asked += 1;
    if (failing) return route.fulfill({ status: 500, contentType: "application/json", body: '{"status":500}' });
    return route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        items: [
          {
            id: "00000000-0000-4000-8000-000000000001",
            title,
            owner_name: "Alice",
            my_role: "viewer",
            updated_at: new Date().toISOString(),
          },
        ],
        next_cursor: null,
      }),
    });
  });
  await page.goto("/");
  await page.getByRole("tab", { name: "共有された会話" }).click();
  await expect(page.getByText("取り直す前の題名")).toBeVisible();

  failing = true;
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  const alert = page.getByRole("alert").filter({ hasText: "一覧を更新できませんでした。" });
  await expect(alert).toBeVisible();
  await expect(page.getByText("取り直す前の題名")).toBeVisible();

  failing = false;
  title = "取り直した後の題名";
  await alert.getByRole("button", { name: "もう一度読み込む" }).click();
  await expect(page.getByText("取り直した後の題名")).toBeVisible();
  await expect(alert).toHaveCount(0);

  // タブを続けて行き来しても、最短の間隔が過ぎるまでは頼まない。
  const before = asked;
  await page.evaluate(() => {
    for (let i = 0; i < 5; i += 1) document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.waitForTimeout(1_500);
  expect(asked).toBe(before);
});

test("見えない会話ばかりで取り直しが途中で止まっても、読み込み済みの行は消えず、続きから照合する（#649）", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  await page.clock.install();
  // 上限に届いた人の応答: 1 往復で候補を 10 ずつ見て、見える会話だけを返す（続きの位置は見た所まで）。
  const base = Date.now();
  const CANDIDATES = 200;
  let visible = new Map([3, 58, 70].map((n) => [n, `共有の会話 ${n} 番`]));
  let asked = 0;
  await page.route(LIST, (route) => {
    asked += 1;
    const from = Number(new URL(route.request().url()).searchParams.get("cursor")?.slice(1) ?? 0);
    const to = from + 10;
    return route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        items: [...visible]
          .filter(([n]) => n > from && n <= to)
          .sort(([a], [b]) => a - b)
          .map(([n, title]) => ({
            id: `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`,
            title,
            owner_name: "Alice",
            my_role: "viewer",
            updated_at: new Date(base - n * 60_000).toISOString(),
          })),
        next_cursor: to < CANDIDATES ? `c${to}` : null,
      }),
    });
  });
  const row = (n: number) => page.getByText(`共有の会話 ${n} 番`);
  await page.goto("/");
  await page.getByRole("tab", { name: "共有された会話" }).click();
  // 3 番は初めの 5 往復、58・70 番は次の 5 往復で見つかる。その次は 0 件なので「さらに読み込む」で止まる。
  await expect(row(70)).toHaveCount(1);
  await expect(page.getByText("続きはまだ見つかっていません。")).toBeVisible();

  // 1 回目の取り直しは 50 番まで: 新しい行は出るが、その先の行は確かめていないので残す。
  visible = new Map([
    [1, "共有の会話 1 番"],
    [3, "共有の会話 3 番"],
    [55, "共有の会話 55 番"],
    [70, "共有の会話 70 番"],
  ]);
  const before = asked;
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await expect(row(1)).toHaveCount(1);
  for (const n of [3, 58, 70]) await expect(row(n)).toHaveCount(1);
  await expect(row(55)).toHaveCount(0);
  expect(asked - before).toBe(5);

  // 間隔を空けた次の回は続きから照合し、外れた 58 番が消えて、途中に増えた 55 番が出る。
  await page.clock.fastForward(31_000);
  await expect(row(55)).toHaveCount(1);
  await expect(row(58)).toHaveCount(0);
  for (const n of [1, 3, 70]) await expect(row(n)).toHaveCount(1);
  expect(asked - before).toBeLessThanOrEqual(10);
});

test("読み込み済みが 1 回の取り直しの量（500 件）を超えても、一覧は短くならない（#649）", async ({ page }) => {
  test.setTimeout(90_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  await page.clock.install();
  const base = Date.now();
  let shared = Array.from({ length: 560 }, (_, i) => i + 1);
  let bulk = true;
  await page.route(LIST, (route) => {
    const q = new URL(route.request().url()).searchParams;
    const after = Number(q.get("cursor")?.slice(1) ?? 0);
    const rest = shared.filter((n) => n > after);
    // 初めの読み込みだけ 1 回で多く返し、下までスクロールする手間を省く。
    const got = rest.slice(0, bulk ? 560 : Number(q.get("limit")));
    return route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        items: got.map((n) => ({
          id: `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`,
          title: `共有の会話 ${n} 番`,
          owner_name: "Alice",
          my_role: "viewer",
          updated_at: new Date(base - n * 60_000).toISOString(),
        })),
        next_cursor: rest.length > got.length ? `c${got[got.length - 1]}` : null,
      }),
    });
  });
  const rows = page.getByText(/^共有の会話 \d+ 番$/);
  await page.goto("/");
  await page.getByRole("tab", { name: "共有された会話" }).click();
  await expect(rows).toHaveCount(560);

  bulk = false;
  shared = shared.filter((n) => n !== 10 && n !== 540);
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  // 1 回目: 見た範囲の 10 番だけが消え、まだ見ていない 501 番より後ろは残る。
  await expect(rows).toHaveCount(559);
  await expect(page.getByText("共有の会話 540 番")).toHaveCount(1);
  await page.clock.fastForward(31_000);
  await expect(rows).toHaveCount(558);
  await expect(page.getByText("共有の会話 540 番")).toHaveCount(0);
});
