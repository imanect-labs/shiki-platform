import { expect, test } from "@playwright/test";

/// 見本から PowerPoint を作るときの承認の画面（/reference/pptx-approval）。
/// 認証・バックエンド・LLM 不要（middleware は /reference を除外）＝ web 単体で回せる。
/// 頼んでからファイルができるまでの通しは chat-pptx-create.spec.ts（ingestion-worker が要る）。

test("枠ごとの中身を見せ、会話から写した値と出どころの無い数字を分けて知らせる", async ({ page }) => {
  await page.goto("/reference/pptx-approval");
  const full = page.getByTestId("pptx-approval-full");
  await expect(full.getByTestId("approval-headline")).toHaveText("「1月23日の催し.pptx」を PowerPoint で作成します");
  await expect(full).toContainText("見本: 催しの案内の見本.pptx の 1 ページ目");
  await expect(full.getByTestId("approval-folder")).toHaveText("保存先: マイドライブ（ルート）");
  await expect(full.getByTestId("pptx-texts")).toContainText("はじめての方も歓迎します。");
  await expect(full.getByTestId("pptx-unsourced")).toHaveText("この紙に入れる値と表に無い数字: 30");

  await expect(full.getByTestId("pptx-spoken-values")).toContainText("こもれび 2階");
  await expect(full.getByTestId("pptx-spoken-values")).not.toContainText("催しの数");
  await expect(full.getByTestId("pptx-data-values")).toContainText("1月23日");
  await expect(full.getByTestId("pptx-data-values")).toContainText("紙では「この日の催しは全部で 5 件。」");
  // 同じ値がいくつもの所に入るなら、どの文も見せる。
  await expect(full.getByTestId("pptx-data-values")).toContainText("紙では「全 5 件」");

  const table = full.getByRole("table");
  await expect(table.getByRole("columnheader")).toHaveText(["時間", "催し", "場所", "定員", "参加費"]);
  await expect(table.getByRole("row")).toHaveCount(4);
  await expect(full.getByTestId("pptx-pictures")).toContainText("作業台.png（作業台と道具）");
  await expect(full.getByTestId("approval-effects")).toContainText("見本は変わりません");

  // 印は知らせるだけで、承認は止めない。
  await full.getByRole("button", { name: "承認して続行" }).click();
  await expect(full).toContainText("承認しました");
});

test("無い項目の見出しは出さず、読めない中身は承認できない", async ({ page }) => {
  await page.goto("/reference/pptx-approval");
  const text = page.getByTestId("pptx-approval-text");
  await expect(text.getByTestId("pptx-texts")).toBeVisible();
  for (const id of ["pptx-unsourced", "pptx-spoken-values", "pptx-data-values", "pptx-table", "pptx-pictures"]) {
    await expect(text.getByTestId(id)).toHaveCount(0);
  }
  const unreadable = page.getByTestId("pptx-approval-unreadable");
  await expect(unreadable.getByRole("alert")).toContainText("作る中身を表示できません");
  await expect(unreadable.getByRole("button", { name: "承認して続行" })).toBeDisabled();
  await expect(unreadable.getByRole("button", { name: "却下" })).toBeEnabled();
  const withheld = page.getByTestId("pptx-approval-withheld");
  await expect(withheld).toContainText("中身は頼んだ人にだけ見えます");
  await expect(withheld.getByRole("button", { name: "承認して続行" })).toBeDisabled();
});

test("スマホの幅でも、横にはみ出さない（表は枠の中で横に送る）", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/reference/pptx-approval");
  await expect(page.getByTestId("pptx-approval-full").getByRole("table")).toBeVisible();
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow).toBe(0);
});
