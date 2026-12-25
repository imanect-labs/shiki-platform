import { readFileSync } from "node:fs";
import path from "node:path";

import { expect, test, type Page } from "@playwright/test";

import { cleanupQueue, createFolderApi, loginViaKeycloak, trashFileApi, trashFolderApi, uniqueName } from "./helpers";

/// 社内のテンプレート（#1482）。
/// - ドライブの Word のファイルのメニューから「テンプレートにする」で、題と説明を付けて組織のストアに出す。
/// - ストアのテンプレートの「社内」に並び、詳細から「作成」するとマイドライブに写しができて Office の画面で開く。
/// - 出した人は詳細から取り下げられ、取り下げるとストアから消える。

const cleanup = cleanupQueue();
test.afterEach(() => cleanup.run());

const DOCX = readFileSync(path.join(__dirname, "../../crates/office/templates/blank.docx"));

async function csrf(page: Page): Promise<string> {
  return (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
}

/// 題で組織のテンプレートを探す（後片付けの取り下げに使う）。
async function findTemplate(page: Page, title: string): Promise<string | null> {
  const res = await page.request.get(`/api/store/org-templates?q=${encodeURIComponent(title)}`);
  const body = (await res.json()) as { items?: { id: string; title: string }[] };
  return body.items?.find((t) => t.title === title)?.id ?? null;
}

test("ドライブの Word をテンプレートにし、ストアから作成して、取り下げる", async ({ page }) => {
  test.setTimeout(150_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  const folderId = await createFolderApi(page, uniqueName("e2e-テンプレート"));
  cleanup.add(() => trashFolderApi(page, folderId));
  const title = uniqueName("週報");
  const name = `${title}.docx`;
  cleanup.add(async () => {
    const id = await findTemplate(page, title);
    if (id) {
      await page.request.post(`/api/store/org-templates/${id}/withdraw`, {
        headers: { "x-csrf-token": await csrf(page) },
      });
    }
  });

  // ドライブに Word を置き、メニューから「テンプレートにする」。
  await page.goto(`/drive?folder=${folderId}`);
  await page.locator('input[type="file"][multiple]').setInputFiles({
    name,
    mimeType: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    buffer: DOCX,
  });
  await expect(page.getByText(name, { exact: true })).toBeVisible({ timeout: 20_000 });
  await page.getByRole("button", { name: `「${name}」の操作` }).first().click();
  await page.getByRole("menuitem", { name: "テンプレートにする" }).click();
  const dialog = page.getByTestId("publish-template-dialog");
  await expect(dialog).toBeVisible();
  // 題はファイル名から拡張子を除いたもの。
  await expect(dialog.getByRole("textbox").first()).toHaveValue(title);
  await dialog.getByRole("textbox").nth(1).fill("毎週金曜に出す週報のひな形");
  if (process.env.E2E_SHOTS_DIR) await page.screenshot({ path: `${process.env.E2E_SHOTS_DIR}/publish-template.png` });
  await dialog.getByTestId("publish-template-submit").click();
  await expect(page.getByText(`「${title}」をテンプレートにしました`, { exact: true })).toBeVisible({ timeout: 20_000 });
  await expect(dialog).toBeHidden();

  // ストアの「社内」に並ぶ。
  await page.goto("/store?kind=templates");
  await page.getByRole("radiogroup", { name: "提供元" }).getByRole("radio", { name: /^社内/ }).click();
  const tile = page.getByTestId("store-org-template-card").filter({ hasText: title });
  await expect(tile).toBeVisible({ timeout: 20_000 });
  await expect(tile).toContainText("Word · 自分");
  if (process.env.E2E_SHOTS_DIR) await page.screenshot({ path: `${process.env.E2E_SHOTS_DIR}/store-org-templates.png` });
  await tile.click();

  // 詳細から作成すると、マイドライブに写しができて Office の画面で開く。
  await expect(page.getByRole("heading", { name: title })).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText("毎週金曜に出す週報のひな形")).toBeVisible();
  await expect(page.getByText(/Word · 自分が出したもの/)).toBeVisible();
  if (process.env.E2E_SHOTS_DIR) await page.screenshot({ path: `${process.env.E2E_SHOTS_DIR}/org-template-detail.png` });
  const detailUrl = page.url();
  await page.getByTestId("org-template-create").click();
  await page.waitForURL(/\/office\/[0-9a-f-]+/, { timeout: 20_000 });
  const fileId = new URL(page.url()).pathname.split("/").pop()!;
  cleanup.add(() => trashFileApi(page, fileId));
  const meta = await page.request.get(`/api/files/${fileId}`);
  expect(meta.ok()).toBeTruthy();
  const node = (await meta.json()) as { name: string; parent_id: string | null };
  expect(node.name.startsWith(title)).toBeTruthy();
  expect(node.parent_id).toBeNull();

  // ホームの作成（ドキュメント）でも選べ、送るとテンプレートから作ったファイルを添付して頼む。
  await page.goto("/");
  await page.getByTestId("home-mode-create").click();
  await page.getByTestId("home-create-document").click();
  const homeChoice = page.getByRole("radio", { name: title, exact: true });
  await expect(homeChoice).toBeVisible({ timeout: 20_000 });
  await homeChoice.click();
  await expect(homeChoice).toHaveAttribute("aria-checked", "true");
  const input = page.getByLabel("メッセージを入力");
  await expect(input).toHaveAttribute("placeholder", `「${title}」に入れる内容を書いてください`);
  if (process.env.E2E_SHOTS_DIR) await page.screenshot({ path: `${process.env.E2E_SHOTS_DIR}/home-org-template.png` });
  const posted = page.waitForRequest((r) => r.method() === "POST" && /\/api\/threads\/[^/]+\/messages$/.test(r.url()));
  await input.fill("今週は新規 3 件を受注");
  await page.getByRole("button", { name: "送信" }).click();
  const sent = JSON.parse((await posted).postData() ?? "{}") as {
    text?: string;
    attachments?: { node_id: string; name: string }[];
  };
  expect(sent.text).toContain("テンプレートから作ったものです");
  expect(sent.attachments?.length).toBe(1);
  const attached = sent.attachments![0];
  expect(attached.name.startsWith(title)).toBeTruthy();
  cleanup.add(() => trashFileApi(page, attached.node_id));
  await page.waitForURL(/\/c\/[0-9a-f-]+/i, { timeout: 20_000 });
  const threadId = new URL(page.url()).pathname.split("/").pop()!;
  cleanup.add(async () => {
    await page.request.delete(`/api/threads/${threadId}`, { headers: { "x-csrf-token": await csrf(page) } });
  });

  // 出した人は取り下げられ、取り下げるとストアから消える。
  await page.goto(detailUrl);
  await page.getByTestId("org-template-withdraw").click();
  await page.getByRole("button", { name: "取り下げる" }).click();
  await page.waitForURL(/\/store\?kind=templates$/, { timeout: 20_000 });
  // 社内のものが 1 つも無くなると提供元の絞り込みは消える（すべての並びから消えたことを確かめる）。
  await expect(page.getByTestId("store-template-card").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("store-org-template-card").filter({ hasText: title })).toHaveCount(0);
  expect(await findTemplate(page, title)).toBeNull();
});

test("Word・Excel・PowerPoint 以外のファイルにはテンプレートにするが出ない", async ({ page }) => {
  await loginViaKeycloak(page);
  const folderId = await createFolderApi(page, uniqueName("e2e-テンプレート"));
  cleanup.add(() => trashFolderApi(page, folderId));
  const name = `${uniqueName("メモ")}.txt`;
  await page.goto(`/drive?folder=${folderId}`);
  await page
    .locator('input[type="file"][multiple]')
    .setInputFiles({ name, mimeType: "text/plain", buffer: Buffer.from("メモ\n", "utf8") });
  await expect(page.getByText(name, { exact: true })).toBeVisible({ timeout: 20_000 });
  await page.getByRole("button", { name: `「${name}」の操作` }).first().click();
  await expect(page.getByRole("menuitem", { name: "解析の結果" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "テンプレートにする" })).toHaveCount(0);
});
