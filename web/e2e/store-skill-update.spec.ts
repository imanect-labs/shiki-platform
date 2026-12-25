import { expect, test } from "@playwright/test";

import { loginViaKeycloak } from "./helpers";

/// ストアのスキル: 追加した版より新しい版が組織にあれば「v1 → v2」と「更新」を出し、更新すると追加済みに戻る（#1482）。
///
/// 社内スキルを 2 版公開して古い方を入れる準備は CI の前提にできないので、レジストリと追加済みの一覧の応答を差し替え、
/// 更新（最新版での追加し直し）の要求の中身を確かめる。

const NAME = "e2e-expense-guide";

test("ストアのスキル: 新しい版があれば更新できる", async ({ page }) => {
  await loginViaKeycloak(page);
  let installed = "1.0.0";
  let posted: { name?: string; version?: string } | null = null;
  await page.route(/\/api\/skills\/registry$/, (route) =>
    route.request().method() === "GET"
      ? route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            entries: [
              { name: NAME, version: "1.0.0", artifact_id: "a1", trust_tier: "internal", yanked: false, created_at: "2026-11-01T00:00:00Z" },
              { name: NAME, version: "1.1.0", artifact_id: "a1", trust_tier: "internal", yanked: false, created_at: "2026-12-01T00:00:00Z" },
            ],
          }),
        })
      : route.fallback(),
  );
  await page.route(/\/api\/skills\/installations$/, async (route) => {
    if (route.request().method() === "POST") {
      posted = JSON.parse(route.request().postData() ?? "{}");
      installed = posted?.version ?? installed;
      return route.fulfill({ status: 201, contentType: "application/json", body: "{}" });
    }
    return route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        installations: [
          { name: NAME, registry_version: installed, skill_id: "a1", skill_version: 1, trust_tier: "internal" },
        ],
      }),
    });
  });

  await page.goto("/store?kind=skills");
  const row = page.getByRole("listitem").filter({ hasText: NAME });
  await expect(row.getByTestId("store-skill-updatable")).toHaveText("v1.0.0 → v1.1.0", { timeout: 20_000 });
  if (process.env.E2E_SHOTS_DIR) await row.screenshot({ path: `${process.env.E2E_SHOTS_DIR}/store-skill-update.png` });
  await row.getByTestId("store-skill-update").click();
  await expect(page.getByText(`「${NAME}」を v1.1.0 に更新しました`, { exact: true })).toBeVisible();
  expect(posted).toEqual({ name: NAME, version: "1.1.0" });
  await expect(row.getByTestId("store-skill-installed")).toBeVisible();
  await expect(row.getByTestId("store-skill-update")).toHaveCount(0);

  // 詳細ページでも同じ（読み直すと最新版で追加済み）。
  await page.goto(`/store/skills/${NAME}`);
  await expect(page.getByTestId("store-skill-installed")).toBeVisible({ timeout: 20_000 });
});
