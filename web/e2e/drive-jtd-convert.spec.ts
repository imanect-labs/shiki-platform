import fs from "node:fs";
import path from "node:path";

import { expect, test, type Page } from "@playwright/test";

import { cleanupQueue, createFolderApi, loginViaKeycloak, trashFileApi, trashFolderApi, uniqueName } from "./helpers";

/// 一太郎（.jtd）を Word に変換する e2e（トラックJTD・JTD.7）:
/// - 一太郎のファイルの行メニュー（PC のドロップダウン）にだけ「Word に変換」がある（ほかのファイルには出ない）。
/// - 押すと、同じフォルダに「元の名前.docx」ができ、元の .jtd はそのまま残る。
/// - 一太郎として読めない .jtd は、断る理由をそのまま出す。
///
/// 変換の中身（表・罫線・用紙）は jtd の忠実度テスト（fidelity_it）、見られない人を断ることは office の
/// 結合テスト jtd_convert_it が確かめる。使う文書は公開されている判定用サンプル（crates/jtd/tests/fixtures）。

const SHOTS = process.env.E2E_SHOTS_DIR;
const F1 = fs.readFileSync(path.join(__dirname, "..", "..", "crates", "jtd", "tests", "fixtures", "f1.jtd"));

const cleanup = cleanupQueue();
test.afterEach(() => cleanup.run());

type Child = { id: string; name: string };

async function children(page: Page, folderId: string): Promise<Child[]> {
  const res = await page.request.get(`/api/nodes?parent_id=${folderId}`);
  return ((await res.json()) as { items?: Child[] }).items ?? [];
}

/// `name` のファイルを `folderId` に画面から置き、id を返す。
async function upload(page: Page, folderId: string, name: string, buffer: Buffer): Promise<string> {
  await page.goto(`/drive?folder=${folderId}`);
  await page
    .locator('input[type="file"][multiple]')
    .setInputFiles({ name, mimeType: "application/octet-stream", buffer });
  await expect(page.getByText(name, { exact: true })).toBeVisible({
    timeout: 20_000,
  });
  let id = "";
  await expect
    .poll(
      async () => {
        id = (await children(page, folderId)).find((c) => c.name === name)?.id ?? "";
        return id;
      },
      { timeout: 30_000 },
    )
    .not.toBe("");
  return id;
}

test("ドライブ: 一太郎の文書を Word に変換して同じフォルダに保存する（JTD.7）", async ({ page }) => {
  test.setTimeout(180_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  const folderId = await createFolderApi(page, uniqueName("e2e-一太郎"));
  cleanup.add(() => trashFolderApi(page, folderId));

  const stem = uniqueName("計画書");
  const name = `${stem}.jtd`;
  const jtdId = await upload(page, folderId, name, F1);
  cleanup.add(() => trashFileApi(page, jtdId));
  const text = `${uniqueName("メモ")}.txt`;
  const textId = await upload(page, folderId, text, Buffer.from("メモ\n", "utf8"));
  cleanup.add(() => trashFileApi(page, textId));

  // 一太郎でないファイルのメニューには出ない。
  await page
    .getByRole("button", { name: `「${text}」の操作` })
    .first()
    .click();
  await expect(page.getByRole("menuitem", { name: "名前を変更" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Word に変換" })).toHaveCount(0);
  await page.keyboard.press("Escape");

  // 一太郎のメニューにある。押すと変換して保存し、通知と一覧に出る。
  await page
    .getByRole("button", { name: `「${name}」の操作` })
    .first()
    .click();
  const item = page.getByRole("menuitem", { name: "Word に変換" });
  await expect(item).toBeVisible();
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/drive-jtd-convert-menu.png` });
  const answered = page.waitForResponse(
    (r) => r.url().includes(`/api/files/${jtdId}/convert-to-docx`) && r.request().method() === "POST",
  );
  await item.click();
  const res = await answered;
  expect(res.status(), await res.text()).toBe(201);
  const created = (await res.json()) as Child;
  cleanup.add(() => trashFileApi(page, created.id));
  expect(created.name).toBe(`${stem}.docx`);
  await expect(page.getByText("Word に変換しました").first()).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByText(created.name, { exact: true })).toBeVisible({
    timeout: 15_000,
  });
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/drive-jtd-convert-done.png` });

  // 元の一太郎は残る（中身が変わらないことは office の結合テスト jtd_convert_it が確かめる）。
  const after = await children(page, folderId);
  expect(after.find((c) => c.name === name)?.id).toBe(jtdId);
});

test("ドライブ: 一太郎として読めない .jtd は理由を出して断る（JTD.7）", async ({ page }) => {
  test.setTimeout(120_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  const folderId = await createFolderApi(page, uniqueName("e2e-一太郎"));
  cleanup.add(() => trashFolderApi(page, folderId));
  const name = `${uniqueName("壊れた")}.jtd`;
  const id = await upload(page, folderId, name, Buffer.from("not an ichitaro document", "utf8"));
  cleanup.add(() => trashFileApi(page, id));

  await page
    .getByRole("button", { name: `「${name}」の操作` })
    .first()
    .click();
  await page.getByRole("menuitem", { name: "Word に変換" }).click();
  await expect(page.getByText("Word に変換できませんでした").first()).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(/一太郎の文書として読み取れませんでした/).first()).toBeVisible();
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/drive-jtd-convert-refused.png` });
  expect((await children(page, folderId)).map((c) => c.name)).toEqual([name]);
});
