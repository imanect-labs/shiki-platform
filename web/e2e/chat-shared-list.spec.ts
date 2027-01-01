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

  // 共有を外し、別の会話を共有する。種類を選び直すと一覧を読み直し、外した会話は消えて新しい会話が出る。
  const laterTitle = uniqueName("あとから共有した会話");
  const laterId = await createThread(page, laterTitle);
  await setShare(page, "DELETE", viewId, { type: "user", id: bobId }, "viewer");
  await setShare(page, "POST", laterId, { type: "user", id: bobId }, "viewer");
  await bob.getByRole("tab", { name: "すべて" }).click();
  await bob.getByRole("tab", { name: "共有された会話" }).click();
  const list = bob.getByRole("listitem");
  await expect(list.filter({ hasText: laterTitle })).toBeVisible();
  await expect(list.filter({ hasText: editTitle })).toBeVisible();
  await expect(list.filter({ hasText: viewTitle })).toHaveCount(0);

  // 画面を読み直しても同じ（選んだ種類は覚えている）。
  await bob.goto("/");
  await expect(list.filter({ hasText: editTitle })).toBeVisible({ timeout: 20_000 });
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

test("短いページや 0 件のページに続きが付いても、見つかるまで続けて頼み、止まったら押して探せる（#649）", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  // 見られる会話が上限に届いた人への応答: 1 往復で候補を 10 ずつ見て、見える会話だけを返す（続きの位置は見た所まで）。
  const base = Date.now();
  const visible = [3, 58, 155];
  const asked: number[] = [];
  await page.route(LIST, (route) => {
    const from = Number(new URL(route.request().url()).searchParams.get("cursor")?.slice(1) ?? 0);
    const to = from + 10;
    asked.push(from);
    return route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        items: visible
          .filter((n) => n > from && n <= to)
          .map((n) => ({
            id: `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`,
            title: `共有の会話 ${n} 番`,
            owner_name: "Alice",
            my_role: "viewer",
            updated_at: new Date(base - n * 60_000).toISOString(),
          })),
        next_cursor: to < 160 ? `c${to}` : null,
      }),
    });
  });
  const row = (n: number) => page.getByText(`共有の会話 ${n} 番`, { exact: true });
  await page.goto("/");
  await page.getByRole("tab", { name: "共有された会話" }).click();
  // 3 番は初めの 5 往復、58 番は次の 5 往復で見つかる。その次の 5 往復は 0 件なので、そこで止まる。
  await expect(page.getByText("続きはまだ見つかっていません。")).toBeVisible();
  for (const n of [3, 58]) await expect(row(n)).toHaveCount(1);
  expect(Math.max(...asked)).toBe(140);

  // タブを行き来しても、止まった一覧は勝手に読み始めない。
  const before = asked.length;
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.waitForTimeout(1_000);
  expect(asked.length).toBe(before);

  await page.getByRole("button", { name: "さらに読み込む" }).click();
  for (const n of [3, 58, 155]) await expect(row(n)).toHaveCount(1);
  await expect(page.getByText("続きはまだ見つかっていません。")).toHaveCount(0);
  await expect(page.getByText("共有された会話はありません。")).toHaveCount(0);
});
