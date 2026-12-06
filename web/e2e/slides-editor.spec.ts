import { expect, test } from "@playwright/test";

import { cleanupQueue, loginViaKeycloak, trackCreatedResources, uniqueName } from "./helpers";

// 作ったスライド（ドライブのトップ）を片付ける（BUG-126）。別のコンテキストで作るテストは、コンテキストを閉じる前に
// 片付ける（閉じた後は片付けの要求を送れない）。落ちたテストの分はテストの後に片付ける。
const cleanup = cleanupQueue();
test.afterEach(() => cleanup.run());

/// スライドエディタ（Task 11.2）: GrapesJS 砂箱の起動・編集の Yjs 反映・2 コンテキスト収束。
/// エディタバンドル（app-gateway /builtin）が未配備の環境ではスキップする
/// （compose への同梱は Task 11.5 系のデプロイ PR で行う）。

const BUILTIN_URL = process.env.E2E_B1_ORIGIN
  ? `${process.env.E2E_B1_ORIGIN}/builtin/slide-editor`
  : "http://localhost:8091/builtin/slide-editor";

test.beforeAll(async () => {
  const res = await fetch(BUILTIN_URL).catch(() => null);
  test.skip(!res?.ok, `エディタバンドル未配備のためスキップ（${BUILTIN_URL}）`);
});

test("編集がもう一方のユーザーの画面に収束する（共同編集）", async ({ browser }) => {
  // ユーザー A がスライドを作成して編集する。
  const ctxA = await browser.newContext();
  const pageA = await ctxA.newPage();
  trackCreatedResources(pageA, cleanup);
  await loginViaKeycloak(pageA);
  await pageA.goto("/drive");
  await pageA.getByRole("button", { name: "新規作成" }).click();
  await pageA.getByTestId("new-slide").click();
  await pageA.waitForURL(/\/slides\//, { timeout: 20_000 });
  const slideUrl = pageA.url();

  // エディタ iframe: 別オリジン隔離（allow-scripts allow-same-origin のみ・それ以上を許可しない）。
  const frame = pageA.getByTestId("slide-editor-frame");
  await expect(frame).toBeVisible({ timeout: 20_000 });
  expect(await frame.getAttribute("sandbox")).toBe("allow-scripts allow-same-origin");

  // キャンバスで見出しを編集する（RTE）。
  const canvas = pageA
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  const h1 = canvas.locator("h1").first();
  await h1.dblclick();
  await pageA.keyboard.press("ControlOrMeta+a");
  const typed = uniqueName("共同編集テスト");
  await pageA.keyboard.type(typed);
  // キャンバスの余白クリックで RTE を確定させる（実ユーザーの操作と同じ経路）。
  await canvas.locator("body").click({ position: { x: 10, y: 10 } });

  // 同一ユーザーの別セッション（別タブ相当）で同じスライドを開くと、編集が反映されている。
  const ctxB = await browser.newContext();
  const pageB = await ctxB.newPage();
  await loginViaKeycloak(pageB);
  await pageB.goto(slideUrl);
  const filmstripB = pageB.getByTestId("slide-filmstrip");
  await expect(filmstripB).toBeVisible({ timeout: 20_000 });
  // フィルムストリップのサムネイル（sandbox iframe）に編集後のテキストが出る。
  await expect(
    pageB.frameLocator('[data-testid="slide-frame"] iframe').first().getByText(typed),
  ).toBeVisible({ timeout: 20_000 });

  await cleanup.run();
  await ctxA.close();
  await ctxB.close();
});

test("スライドの追加が反映され、切替時に未確定編集が失われない", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  await page.getByRole("button", { name: "新規作成" }).click();
  await page.getByTestId("new-slide").click();
  await page.waitForURL(/\/slides\//, { timeout: 20_000 });
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 20_000 });

  // RTE で編集したまま（確定操作なしで）スライドを追加 → 切替前の編集が確定・保全される。
  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  await canvas.locator("h1").first().dblclick();
  await page.keyboard.press("ControlOrMeta+a");
  const typed = uniqueName("切替前の編集");
  await page.keyboard.type(typed);
  await page.getByTestId("slide-add").click();

  // フィルムストリップが 2 枚になり、1 枚目のサムネイルに編集内容が残る。
  const thumbs = page.getByTestId("slide-filmstrip").getByTestId("slide-frame");
  await expect(thumbs).toHaveCount(2, { timeout: 20_000 });
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').first().getByText(typed),
  ).toBeVisible({ timeout: 20_000 });
});

test("箇条書きは Enter で次の項目になり、先頭の Backspace で前の項目へつながる", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name,
        content: {
          version: 1,
          slides: [
            {
              id: crypto.randomUUID(),
              html: '<section class="layout-content"><h2>論点</h2><ul><li>一つ目</li><li>二つ目</li></ul></section>',
            },
          ],
        },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-list")}.slide`);
  await page.goto(`/slides/${id}`);

  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  const items = canvas.locator("ul > li");
  await expect(items).toHaveCount(2, { timeout: 20_000 });

  // 末尾で Enter → 次の項目に続けて書ける。空の項目で Enter → 空の黒丸を残さずに終わる。
  await items.nth(1).dblclick();
  await page.keyboard.press("End");
  await page.keyboard.press("Enter");
  await page.keyboard.type("三つ目");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Enter");
  await expect(items).toHaveText(["一つ目", "二つ目", "三つ目"]);

  // 途中で Enter → そこで分かれる。続けて先頭で Backspace → 元どおりつながり、継ぎ目から書ける。
  await items.nth(0).dblclick();
  await page.keyboard.press("Home");
  await page.keyboard.press("ArrowRight");
  await page.keyboard.press("Enter");
  await expect(items).toHaveText(["一", "つ目", "二つ目", "三つ目"]);
  await page.keyboard.press("Backspace");
  await page.keyboard.type("・");
  await expect(items).toHaveText(["一・つ目", "二つ目", "三つ目"]);

  // ツールバーのポップオーバーは、キャンバスでの Escape・クリックでも閉じる（iframe の中の操作は
  // 外側の操作として届かない）。
  const colors = page.getByRole("dialog").filter({ hasText: "既定の色に戻す" });
  await page.getByTestId("slide-text-color").click();
  await expect(colors).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(colors).toBeHidden();
  await page.getByTestId("slide-text-color").click();
  await expect(colors).toBeVisible();
  await items.nth(2).click();
  await expect(colors).toBeHidden();
  // スライドの外の余白（砂箱の文書）を押しても閉じる。
  await items.nth(2).dblclick();
  await page.getByTestId("slide-text-color").click();
  await expect(colors).toBeVisible();
  await page.frameLocator('[data-testid="slide-editor-frame"]').locator("body").click({ position: { x: 6, y: 6 } });
  await expect(colors).toBeHidden();

  // 確定するとフィルムストリップ（保存された内容）にも出る。
  await canvas.locator("body").click({ position: { x: 10, y: 10 } });
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').first().locator("ul > li"),
  ).toHaveText(["一・つ目", "二つ目", "三つ目"], { timeout: 20_000 });
});

test("表のセルを直接直せ、Tab でセルを移り、行と列を足して消せる", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name,
        content: {
          version: 1,
          slides: [
            {
              id: crypto.randomUUID(),
              html:
                '<section class="layout-content"><h2>比較</h2><table><thead><tr><th>項目</th><th>案 A</th></tr></thead>' +
                "<tbody><tr><td>費用</td><td>100</td></tr></tbody></table></section>",
            },
          ],
        },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-table")}.slide`);
  await page.goto(`/slides/${id}`);

  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  const rows = canvas.locator("tbody tr");
  await expect(rows).toHaveCount(1, { timeout: 20_000 });

  // セルをダブルクリックして書き足し、Tab で次のセルへ。最後のセルの Tab は行を足して移る。
  await canvas.locator("td").nth(1).dblclick();
  await page.keyboard.press("End");
  await page.keyboard.type(" 万円");
  await page.keyboard.press("Tab");
  await page.keyboard.type("期間");
  await page.keyboard.press("Tab");
  await page.keyboard.type("3 か月");
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0).locator("td")).toHaveText(["費用", "100 万円"]);
  await expect(rows.nth(1).locator("td")).toHaveText(["期間", "3 か月"]);

  // ツールバーの表メニューで、選んだセルの右に列を足し、その列を消す。見出しの行の上には足せない。
  await canvas.locator("th").nth(0).click();
  await page.getByTestId("slide-table").click();
  await expect(page.getByTestId("slide-table-row-above")).toBeDisabled();
  await page.getByTestId("slide-table-col-right").click();
  await expect(canvas.locator("thead th")).toHaveCount(3);
  await expect(rows.nth(1).locator("td")).toHaveText(["期間", "", "3 か月"]);
  // 閉じる途中（アニメーション中）のメニューは押しても開き直さないので、閉じ切ってから開く。
  await expect(page.getByRole("menu")).toHaveCount(0);
  await page.getByTestId("slide-table").click();
  await page.getByTestId("slide-table-col-delete").click();
  await expect(canvas.locator("thead th")).toHaveCount(2);

  // 本文の行を消すと残りの行が詰まり、フィルムストリップ（保存された内容）にも出る。
  await rows.nth(0).locator("td").nth(0).click();
  await expect(page.getByRole("menu")).toHaveCount(0);
  await page.getByTestId("slide-table").click();
  await page.getByTestId("slide-table-row-delete").click();
  await expect(rows).toHaveCount(1);
  await canvas.locator("body").click({ position: { x: 10, y: 10 } });
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').first().locator("tbody td"),
  ).toHaveText(["期間", "3 か月"], { timeout: 20_000 });
});

test("レイアウトを変えると、見出し・項目・注記を保ったまま組み直し、元に戻せる", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name,
        content: {
          version: 1,
          slides: [
            {
              id: crypto.randomUUID(),
              html:
                '<section class="layout-content"><p class="eyebrow">現状</p><h2>三つの課題</h2><p class="lead">調査で見えたこと</p>' +
                "<ul><li>探す手間</li><li>集計の遅れ</li><li><strong>属人化</strong></li></ul>" +
                '<p class="footnote">出典: 社内調査</p></section>',
            },
          ],
        },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-relayout")}.slide`);
  await page.goto(`/slides/${id}`);

  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("ul > li")).toHaveCount(3, { timeout: 20_000 });

  // 3 つのカードへ: 箇条書きの各項目がカードの見出しになり、上見出し・見出し・リード・注記はそのまま残る。
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-cards").click();
  await expect(canvas.locator(".card h3")).toHaveText(["探す手間", "集計の遅れ", "属人化"]);
  await expect(canvas.locator(".card h3 strong")).toHaveText("属人化");
  await expect(canvas.locator("h2")).toHaveText("三つの課題");
  await expect(canvas.locator(".eyebrow")).toHaveText("現状");
  await expect(canvas.locator(".lead")).toHaveText("調査で見えたこと");
  await expect(canvas.locator(".footnote")).toHaveText("出典: 社内調査");
  await expect(canvas.locator("ul")).toHaveCount(0);
  // 組み直した内容は保存される（フィルムストリップに出る）。
  await expect(page.frameLocator('[data-testid="slide-frame"] iframe').first().locator(".card")).toHaveCount(3, {
    timeout: 20_000,
  });

  // 元に戻すで、1 回で元のレイアウトに戻る。
  await page.getByTestId("slide-undo").click();
  await expect(canvas.locator("ul > li")).toHaveText(["探す手間", "集計の遅れ", "属人化"]);
  await expect(canvas.locator(".card")).toHaveCount(0);

  // 項目を並べる場所の無いレイアウト（章扉）へ: 項目は消さず、箇条書きとして残す。
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-section").click();
  await expect(canvas.locator("section.layout-section h1")).toHaveText("三つの課題");
  await expect(canvas.locator("section.layout-section li")).toHaveText(["探す手間", "集計の遅れ", "属人化"]);
});
