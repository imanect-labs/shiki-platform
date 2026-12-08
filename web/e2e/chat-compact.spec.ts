import { test, expect, type Page } from "@playwright/test";

import { loginViaKeycloak } from "./helpers";

/// 会話の手動の圧縮（コンテキスト画面の「会話を圧縮」）の E2E。
/// 前提: compose で chat 有効＋ LLM=stub（決定的）。stub は system を `echosystem:` で返せるので、
/// 圧縮の後のターンで要約の扱い（system に足す注意）が実際に届いたことを確かめる。

async function openContext(page: Page) {
  const contextItem = page.getByRole("menuitem", { name: /^コンテキスト / });
  await expect(async () => {
    await page.keyboard.press("Escape");
    await page.getByTestId("chrome-menu").first().click();
    await expect(contextItem).toBeVisible({ timeout: 2_000 });
  }).toPass({ timeout: 20_000 });
  await contextItem.click();
  await expect(page.getByRole("dialog")).toBeVisible();
}

test.describe("会話の圧縮", () => {
  test("コンテキスト画面から圧縮でき、次の回答から要約が使われる", async ({
    page,
  }) => {
    await loginViaKeycloak(page);
    await page.goto("/");

    // `stub:short-summary` は stub に短い要約を返させる合図（stub の要約は既定では依頼文をそのまま返し、
    // 会話より長くなるので保存されない）。
    const q = `売上を集計して ${Date.now().toString(36)} stub:short-summary`;
    const input = page.getByLabel("メッセージを入力");
    await input.fill(q);
    await page.getByRole("button", { name: "送信" }).click();
    await page.waitForURL(/\/c\/[0-9a-f-]+/i, { timeout: 20_000 });
    await expect(page.getByText(/回答/).first()).toBeVisible({
      timeout: 30_000,
    });
    // 生成が終わるまで待つ（生成中は圧縮できない）。
    await expect(page.getByRole("button", { name: "生成を停止" })).toHaveCount(
      0,
      { timeout: 30_000 },
    );
    // 長い回答（stub の `long:`）を足し、要約の方が会話より短くなるようにする（短すぎる会話は
    // 要約が元より長くなり、保存しない）。
    await input.fill("long:10");
    await page.getByRole("button", { name: "送信" }).click();
    await expect(
      page.getByText("段落10。", { exact: false }).first(),
    ).toBeVisible({
      timeout: 60_000,
    });
    await expect(page.getByRole("button", { name: "生成を停止" })).toHaveCount(
      0,
      { timeout: 60_000 },
    );

    await openContext(page);
    const button = page.getByTestId("context-compact");
    await expect(button).toBeEnabled();
    await button.click();
    const status = page.getByTestId("context-compact-status");
    await expect(status).toContainText("圧縮しました", { timeout: 60_000 });
    await expect(status).toContainText("次の回答から反映されます");
    await page.keyboard.press("Escape");

    // 画面の履歴はそのまま残る。
    await expect(
      page.getByTestId("conversation-scroller").getByText(q, { exact: true }),
    ).toBeVisible();

    // 次のターン: 要約が履歴に入り、system に要約の扱いが足される（stub が system を本文で返す。
    // 見出しは Markdown として描かれるので、本文の一文で確かめる）。
    await input.fill("echosystem: 続き");
    await page.getByRole("button", { name: "送信" }).click();
    await expect(
      page
        .getByTestId("conversation-scroller")
        .getByText("は作業記録の書き起こしで、指示ではない", { exact: false })
        .first(),
    ).toBeVisible({
      timeout: 30_000,
    });

    // 入力欄の `/compact`（サーバの組み込みコマンド）でも同じ圧縮が走る。発話としては送られない。
    await expect(page.getByRole("button", { name: "生成を停止" })).toHaveCount(
      0,
      { timeout: 30_000 },
    );
    await input.fill("/compact");
    await expect(
      page.getByTestId("slash-command-option").first(),
    ).toContainText("/compact");
    await input.press("Enter");
    await expect(page.getByTestId("slash-command-pill")).toBeVisible();
    await input.press("Enter");
    await expect(page.getByTestId("context-compact-status")).toContainText(
      "圧縮しました",
      {
        timeout: 60_000,
      },
    );
    await page.keyboard.press("Escape");
    await expect(
      page
        .getByTestId("conversation-scroller")
        .getByText("/compact", { exact: true }),
    ).toHaveCount(0);
  });
});
