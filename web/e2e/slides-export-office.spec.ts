import { expect, type Page, test } from "@playwright/test";

import { cleanupQueue, loginViaKeycloak, trackCreatedResources, uniqueName } from "./helpers";

// 画面から作ったもの（スライド・書き出した pptx）は、テストの後に片付ける（BUG-126）。
const cleanup = cleanupQueue();
test.beforeEach(({ page }) => trackCreatedResources(page, cleanup));
test.afterEach(() => cleanup.run());

/// issue #2037: スライドの pptx 書き出しから「保存して Office で開く」までが一続きで動く。
/// - 書き出した pptx はスライドと同じフォルダに保存される（ドライブの最上位に散らばらない）
/// - 保存した pptx の Office 編集画面（/office/{id}）へ移る
///
/// Collabora が無い構成でも /office/{id} へは移り、画面が理由を案内する（その表示は office.spec 側）。
/// エディタバンドル（/builtin）未配備の環境ではスキップ（slides-export.spec と同じ）。

const BUILTIN_URL = process.env.E2E_B1_ORIGIN
  ? `${process.env.E2E_B1_ORIGIN}/builtin/slide-editor`
  : "http://localhost:8091/builtin/slide-editor";

test.beforeAll(async () => {
  const res = await fetch(BUILTIN_URL).catch(() => null);
  test.skip(!res?.ok, `エディタバンドル未配備のためスキップ（${BUILTIN_URL}）`);
});

async function csrf(page: Page): Promise<string> {
  return (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
}

test("書き出した pptx をスライドと同じフォルダに保存して Office で開く", async ({ page }) => {
  await loginViaKeycloak(page);
  const res = await page.request.post("/api/folders", {
    headers: { "X-CSRF-Token": await csrf(page) },
    data: { name: uniqueName("書き出し先"), parent_id: null },
  });
  expect(res.status(), await res.text()).toBeLessThan(300);
  const folderId = ((await res.json()) as { id: string }).id;
  cleanup.add(async () =>
    page.request.delete(`/api/folders/${folderId}`, { headers: { "X-CSRF-Token": await csrf(page) } }),
  );

  // フォルダの中でスライドを作る。
  await page.goto(`/drive?folder=${folderId}`);
  await page.getByRole("button", { name: "新規作成" }).click();
  await page.getByTestId("new-slide").click();
  // 移った先は重い編集画面で、手元の next dev は初めての組み立てに 20 秒近くかかる。
  await page.waitForURL(/\/slides\//, { timeout: 60_000 });
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 20_000 });

  await page.getByTestId("slide-export").click();
  await page.getByTestId("slide-export-pptx").click();
  await expect(page.getByTestId("slide-export-report")).toBeVisible({ timeout: 60_000 });
  // 書き出しが終わったら、主の操作（保存して開く）にフォーカスがある。
  await expect(page.getByTestId("slide-export-open-office")).toBeFocused();
  await page.getByTestId("slide-export-open-office").click();

  await page.waitForURL(/\/office\/[0-9a-f-]{36}/i, { timeout: 30_000 });
  const nodeId = page.url().match(/\/office\/([0-9a-f-]{36})/i)?.[1] ?? "";
  const node = await page.evaluate(async (id) => {
    const r = await fetch(`/api/files/${id}`, { credentials: "include" });
    if (!r.ok) throw new Error(`get_file: ${r.status}`);
    return (await r.json()) as { name: string; content_type: string | null; parent_id: string | null };
  }, nodeId);
  expect(node.name).toMatch(/\.pptx$/);
  expect(node.content_type ?? "").toContain("presentationml.presentation");
  expect(node.parent_id).toBe(folderId);
});
