import { expect, test, type Browser, type Locator, type Page } from "@playwright/test";

import { cleanupQueue, loginViaKeycloak, removeWorkflowApi, uniqueName } from "./helpers";

/// スマホ幅の「ブロックを追加」シートの一覧がスクロールできる（一覧の外枠が中身の高さまで伸びてシートに切られない）。
/// - 一覧はシートの中に収まり、指で上へ払うと一覧の中がスクロールして、最後のブロックまで届く。検索欄は上に残る。
/// - PC のキャンバスの＋から開くメニューは今までどおり高さの上限（384px）の中でスクロールする。
/// 前提: shiki-server が SHIKI__WORKFLOW__ENABLED=true。作ったワークフローは最後に消す。
/// `E2E_SHOTS_DIR` を渡すとスクリーンショットを撮る。

const SHOTS = process.env.E2E_SHOTS_DIR;

const cleanup = cleanupQueue();
test.afterEach(() => cleanup.run());

async function createFlow(page: Page): Promise<string> {
  const csrf = (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
  const name = uniqueName("wf-add-sheet");
  const res = await page.request.post("/api/workflows", {
    headers: { "x-csrf-token": csrf, "content-type": "application/json" },
    data: {
      ir: {
        ir_version: 1,
        name,
        display_name: name,
        triggers: [{ kind: "interactive" }],
        nodes: [{ id: "day", type: "transform.date", label: "予定の日", params: {} }],
        edges: [],
      },
    },
  });
  expect(res.status(), await res.text()).toBe(201);
  const id = ((await res.json()) as { id: string }).id;
  cleanup.add(() => removeWorkflowApi(page, id));
  return id;
}

/// ログインは PC の画面で済ませ、そのセッションをタッチ端末の文脈へ持ち込む（workflows-editor.spec と同じ）。
async function phonePage(browser: Browser, page: Page): Promise<Page> {
  const ctx = await browser.newContext({
    storageState: await page.context().storageState(),
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
    ignoreHTTPSErrors: true,
  });
  return ctx.newPage();
}

/// 要素の上で指を縦に動かす（CDP のタッチ入力。シートの下スワイプで閉じる処理と同じ経路を通す）。
/// `dy` が負なら上へ払う（要素の下の方から）、正なら下へ払う（要素の上の方から）。
async function swipe(page: Page, target: Locator, dy: number): Promise<void> {
  const box = await target.boundingBox();
  if (!box) throw new Error("払う対象が描かれていない");
  const cdp = await page.context().newCDPSession(page);
  const x = box.x + box.width / 2;
  const y0 = dy < 0 ? box.y + box.height - 30 : box.y + 30;
  const steps = 10;
  await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y: y0 }] });
  for (let i = 1; i <= steps; i++) {
    await cdp.send("Input.dispatchTouchEvent", {
      type: "touchMove",
      touchPoints: [{ x, y: y0 + (dy * i) / steps }],
    });
    // 指の動きらしく間を空ける（一度に送ると、ブラウザがスクロールに変換しないことがある）。
    await page.waitForTimeout(16);
  }
  await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
}

/// 「ブロックを追加」シートを開き、下から出てくるアニメーションが終わるまで待つ（途中の位置で払うと的を外す）。
async function openAddSheet(phone: Page, opener: Locator) {
  await opener.click();
  const sheet = phone.getByRole("dialog", { name: "ブロックを追加" });
  const menu = sheet.getByTestId("add-node-menu");
  await expect(menu).toBeVisible();
  let lastY = -1;
  await expect
    .poll(
      async () => {
        const y = (await sheet.boundingBox())?.y ?? -1;
        const settled = y === lastY;
        lastY = y;
        return settled;
      },
      { intervals: [150] },
    )
    .toBe(true);
  return { sheet, menu, list: menu.locator("> div").last() };
}

/// 一覧（検索欄の下のスクロール領域）の寸法。
function listMetrics(list: Locator) {
  return list.evaluate((el) => ({
    scrollHeight: el.scrollHeight,
    clientHeight: el.clientHeight,
    scrollTop: el.scrollTop,
  }));
}

test("スマホ幅のブロック追加シートの一覧は、シートの中でスクロールして最後まで届く", async ({ page, browser }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const id = await createFlow(page);
  const phone = await phonePage(browser, page);
  try {
    await phone.goto(`/workflows/${id}`);
    const flow = phone.getByTestId("workflow-mobile-flow");
    await expect(flow).toBeVisible({ timeout: 30_000 });
    const opener = flow.getByRole("button", { name: "「予定の日」の後ろにブロックを追加" });

    // 一覧が先頭にあるとき、一覧の上から下へ払うとシートが閉じる（一覧がスクロール要素になっても閉じる操作は残る）。
    {
      const { sheet, list } = await openAddSheet(phone, opener);
      expect((await listMetrics(list)).scrollTop).toBe(0);
      await swipe(phone, list, 300);
      await expect(sheet).toBeHidden();
      await expect(flow.getByText("予定の日", { exact: true })).toBeVisible();
    }

    const { sheet, menu, list } = await openAddSheet(phone, opener);
    const search = menu.getByRole("searchbox", { name: "ブロックを検索" });

    // 一覧の外枠がシートの中に収まり、一覧はスクロール要素になっている（中身の方が高い）。
    const [sheetBox, menuBox] = await Promise.all([sheet.boundingBox(), menu.boundingBox()]);
    if (!sheetBox || !menuBox) throw new Error("シートが描かれていない");
    expect(menuBox.y + menuBox.height, "一覧はシートの下端の中で終わる").toBeLessThanOrEqual(
      sheetBox.y + sheetBox.height + 1,
    );
    const before = await listMetrics(list);
    expect(before.scrollHeight, "ブロックが一覧の高さより多い").toBeGreaterThan(before.clientHeight + 100);
    if (SHOTS) await phone.screenshot({ path: `${SHOTS}/add-sheet-phone-top.png` });

    // 指で上へ払うと一覧の中がスクロールし、シートは開いたまま・検索欄は上に残る。
    await swipe(phone, list, -300);
    await expect.poll(async () => (await listMetrics(list)).scrollTop).toBeGreaterThan(100);
    await expect(sheet).toBeVisible();
    await expect(search).toBeInViewport();

    // 払い続けると最後まで届き、最後の項目がシートの中に見える。
    for (let i = 0; i < 12; i++) {
      const m = await listMetrics(list);
      if (m.scrollTop + m.clientHeight >= m.scrollHeight - 2) break;
      await swipe(phone, list, -400);
    }
    const end = await listMetrics(list);
    expect(end.scrollTop + end.clientHeight, "一覧の最後まで届く").toBeGreaterThanOrEqual(end.scrollHeight - 2);
    // 準備中の折りたたみ（閉じた details の中）は除き、画面に出ている最後の項目を見る。
    const lastItem = list.locator("li:visible, summary:visible").last();
    const lastBox = await lastItem.boundingBox();
    if (!lastBox) throw new Error("最後の項目が描かれていない");
    expect(lastBox.y + lastBox.height, "最後の項目はシートの下端より上に見える").toBeLessThanOrEqual(
      sheetBox.y + sheetBox.height + 1,
    );
    if (SHOTS) await phone.screenshot({ path: `${SHOTS}/add-sheet-phone-bottom.png` });

    // 最後までスクロールした位置で、一覧の末尾のブロックを選べる（シートが閉じ、ブロックが流れに入る）。
    const lastButton = list.locator("li > button:visible").last();
    await expect(lastButton).toBeInViewport({ ratio: 1 });
    const lastLabel = (await lastButton.locator("span > span").first().innerText()).trim();
    expect(lastLabel).not.toBe("");
    await lastButton.click();
    await expect(sheet).toBeHidden();
    // 足したブロックは流れに並ぶ（設定のパネルが上に開くので、役割でなく文字で探す）。
    await expect(flow.getByText(lastLabel, { exact: true }).first()).toBeVisible();
  } finally {
    await phone.context().close();
  }
});

test("PC のキャンバスの＋から開くブロックの一覧は、高さの上限の中でスクロールする", async ({ page }) => {
  test.setTimeout(90_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  const id = await createFlow(page);
  await page.goto(`/workflows/${id}`);
  const canvas = page.locator(".react-flow");
  await expect(canvas).toBeVisible({ timeout: 30_000 });
  await canvas.getByLabel("次のブロックを追加").first().click();
  const menu = page.getByTestId("add-node-menu");
  await expect(menu).toBeVisible();
  const box = await menu.boundingBox();
  if (!box) throw new Error("メニューが描かれていない");
  expect(box.height, "メニューは 384px の上限に収まる").toBeLessThanOrEqual(385);
  const list = menu.locator("> div").last();
  const m = await listMetrics(list);
  expect(m.scrollHeight).toBeGreaterThan(m.clientHeight + 100);
  await list.hover();
  await page.mouse.wheel(0, 400);
  await expect.poll(async () => (await listMetrics(list)).scrollTop).toBeGreaterThan(100);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/add-menu-pc.png` });
});
