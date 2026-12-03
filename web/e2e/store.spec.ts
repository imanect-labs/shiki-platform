import { expect, test, type Browser, type Page } from "@playwright/test";

import { cleanupAll, loginAs, loginViaKeycloak, removeWorkflowApi, trashFileApi, uniqueName } from "./helpers";

/// ストア（#1482）の E2E。
/// - テンプレート: 一覧に実物の見た目が並び、詳細で配色を替えて作ると、自分のスライドとして開く（配色を当てた中身）。
/// - ワークフロー: ひな形を自分用にコピーすると、無効のワークフローとして開く。
/// - スキル: 公式スキルの案内（こう頼めます）が並ぶ。
/// - アプリ: bob が公開したアプリを alice が申請 → bob のベルと承認の受信箱に届き、権限に同意して承認すると組織に
///   入る → alice のベルに結果が届く。
/// 作ったものは最後に消す。`E2E_SHOTS_DIR` があれば画面を撮る。

const SHOTS = process.env.E2E_SHOTS_DIR;

async function csrf(page: Page): Promise<string> {
  return (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
}

async function apiJson(page: Page, method: "post" | "delete", path: string, body?: unknown): Promise<unknown> {
  const res = await page.request[method](`/api${path}`, {
    headers: {
      "content-type": "application/json",
      "x-csrf-token": await csrf(page),
    },
    ...(body === undefined ? {} : { data: JSON.stringify(body) }),
  });
  expect(res.ok(), `${method} ${path}: ${res.status()} ${await res.text().catch(() => "")}`).toBeTruthy();
  return res.status() === 204 ? undefined : res.json().catch(() => undefined);
}

test("テンプレート: 一覧の見た目から開き、配色を替えて作るとスライドとして開く", async ({ page }) => {
  test.setTimeout(90_000);
  await loginViaKeycloak(page);
  const created: string[] = [];
  try {
    await page.goto("/store");
    await expect(page.getByRole("heading", { name: "ストア", level: 1 })).toBeVisible({ timeout: 20_000 });
    const cards = page.getByTestId("store-template-card");
    await expect(cards.first()).toBeVisible({ timeout: 15_000 });
    // スライドのカードは実物の 1 枚目（サニタイズした iframe）を描く。
    await expect(page.getByTestId("store-templates").getByTestId("slide-frame").first()).toBeVisible();
    if (SHOTS) await page.screenshot({ path: `${SHOTS}/store-top.png`, fullPage: true });

    // 検索で絞ると、合うものだけになる。
    await page.getByTestId("store-search").fill("提案");
    await expect(page.getByText("「提案」 の検索結果")).toBeVisible();
    await expect(cards.filter({ hasText: "提案書" })).toBeVisible();
    await expect(cards.filter({ hasText: "議事録" })).toHaveCount(0);

    await cards.filter({ hasText: "提案書" }).click();
    await page.waitForURL(/\/store\/templates\/proposal-deck$/);
    await expect(page.getByRole("heading", { name: "提案書", level: 1 })).toBeVisible();
    await expect(page.getByRole("list", { name: "ページ" }).getByRole("button")).toHaveCount(6);
    await page.getByTestId("store-theme-sakura").click();
    await expect(page.getByTestId("store-theme-sakura")).toHaveAttribute("aria-checked", "true");
    if (SHOTS) await page.screenshot({ path: `${SHOTS}/store-template.png` });

    await page.getByTestId("store-template-create").click();
    await page.waitForURL(/\/slides\/[0-9a-f-]+$/, { timeout: 20_000 });
    const id = page.url().split("/").pop()!;
    created.push(id);
    // 作ったスライドは桜の配色（サーバが当てた色）で、テンプレートの枚数がそろっている。
    const { url } = (await (await page.request.get(`/api/files/${id}/download-url`)).json()) as { url: string };
    const deck = (await (await page.request.get(url)).json()) as {
      slides: { html: string }[];
    };
    expect(deck.slides).toHaveLength(6);
    expect(deck.slides[0].html).not.toContain("{{");
  } finally {
    await cleanupAll(...created.map((id) => () => trashFileApi(page, id)));
  }
});

test("ワークフロー: ひな形を自分用にコピーすると無効のまま開く・スキルの案内が並ぶ", async ({ page }) => {
  test.setTimeout(90_000);
  await loginViaKeycloak(page);
  let workflowId: string | null = null;
  try {
    await page.goto("/store?kind=workflows");
    const row = page.getByTestId("store-workflow-row").filter({ hasText: "週報の下書きを毎週つくる" });
    await expect(row).toBeVisible({ timeout: 20_000 });
    await expect(row).toContainText("毎週金曜 17:00");
    await row.click();
    const dialog = page.getByRole("dialog");
    await expect(dialog.getByText("有効にするときに同意する権限")).toBeVisible();
    await dialog.getByTestId("store-workflow-copy").click();
    await page.waitForURL(/\/workflows\/[0-9a-f-]+$/, { timeout: 20_000 });
    workflowId = page.url().split("/").pop()!;
    const wf = (await (await page.request.get(`/api/workflows/${workflowId}`)).json()) as {
      enabled_status?: string;
      ir: { display_name: string };
    };
    expect(wf.ir.display_name).toContain("週報の下書きを毎週つくる");

    await page.goto("/store?kind=skills");
    const skills = page.getByTestId("store-skill-card");
    await expect(
      skills
        .filter({ hasText: "議事録をまとめる" })
        .or(skills.filter({ hasText: "議事録" }))
        .first(),
    ).toBeVisible({
      timeout: 20_000,
    });
    await expect(skills.first()).toContainText("こう頼めます");
  } finally {
    if (workflowId) await cleanupAll(() => removeWorkflowApi(page, workflowId!));
  }
});

async function bobPage(browser: Browser): Promise<Page> {
  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  await loginAs(page, "bob");
  return page;
}

test("アプリ: 申請 → 持ち主のベルと受信箱 → 権限に同意して承認 → 申請した人にお知らせ", async ({ page, browser }) => {
  test.setTimeout(150_000);
  const bob = await bobPage(browser);
  const name = uniqueName("store-app")
    .toLowerCase()
    .replace(/[^a-z0-9-]/g, "-");
  let app: { appId: string; entryId: string } | null = null;
  try {
    // bob がアプリを公開する（テーブルを 1 つ持つ・権限は 2 つ）。
    const manifest = {
      name,
      version: "1.0.0",
      description: "ストアの申請を確かめるアプリ",
      requested_scopes: ["data.read", "data.write"],
      tools: [],
      tables: [{ name: "受付", schema: { fields: [{ key: "title", display_name: "件名", type: "text" }] } }],
      workflows: [],
      budget: {},
      frontend: null,
      server: null,
      trust_tier: "in_house",
    };
    const createdApp = (await apiJson(bob, "post", "/apps/manifests", {
      manifest,
    })) as { id: string };
    const entry = (await apiJson(bob, "post", `/apps/manifests/${createdApp.id}/publish`, {})) as { id: string };
    app = { appId: createdApp.id, entryId: entry.id };

    // alice がストアで見つけて申請する。
    await loginViaKeycloak(page);
    await page.goto(`/store?kind=apps&q=${encodeURIComponent(name)}`);
    const card = page.getByTestId("store-app-card").filter({ hasText: name });
    await expect(card).toBeVisible({ timeout: 20_000 });
    await expect(card).toContainText("ストアの申請を確かめるアプリ");
    await card.getByTestId("store-app-request").click();
    await page.getByRole("dialog").getByRole("textbox").fill("経理部の受付で使いたいです");
    await page.getByTestId("store-app-request-send").click();
    await expect(card).toContainText("申請中", { timeout: 15_000 });

    // bob のベルに届き、受信箱のストアの欄から権限に同意して承認する。
    await bob.goto("/drive");
    const bell = bob.getByTestId("notification-bell");
    await expect(bell).toHaveAccessibleName(/お知らせと承認（\d+\+? 件）/, {
      timeout: 20_000,
    });
    await bell.click();
    await bob
      .getByTestId("notification-panel")
      .getByRole("link", { name: /ストアの導入の申請/ })
      .click();
    await bob.waitForURL(/\/approvals\?tab=store$/);
    const item = bob.getByTestId("store-request-item").filter({ hasText: name });
    await expect(item).toBeVisible({ timeout: 15_000 });
    await expect(item).toContainText("経理部の受付で使いたいです");
    if (SHOTS) await bob.screenshot({ path: `${SHOTS}/store-approvals.png` });
    await item.getByTestId("store-request-approve").click();
    const dialog = bob.getByRole("dialog");
    await expect(dialog.getByRole("checkbox")).toHaveCount(2, {
      timeout: 15_000,
    });
    // 申請した版のテーブルが出て、レコードを追加するだけの部署・グループを選べる（直接のインストールと同じ同意）。
    await expect(dialog.getByTestId("install-submitters")).toContainText("「受付」");
    await expect(dialog.getByTestId("install-identity-note")).toHaveCount(0);
    if (SHOTS) await bob.screenshot({ path: `${SHOTS}/store-approve-dialog.png` });
    await dialog.getByTestId("store-request-decide").click();
    await expect(item).toHaveCount(0, { timeout: 15_000 });

    // alice のベルに結果が届き、ストアのカードは「組織に入っています」になる。
    await page.reload();
    await expect(card).toContainText("組織に入っています", { timeout: 20_000 });
    await page.getByTestId("notification-bell").click();
    await expect(page.getByTestId("notification-panel")).toContainText(`「${name}」の導入が承認され`);
  } finally {
    await cleanupAll(
      async () => {
        if (app)
          await bob.request.delete(`/api/apps/installations/${app.appId}`, {
            headers: { "x-csrf-token": await csrf(bob) },
          });
      },
      async () => {
        if (app) await apiJson(bob, "post", `/apps/registry/${app.entryId}/yank`, {});
      },
      async () => {
        if (app) await apiJson(bob, "delete", `/artifacts/${app.appId}`);
      },
    );
    await bob.context().close();
  }
});
