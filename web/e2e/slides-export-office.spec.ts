import { expect, test } from "@playwright/test";

import {
  cleanupQueue,
  createFolderApi,
  loginViaKeycloak,
  trackCreatedResources,
  trashFileApi,
  trashFolderApi,
  uniqueName,
} from "./helpers";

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

test("書き出した pptx をスライドと同じフォルダに保存して Office で開く", async ({ page }) => {
  await loginViaKeycloak(page);
  const folderId = await createFolderApi(page, uniqueName("書き出し先"));
  // フォルダを中身ごと片付ける（スライドも書き出した pptx もこの中に置かれる）。
  cleanup.add(() => trashFolderApi(page, folderId));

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

/// スライドのフォルダへ置けない（閲覧だけで共有されたスライド・ゴミ箱に入ったフォルダ）ときは、止めずに
/// ドライブの最上位へ置き直して開く（変更前は常に最上位へ置けていたので、そこへ戻す）。
/// 閲覧だけの共有を組み立てる代わりに、フォルダへの保存の要求だけを 403 にする。
test("スライドのフォルダへ置けないときは最上位へ置いて開く", async ({ page }) => {
  await loginViaKeycloak(page);
  const folderId = await createFolderApi(page, uniqueName("書き出し先"));
  cleanup.add(() => trashFolderApi(page, folderId));

  await page.goto(`/drive?folder=${folderId}`);
  await page.getByRole("button", { name: "新規作成" }).click();
  await page.getByTestId("new-slide").click();
  await page.waitForURL(/\/slides\//, { timeout: 60_000 });
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 20_000 });

  let denied = 0;
  await page.route("**/api/files", async (route) => {
    const body = route.request().postDataJSON() as { parent_id?: string | null } | null;
    if (route.request().method() === "POST" && body?.parent_id === folderId) {
      denied += 1;
      await route.fulfill({ status: 403, contentType: "application/json", body: '{"error":"forbidden"}' });
      return;
    }
    await route.fallback();
  });

  await page.getByTestId("slide-export").click();
  await page.getByTestId("slide-export-pptx").click();
  await expect(page.getByTestId("slide-export-report")).toBeVisible({ timeout: 60_000 });
  await page.getByTestId("slide-export-open-office").click();

  await page.waitForURL(/\/office\/[0-9a-f-]{36}/i, { timeout: 30_000 });
  const nodeId = page.url().match(/\/office\/([0-9a-f-]{36})/i)?.[1] ?? "";
  // 最上位に置かれたので、フォルダの片付けでは消えない。
  cleanup.add(() => trashFileApi(page, nodeId));
  expect(denied).toBe(1);
  const node = await page.evaluate(async (id) => {
    const r = await fetch(`/api/files/${id}`, { credentials: "include" });
    if (!r.ok) throw new Error(`get_file: ${r.status}`);
    return (await r.json()) as { name: string; parent_id: string | null };
  }, nodeId);
  expect(node.name).toMatch(/\.pptx$/);
  expect(node.parent_id).toBeNull();
});

/// 置き場所を調べているあいだに別タブでログアウトされたら、保存しない（押した時点の人のドライブにしか
/// 上げない）。置き場所の問い合わせ（スライドのノードの取得）を止めておき、その間にログアウトを流す。
test("保存先を調べている間に別タブでログアウトしたら保存しない", async ({ page }) => {
  await loginViaKeycloak(page);
  const folderId = await createFolderApi(page, uniqueName("書き出し先"));
  cleanup.add(() => trashFolderApi(page, folderId));

  await page.goto(`/drive?folder=${folderId}`);
  await page.getByRole("button", { name: "新規作成" }).click();
  await page.getByTestId("new-slide").click();
  await page.waitForURL(/\/slides\//, { timeout: 60_000 });
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 20_000 });
  const slideId = page.url().match(/\/slides\/([0-9a-f-]{36})/i)?.[1] ?? "";

  await page.getByTestId("slide-export").click();
  await page.getByTestId("slide-export-pptx").click();
  await expect(page.getByTestId("slide-export-report")).toBeVisible({ timeout: 60_000 });

  let release!: () => void;
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  let asked!: () => void;
  const lookedUp = new Promise<void>((resolve) => {
    asked = resolve;
  });
  await page.route(`**/api/files/${slideId}`, async (route) => {
    if (route.request().method() !== "GET") return route.fallback();
    asked();
    await held;
    await route.fallback();
  });
  let uploads = 0;
  page.on("request", (r) => {
    if (r.method() === "POST" && new URL(r.url()).pathname === "/api/files") uploads += 1;
  });

  await page.getByTestId("slide-export-open-office").click();
  await lookedUp;
  const other = await page.context().newPage();
  await other.goto(new URL("/icon.svg", page.url()).toString());
  await other.evaluate(() => localStorage.setItem("shiki:logout-signal", String(Date.now())));
  await other.close();
  release();

  await page.waitForTimeout(1_500);
  expect(uploads).toBe(0);
  expect(page.url()).not.toMatch(/\/office\//);
});
