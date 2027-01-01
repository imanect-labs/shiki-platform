import { expect, test } from "@playwright/test";
import PptxGenJS from "pptxgenjs";

import {
  cleanupQueue,
  createFolderApi,
  loginViaKeycloak,
  trackCreatedResources,
  trashFolderApi,
  uniqueName,
} from "./helpers";

// 画面から作ったもの（取り込んだスライド・画像フォルダ）は、テストの後に片付ける（BUG-126）。
const cleanup = cleanupQueue();
test.beforeEach(({ page }) => trackCreatedResources(page, cleanup));
test.afterEach(() => cleanup.run());

/// issue #2038: ドライブの pptx を「スライドに取り込む」で自前スライド（.slide）にする。
/// - 文字・図形・表・画像は元の位置と大きさのまま（絶対配置）
/// - 画像は「<名前> の画像」フォルダに置かれ、スライドではドライブの画像として表示される
/// - 取り込めないもの（グラフ）は点線の枠で場所が残り、通知で伝える
///
/// 変換は ingestion-worker（/import/pptx）が行う。worker の無い環境（CI の E2E は RAG を立てない）と
/// エディタバンドル（/builtin）の無い環境ではスキップする。worker を通さない経路は API の結合テストが見る。

const WORKER_URL = process.env.E2E_WORKER_URL ?? "http://localhost:8000";
const BUILTIN_URL = process.env.E2E_B1_ORIGIN
  ? `${process.env.E2E_B1_ORIGIN}/builtin/slide-editor`
  : "http://localhost:8091/builtin/slide-editor";

// 1×1 の青い PNG。
const PNG =
  "image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

test.beforeAll(async () => {
  const worker = await fetch(`${WORKER_URL}/healthz`).catch(() => null);
  test.skip(!worker?.ok, `ingestion-worker に届かないためスキップ（${WORKER_URL}）`);
  const builtin = await fetch(BUILTIN_URL).catch(() => null);
  test.skip(!builtin?.ok, `エディタバンドル未配備のためスキップ（${BUILTIN_URL}）`);
});

async function samplePptx(): Promise<Buffer> {
  const pptx = new PptxGenJS();
  pptx.layout = "LAYOUT_WIDE"; // 13.33 × 7.5 インチ（1 インチ = 96px）
  const s1 = pptx.addSlide();
  s1.background = { color: "F4F1EA" };
  s1.addText("四半期の振り返り", { x: 1, y: 1, w: 8, h: 1.2, fontSize: 40, bold: true, color: "1F3864" });
  s1.addShape(pptx.ShapeType.roundRect, { x: 1, y: 2.6, w: 3, h: 1.4, fill: { color: "2E75B6" }, rectRadius: 0.2 });
  s1.addText("売上 120%", { x: 1, y: 2.6, w: 3, h: 1.4, fontSize: 24, color: "FFFFFF", align: "center" });
  s1.addImage({ data: PNG, x: 9, y: 1, w: 3, h: 2 });
  s1.addTable(
    [
      [{ text: "項目" }, { text: "実績" }],
      [{ text: "新規" }, { text: "30 社" }],
    ],
    { x: 5, y: 4.5, w: 6, colW: [3, 3], fontSize: 16, border: { type: "solid", color: "999999", pt: 1 } },
  );
  s1.addNotes("ここで数字を強調する");
  const s2 = pptx.addSlide();
  s2.addText("内訳", { x: 1, y: 0.5, w: 6, h: 1, fontSize: 32 });
  s2.addChart(pptx.ChartType.bar, [{ name: "売上", labels: ["A", "B"], values: [1, 2] }], { x: 1, y: 2, w: 6, h: 4 });
  return (await pptx.write({ outputType: "nodebuffer" })) as Buffer;
}

test("ドライブの pptx をスライドに取り込み、元の位置のまま開く", async ({ page }) => {
  await loginViaKeycloak(page);
  const folderId = await createFolderApi(page, uniqueName("取り込み"));
  // フォルダを中身ごと片付ける（pptx・スライド・画像フォルダはこの中に置かれる）。
  cleanup.add(() => trashFolderApi(page, folderId));

  await page.goto(`/drive?folder=${folderId}`);
  const pptxName = `${uniqueName("提案")}.pptx`;
  await page.locator('input[type="file"][multiple]').setInputFiles({
    name: pptxName,
    mimeType: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    buffer: await samplePptx(),
  });
  const row = page.getByText(pptxName, { exact: true });
  await expect(row).toBeVisible({ timeout: 20_000 });

  await page.getByRole("button", { name: `「${pptxName}」の操作` }).click();
  await page.getByRole("menuitem", { name: "スライドに取り込む" }).click();
  // 移った先は重い編集画面で、手元の next dev は初めての組み立てに 20 秒近くかかる。
  await page.waitForURL(/\/slides\/[0-9a-f-]{36}/i, { timeout: 60_000 });
  // 取り込めなかったグラフは通知で伝える。
  await expect(page.getByText("そのままは取り込めなかったもの: グラフ（2 枚目）", { exact: true })).toBeVisible();

  const slideId = page.url().match(/\/slides\/([0-9a-f-]{36})/i)?.[1] ?? "";
  const doc = await page.evaluate(async (id) => {
    const node = await (await fetch(`/api/files/${id}`, { credentials: "include" })).json();
    return node as { name: string; parent_id: string | null };
  }, slideId);
  expect(doc.name).toBe(pptxName.replace(/\.pptx$/, ".slide"));
  expect(doc.parent_id).toBe(folderId);

  // スライドの画面: 元の位置のまま描かれ、画像はドライブの画像として読み込まれる。
  const frame = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(frame.getByText("四半期の振り返り")).toBeVisible({ timeout: 30_000 });
  await expect(frame.getByText("売上 120%")).toBeVisible();
  await expect(frame.getByText("30 社")).toBeVisible();
  // 図形・文字は元の位置（1 インチ = 96px）。見出しは左 96px・上 96px に置かれる。
  const heading = frame.locator("div", { has: frame.getByText("四半期の振り返り", { exact: true }) }).last();
  expect(await heading.evaluate((el) => (el as HTMLElement).closest("[style*='left:96px']") !== null)).toBe(true);
  const img = frame.locator("img[data-shiki-node]").first();
  await expect(img).toBeVisible();
  await expect.poll(() => img.evaluate((el) => (el as HTMLImageElement).naturalWidth)).toBeGreaterThan(0);

  // 画像は「<名前> の画像」フォルダに置かれる。
  const children = await page.evaluate(async (parent) => {
    const res = await fetch(`/api/nodes?parent_id=${parent}`, { credentials: "include" });
    return ((await res.json()) as { items: { name: string; kind: string }[] }).items;
  }, folderId);
  const stem = pptxName.replace(/\.pptx$/, "");
  expect(children.map((c) => c.name)).toEqual(expect.arrayContaining([pptxName, `${stem}.slide`, `${stem} の画像`]));
});
