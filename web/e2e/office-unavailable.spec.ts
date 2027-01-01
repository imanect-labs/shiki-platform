import { expect, test, type Page } from "@playwright/test";

import { loginViaKeycloak } from "./helpers";

/// Office 編集の画面を開けないとき（機能が無効・Collabora の停止）でも、読めるファイルは受け取れること。
/// 会話のカード（pptx.create など）の「開く」はこの画面に来るので、ここに導線が無いと成果物を取り出せない。
///
/// Collabora 無しの標準 CI で回すため、編集セッションとファイルの API を差し替える。
const FILE_ID = "00000000-0000-0000-0000-00000000f11e";

async function open(page: Page, sessionStatus: number, readable: boolean) {
  await loginViaKeycloak(page);
  await page.route("**/office/sessions", (route) => route.fulfill({ status: sessionStatus }));
  await page.route(`**/files/${FILE_ID}`, (route) =>
    readable
      ? route.fulfill({ json: { id: FILE_ID, name: "催しの案内.pptx", kind: "file", version: 1 } })
      : route.fulfill({ status: 404 }),
  );
  await page.goto(`/office/${FILE_ID}`);
}

for (const [status, title] of [
  [404, "この文書は開けません"],
  [503, "Office 編集サービスに接続できません"],
] as const) {
  test(`編集画面を開けなくても、読めるファイルはダウンロードできる（${status}）`, async ({ page }) => {
    await open(page, status, true);
    await expect(page.getByText(title)).toBeVisible({ timeout: 30_000 });
    const asked = page.waitForRequest(`**/files/${FILE_ID}/download-url`);
    await page.route(`**/files/${FILE_ID}/download-url`, (route) => route.fulfill({ status: 500 }));
    await page.getByRole("button", { name: "ダウンロード" }).click();
    await asked;
    // 取れなかったときも、黙らずに知らせる。
    await expect(page.getByText("ダウンロードできませんでした。").first()).toBeVisible();
  });
}

test("読めないファイルには、ダウンロードの導線を出さない", async ({ page }) => {
  // ボタンを出すかはファイルの応答で後から決まるので、その応答が届いてから数える。
  const answered = page.waitForResponse(`**/files/${FILE_ID}`);
  await open(page, 404, false);
  expect((await answered).status()).toBe(404);
  await expect(page.getByText("この文書は開けません")).toBeVisible({ timeout: 30_000 });
  await expect(page.getByRole("button", { name: "ダウンロード" })).toHaveCount(0);
});
