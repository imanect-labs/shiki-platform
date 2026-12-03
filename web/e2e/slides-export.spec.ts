import { expect, type Page, test } from "@playwright/test";
import JSZip from "jszip";

import { cleanupQueue, loginViaKeycloak, trackCreatedResources } from "./helpers";

// 画面から作ったもの（ドライブのトップのノート・スライド・文書・CSV・アップロードしたファイルなど）を、テストの後に
// 片付ける（BUG-126）。
const cleanup = cleanupQueue();
test.beforeEach(({ page }) => trackCreatedResources(page, cleanup));
test.afterEach(() => cleanup.run());

/// pptx エクスポート（Task 11.4）: 生成された .pptx が本物の OOXML で、
/// スライドのテキストが**編集可能なネイティブ要素**として含まれることを検証する（PIT-42）。
/// エディタバンドル（/builtin）未配備の環境ではスキップ。

const BUILTIN_URL = process.env.E2E_B1_ORIGIN
  ? `${process.env.E2E_B1_ORIGIN}/builtin/slide-editor`
  : "http://localhost:8091/builtin/slide-editor";

test.beforeAll(async () => {
  const res = await fetch(BUILTIN_URL).catch(() => null);
  test.skip(!res?.ok, `エディタバンドル未配備のためスキップ（${BUILTIN_URL}）`);
});

/// エクスポートしてダウンロードした pptx の 1 枚目のスライド XML。
async function exportSlide1Xml(page: Page): Promise<string> {
  await page.getByTestId("slide-export").click();
  await expect(page.getByTestId("slide-export-report")).toBeVisible({ timeout: 60_000 });
  const downloadPromise = page.waitForEvent("download");
  await page.getByTestId("slide-export-download").click();
  const download = await downloadPromise;
  const stream = await download.createReadStream();
  const chunks: Buffer[] = [];
  for await (const chunk of stream) chunks.push(chunk as Buffer);
  const zip = await JSZip.loadAsync(Buffer.concat(chunks));
  return zip.file("ppt/slides/slide1.xml")!.async("string");
}

test("インラインブロックに続く地の文・項目内の改行も pptx に残る", async ({ page }) => {
  await loginViaKeycloak(page);
  await page.goto("/drive");
  // 画面の操作では作りにくい混在した段落（AI 生成が出す形）を API で用意する。
  const id = await page.evaluate(async () => {
    const html =
      '<section class="layout-content"><h2>混在した段落</h2>' +
      '<p><span class="tag">新規</span> 2027年に開始</p>' +
      "<ul><li>一行目<br>二行目</li><li>次の項目</li></ul></section>";
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name: `pptx-inline-${Date.now()}`,
        content: { version: 1, slides: [{ id: crypto.randomUUID(), html }] },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  });
  await page.goto(`/slides/${id}`);
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 60_000 });

  const xml = await exportSlide1Xml(page);
  // タグ（インラインブロック）は独立した図形・テキストになり、続く地の文も落ちない。
  expect(xml).toContain("新規");
  expect(xml).toContain("2027年に開始");
  // li の中の <br> は段落を分けず同じ項目内の改行（a:br）になる。
  expect(xml).toMatch(/一行目<\/a:t><\/a:r><a:br\/><a:r>.*?二行目/s);
  // 段落の設定（pPr）は段落の先頭にだけある（途中にあると記号・字下げが消えるビューアがある）。
  expect(xml.split("<a:pPr").length).toBe(xml.split("<a:p><a:pPr").length);
  expect(xml).toContain("次の項目");
});

test("SVG は要素単位で画像化され、整形済みテキストは改行と字下げを保つ", async ({ page }) => {
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async () => {
    const html =
      '<section class="layout-content"><h2>図とコード</h2>' +
      '<div><svg width="120" height="80" viewBox="0 0 120 80"><rect width="120" height="80" fill="#2563eb"></rect></svg>' +
      "<p>図の説明</p></div>" +
      "<pre><code>fn main() {\n    println!(\"hi\");\n}</code></pre></section>";
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name: `pptx-svg-pre-${Date.now()}`,
        content: { version: 1, slides: [{ id: crypto.randomUUID(), html }] },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  });
  await page.goto(`/slides/${id}`);
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 60_000 });

  const xml = await exportSlide1Xml(page);
  // SVG は画像（p:pic）として残り、隣の地の文もテキストのまま。
  expect(xml).toContain("<p:pic>");
  expect(xml).toContain("図の説明");
  // 整形済みテキストは行内改行で分かれ、行頭の字下げ（空白 4 つ）も残る。
  expect(xml).toMatch(/fn main\(\) \{<\/a:t><\/a:r><a:br\/><a:r>.*?<a:t>    println!/s);
  // コードは等幅の書体で出す。
  expect(xml).toMatch(/typeface="Consolas"[^]*?fn main/);
});

test("エクスポートした pptx にネイティブテキストが入る", async ({ page }) => {
  await loginViaKeycloak(page);
  await page.goto("/drive");
  await page.getByRole("button", { name: "新規作成" }).click();
  await page.getByTestId("new-slide").click();
  // 移った先は重い編集画面で、手元の next dev は初めての組み立てに 20 秒近くかかる（CI の本番ビルドでは組み立て済み）。
  await page.waitForURL(/\/slides\//, { timeout: 60_000 });
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 20_000 });

  // エクスポート実行 → レポート表示 → ダウンロード。
  await page.getByTestId("slide-export").click();
  await expect(page.getByTestId("slide-export-report")).toBeVisible({ timeout: 60_000 });
  // 既定スライド（タイトル 1 枚）は全要素ネイティブ変換＝ラスタライズ 0。
  await expect(page.getByTestId("slide-export-report")).toContainText(
    "すべての要素が編集可能な形式で変換されました",
  );

  const downloadPromise = page.waitForEvent("download");
  await page.getByTestId("slide-export-download").click();
  const download = await downloadPromise;
  expect(download.suggestedFilename()).toMatch(/\.pptx$/);

  // 中身を検証: OOXML の必須エントリと、スライド XML にテキストが乗っていること。
  const stream = await download.createReadStream();
  const chunks: Buffer[] = [];
  for await (const chunk of stream) chunks.push(chunk as Buffer);
  const zip = await JSZip.loadAsync(Buffer.concat(chunks));
  expect(zip.file("ppt/presentation.xml")).toBeTruthy();
  const slide1 = zip.file("ppt/slides/slide1.xml");
  expect(slide1).toBeTruthy();
  const xml = await slide1!.async("string");
  // 新規スライドの初期タイトル「無題のスライド」が <a:t> ラン（編集可能テキスト）として存在。
  expect(xml).toContain("無題のスライド");
  expect(xml).toContain("<a:t>");
});
