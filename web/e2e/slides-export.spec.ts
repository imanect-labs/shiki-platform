import { expect, type FrameLocator, type Locator, type Page, test } from "@playwright/test";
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

/// エクスポートしてダウンロードした pptx（zip）。
async function exportPptx(page: Page): Promise<JSZip> {
  await page.getByTestId("slide-export").click();
  await page.getByTestId("slide-export-pptx").click();
  await expect(page.getByTestId("slide-export-report")).toBeVisible({ timeout: 60_000 });
  const downloadPromise = page.waitForEvent("download");
  await page.getByTestId("slide-export-download").click();
  const download = await downloadPromise;
  const stream = await download.createReadStream();
  const chunks: Buffer[] = [];
  for await (const chunk of stream) chunks.push(chunk as Buffer);
  return JSZip.loadAsync(Buffer.concat(chunks));
}

/// エクスポートしてダウンロードした pptx の、n 枚目（1 始まり）のスライド XML の一覧。
async function exportSlideXmls(page: Page): Promise<string[]> {
  const zip = await exportPptx(page);
  const xmls: string[] = [];
  for (let n = 1; zip.file(`ppt/slides/slide${n}.xml`); n++) {
    xmls.push(await zip.file(`ppt/slides/slide${n}.xml`)!.async("string"));
  }
  return xmls;
}

/// エクスポートしてダウンロードした pptx の 1 枚目のスライド XML。
async function exportSlide1Xml(page: Page): Promise<string> {
  return (await exportSlideXmls(page))[0];
}

/// 図形（p:sp）の段落ごとの行（行内改行 a:br で分けた字）。
function pptxLines(sp: string): string[][] {
  return sp
    .split("</a:p>")
    .map((p) => p.split(/<a:br\b[^>]*?(?:\/>|>.*?<\/a:br>)/s).map((l) => l.replace(/<[^>]+>/g, "")))
    .filter((ls) => ls.join("").trim().length > 0);
}

/// 字（タグと改行を除いた字）に needle を含む図形（p:sp）。ブラウザの行で改行した文は行ごとのランに分かれるので、
/// XML のままでは文の途中の字を探せない。
function spWithText(xml: string, needle: string): string {
  const sp = (xml.match(/<p:sp>[\s\S]*?<\/p:sp>/g) ?? []).find((s) => s.replace(/<[^>]+>/g, "").includes(needle));
  expect(sp, needle).toBeDefined();
  return sp ?? "";
}

/// pptx の段落の改行は画面の行の切れ目にだけ入る: 入れるなら画面の行とまったく同じに分け、入れないなら 1 行の段落のまま
/// 字を落とさない（書体の違いで行が延びても枠に収まるときだけ画面の行で改行を固定し、収まらないときは PowerPoint に折り返させる）。
function expectScreenLinesOrOne(lines: string[], screen: string[], label: string) {
  if (lines.length > 1) expect(lines.map((l) => l.trim()), label).toEqual(screen.map((l) => l.trim()));
  else expect(lines.join("").replace(/\s/g, ""), label).toBe(screen.join("").replace(/\s/g, ""));
}

/// API でスライドを用意して開く（画面の操作では作りにくい形をそのまま置く）。
async function openDeck(
  page: Page,
  name: string,
  htmls: Array<string | { html: string; hidden?: boolean; bg?: { color: string } }>,
): Promise<void> {
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(
    async ({ name, htmls }) => {
      const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
      const res = await fetch("/api/slides", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
        body: JSON.stringify({
          parent_id: null,
          name: `${name}-${Date.now()}`,
          content: {
            version: 1,
            slides: htmls.map((h) => ({ id: crypto.randomUUID(), ...(typeof h === "string" ? { html: h } : h) })),
          },
        }),
      });
      if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
      return ((await res.json()) as { id: string }).id;
    },
    { name, htmls },
  );
  await page.goto(`/slides/${id}`);
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 60_000 });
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

test("変換できない HTML 要素は画像として残り、全面でないグラデーションは背景にしない", async ({ page }) => {
  await openDeck(page, "pptx-raster", [
    '<section class="layout-content"><h2>画像化の確認</h2>' +
      '<div style="width:200px;height:80px;background:linear-gradient(90deg,#ff0000,#0000ff)"></div>' +
      "<p>箱の説明</p></section>",
  ]);
  const xml = await exportSlide1Xml(page);
  // 書き出しの iframe は画面外にあり、フレームを待つ画像化は返らずに要素ごと落ちていた。
  await expect(page.getByTestId("slide-export-report")).toContainText("1 個の要素はネイティブ変換できず");
  expect(xml).toContain("<p:pic>");
  expect(xml).toContain("箱の説明");
  // 小さな箱のグラデーションは、スライド全面の背景に広げない。
  expect(xml).not.toContain("<a:gradFill");
});

test("地だけを画像にする入れ物は、直下の SVG を地の画像に焼き込まない（二重に描かない）", async ({ page }) => {
  await openDeck(page, "pptx-bg-svg", [
    '<section class="layout-content"><h2>地と図</h2>' +
      '<div style="width:400px;height:200px;padding:0;background:linear-gradient(90deg,#ff0000,#ff0000)">' +
      '<svg width="400" height="100" viewBox="0 0 400 100" style="display:block"><rect width="400" height="100" fill="#0000ff"></rect></svg>' +
      "<p>地の上の説明</p></div></section>",
  ]);
  const zip = await exportPptx(page);
  const xml = await zip.file("ppt/slides/slide1.xml")!.async("string");
  expect(xml).toContain("地の上の説明");
  const media = await Promise.all(
    Object.keys(zip.files)
      .filter((f) => /^ppt\/media\/.+\.png$/.test(f))
      .map((f) => zip.file(f)!.async("base64")),
  );
  // 地の画像（縦横 2:1）の上半分は、図（青）ではなく地（赤）のまま。図は別の画像として 1 回だけ描く。
  const pixels = await page.evaluate(async (list) => {
    const out: Array<{ ratio: number; top: number[] }> = [];
    for (const b64 of list) {
      const img = new Image();
      img.src = `data:image/png;base64,${b64}`;
      await img.decode();
      const c = document.createElement("canvas");
      c.width = img.naturalWidth;
      c.height = img.naturalHeight;
      const g = c.getContext("2d")!;
      g.drawImage(img, 0, 0);
      const d = g.getImageData(Math.floor(c.width / 2), Math.floor(c.height / 4), 1, 1).data;
      out.push({ ratio: c.width / c.height, top: [d[0], d[1], d[2]] });
    }
    return out;
  }, media);
  const background = pixels.filter((p) => Math.abs(p.ratio - 2) < 0.05);
  expect(background).toHaveLength(1);
  const [r, , b] = background[0].top;
  expect(r).toBeGreaterThan(200);
  expect(b).toBeLessThan(60);
  // 図（4:1）も画像として残る。
  expect(pixels.filter((p) => Math.abs(p.ratio - 4) < 0.05)).toHaveLength(1);
});

test("目次・横並びの手順だけ（結論の帯が続いてもよい）の本文は、見出しの下の残りの高さを使い、pptx にも箱で写る", async ({ page }) => {
  const agenda = (n: number) =>
    '<section class="layout-content"><h2>目次</h2><ol class="agenda">' +
    Array.from({ length: n }, (_, i) => `<li><span class="agenda-num">0${i + 1}</span>章${i + 1}</li>`).join("") +
    "</ol></section>";
  const steps = (n: number, text = "説明") =>
    '<div class="steps row">' +
    Array.from({ length: n }, (_, i) => `<div class="step"><p class="step-num">${i + 1}</p><div><h3>段階${i + 1}</h3><p>${text}</p></div></div>`).join("") +
    "</div>";
  const long = "承認経路や権限設定の誤りは不正・誤承認につながるため、経理と情報システムが権限表と監査ログを確認します。".repeat(2);
  const cols = '<div class="cols"><div><h3>論点A</h3><p>説明</p></div><div><h3>論点B</h3><p>説明</p></div></div>';
  const mid = "承認経路や権限設定の誤りは不正・誤承認につながるため、経理と情報システムが権限表と監査ログを確認します。";
  await openDeck(page, "pptx-fill", [
    '<section class="layout-content"><h2>目次</h2><ol class="agenda">' +
      '<li><span class="agenda-num">01</span>現状と課題</li><li><span class="agenda-num">02</span>解決の方針</li>' +
      '<li><span class="agenda-num">03</span>効果の見込み</li><li><span class="agenda-num">04</span>進め方と費用</li></ol>' +
      '<p class="footnote">注記は下端に別に置く</p></section>',
    `<section class="layout-content"><h2>進め方</h2>${steps(3)}</section>`,
    `<section class="layout-content"><h2>進め方</h2>${steps(3)}<p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>論点</h2>${cols}</section>`,
    `<section class="layout-content"><h2>論点</h2>${cols}<p>段の後ろに続く文</p></section>`,
    `<section class="layout-content"><h2>進め方</h2>${steps(6, "現状の業務と課題を聞き取り、数字で整理する。関係者と合意する。".repeat(2))}</section>`,
    `<section class="layout-content"><h2>進め方</h2><p class="lead">${"導入の段落が長く続き、手順の上で何行も使う。".repeat(14)}</p>${steps(3)}</section>`,
    agenda(2),
    agenda(3),
    `<section class="layout-content"><h2>論点</h2><p class="lead">${long}</p><div class="cols"><div><h3>論点A</h3><p>${long}</p><p>${long}</p></div><div><h3>論点B</h3><p>${long}</p><p>${long}</p></div></div></section>`,
    `<section class="layout-content"><h2>進め方</h2><p class="lead">${long}</p>${steps(3, long)}<p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>論点</h2><p class="lead">導入の文</p>${cols}<p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>論点</h2><p class="lead">${long}</p><div class="cols"><div><h3>論点A</h3><p>${long}</p><p>${long.slice(0, 40)}</p></div><div><h3>論点B</h3><p>${long}</p></div></div><p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>論点</h2><div class="cols">${["論点A", "論点B"].map((h) => `<div><h3>${h}</h3>${`<p>${mid}</p>`.repeat(3)}</div>`).join("")}</div></section>`,
    '<section class="layout-content"><h2>論点</h2><div class="cols"><div><h3>章立て</h3><ol class="agenda"><li><span class="agenda-num">01</span>現状</li></ol></div><div><h3>要点</h3><p>説明</p></div></div></section>',
    `<section class="layout-content"><h2>進め方</h2><p class="lead">${mid}</p>${steps(3, long.slice(0, 70))}<p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>論点</h2><p class="lead">${long}</p><div class="cols"><div><h3>論点A</h3><p>${long}</p></div><div><h3>論点B</h3><p>${long}</p></div></div><p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>進め方</h2><p class="lead">${mid}</p>${steps(3, long.slice(0, 50))}<p class="takeaway">結論の帯</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const box = (selector: string) =>
    canvas.locator(selector).first().evaluate((el) => {
      const s = el.closest("section")!.getBoundingClientRect();
      const r = el.getBoundingClientRect();
      const k = s.height / 720;
      const css = getComputedStyle(el);
      return { top: (r.top - s.top) / k, bottom: (r.bottom - s.top) / k, height: r.height / k, bg: css.backgroundColor, size: css.fontSize };
    });
  // 目次の 4 項目は、見出しの下から下端の近くまで均等に並ぶ（上に詰めて下半分を空けない）。下端の注記があっても同じ。
  await expect(canvas.locator(".agenda > li")).toHaveCount(4, { timeout: 20_000 });
  expect((await box(".agenda > li:last-child")).bottom).toBeGreaterThan(560);
  const fourSize = parseFloat((await box(".agenda > li")).size);
  // 手順だけの本文は、淡い地の箱が残りの高さを使う。
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  await filmstrip.nth(1).click();
  await expect(canvas.locator(".step")).toHaveCount(3, { timeout: 20_000 });
  const step = await box(".step");
  expect(step.height).toBeGreaterThan(300);
  expect(step.bg).not.toBe("rgba(0, 0, 0, 0)");
  // 結論の帯が続く手順も、箱が帯の上までの残りを使い、帯は下端の近くに来る（帯が手順のすぐ下で止まって下を空けない）。
  await filmstrip.nth(2).click();
  await expect(canvas.locator(".takeaway")).toBeVisible({ timeout: 20_000 });
  const withBand = await box(".step");
  expect(withBand.height).toBeGreaterThan(300);
  expect(withBand.bg).not.toBe("rgba(0, 0, 0, 0)");
  const band = await box(".takeaway");
  expect(band.top).toBeGreaterThan(withBand.bottom);
  expect(band.bottom).toBeGreaterThan(560);
  expect(band.bottom).toBeLessThanOrEqual(720 - 72);
  // 段の文が短く、帯まで下端に収まるなら、字は帯の続かない箱（上の 1 枚）と同じ大きさにする（一段上げるだけだと、
  // 帯の上まで伸ばした箱の下の 3 分の 1 が空いた）。
  expect(parseFloat((await box(".step h3")).size)).toBe(28);
  expect(parseFloat((await box(".step p:not(.step-num)")).size)).toBe(20);
  // 見出しで始まる 2 段だけの本文も、淡い地の箱にする。文が短いときは中身の高さにし、伸ばさない
  // （340px では 1 行の文の下に箱の 6 割が、240px でも 2 行の文の下に 4 割が空いた）。文の下は箱の余白（28px）だけ。
  // 残りは箱の下に空け、箱を下へ寄せない（退行の確認）。
  await filmstrip.nth(3).click();
  await expect(canvas.locator(".cols")).toBeVisible({ timeout: 20_000 });
  const col = await box(".cols > div");
  expect(col.height).toBeLessThan(200);
  expect(col.bottom - (await box(".cols > div > p:last-child")).bottom).toBeLessThan(34);
  expect(col.bg).not.toBe("rgba(0, 0, 0, 0)");
  expect(col.top - (await box("h2")).bottom).toBeLessThan(40);
  // 段の文が短いときは、本文と小見出しを一段大きくする（短い文が小さい字のまま箱の上に寄っていた）。
  expect(parseFloat((await box(".cols > div > p")).size)).toBe(20);
  expect(parseFloat((await box(".cols > div > h3")).size)).toBe(24);
  // 段の後ろに文が続くときは、これまでどおり中身の高さで地を付けない。
  await filmstrip.nth(4).click();
  await expect(canvas.locator(".cols + p")).toBeVisible({ timeout: 20_000 });
  const plainCol = await box(".cols > div");
  expect(plainCol.height).toBeLessThan(200);
  expect(plainCol.bg).toBe("rgba(0, 0, 0, 0)");
  // 段が多く文が長くても、文は箱の中に収まる（箱が伸びる）。
  await filmstrip.nth(5).click();
  await expect(canvas.locator(".step")).toHaveCount(6, { timeout: 20_000 });
  const fits = await canvas.locator(".step").evaluateAll((els) =>
    els.every((el) => (el.lastElementChild?.getBoundingClientRect().bottom ?? 0) <= el.getBoundingClientRect().bottom + 1),
  );
  expect(fits).toBe(true);
  // 手順の上に長い導入文があっても、箱は残りの高さに収まり、スライドの下端からはみ出さない。
  await filmstrip.nth(6).click();
  await expect(canvas.locator(".lead")).toBeVisible({ timeout: 20_000 });
  expect((await box(".step")).bottom).toBeLessThanOrEqual(720 - 24);
  // 2・3 項目の目次は、行を高くし字を大きくして残りの高さを埋める（128px までの行では下の 4 割が空いていた）。
  // 字は大きくしても見出し（32px）を超えない。最後の行は下端の余白に食い込まない。
  for (const [index, count, bottom] of [
    [7, 2, 540],
    [8, 3, 580],
  ] as const) {
    await filmstrip.nth(index).click();
    await expect(canvas.locator(".agenda > li")).toHaveCount(count, { timeout: 20_000 });
    const last = await box(".agenda > li:last-child");
    expect(last.bottom).toBeGreaterThan(bottom);
    expect(last.bottom).toBeLessThanOrEqual(720 - 72);
    const size = parseFloat(last.size);
    expect(size).toBeGreaterThan(fourSize);
    expect(size).toBeLessThanOrEqual(parseFloat((await box("h2")).size));
  }
  // 段の文が長く、箱の余白の分だけ行が増えると下端を越えるときは、箱にせず従来の組みのまま（下端に収まる）。
  await filmstrip.nth(9).click();
  await expect(canvas.locator(".cols")).toBeVisible({ timeout: 20_000 });
  const longCol = await box(".cols > div");
  expect(longCol.bg).toBe("rgba(0, 0, 0, 0)");
  expect(parseFloat((await box(".cols > div > p")).size)).toBe(18);
  expect(longCol.bottom).toBeLessThanOrEqual(720 - 72);
  // 結論の帯が続く手順の文が長く、箱にすると帯が下端を越えるときは、箱にせず従来の組みのまま（帯は下端に収まる）。
  await filmstrip.nth(10).click();
  await expect(canvas.locator(".takeaway")).toBeVisible({ timeout: 20_000 });
  const plain = await box(".step");
  expect(plain.bg).toBe("rgba(0, 0, 0, 0)");
  expect((await box(".takeaway")).bottom).toBeLessThanOrEqual(720 - 72);
  // 見出しで始まる段の後ろに結論の帯が続いても、帯まで下端に収まるなら段を箱にし、帯は箱の下に続く。
  // 文が短い箱は中身の高さにし、伸ばさない。
  await filmstrip.nth(11).click();
  await expect(canvas.locator(".lead")).toHaveText("導入の文", { timeout: 20_000 });
  const colBand = await box(".cols > div");
  expect(colBand.bg).not.toBe("rgba(0, 0, 0, 0)");
  expect(colBand.height).toBeLessThan(200);
  expect(colBand.bottom - (await box(".cols > div > p:last-child")).bottom).toBeLessThan(34);
  const colTakeaway = await box(".takeaway");
  expect(colTakeaway.top - colBand.bottom).toBeGreaterThanOrEqual(47);
  expect(colTakeaway.bottom).toBeLessThanOrEqual(720 - 72);
  // 段の文が長く、箱にすると帯が下端を越えるときは、帯が続いても箱にしない（帯は下端に収まる）。
  await filmstrip.nth(12).click();
  await expect(canvas.locator(".lead")).toHaveText(long, { timeout: 20_000 });
  expect((await box(".cols > div")).bg).toBe("rgba(0, 0, 0, 0)");
  expect((await box(".takeaway")).bottom).toBeLessThanOrEqual(720 - 72);
  // 箱にはできても、字を一段上げると箱の目安の高さを越える段は、箱にするだけで字はそのまま。
  await filmstrip.nth(13).click();
  await expect(canvas.locator(".cols > div > p")).toHaveCount(6, { timeout: 20_000 });
  expect((await box(".cols > div")).bg).not.toBe("rgba(0, 0, 0, 0)");
  expect(parseFloat((await box(".cols > div > p")).size)).toBe(18);
  expect(parseFloat((await box(".cols > div > h3")).size)).toBe(22);
  // 目次の箇条を持つ段は、文が短くても字を上げない（目次の字の大きさを崩さない）。
  await filmstrip.nth(14).click();
  await expect(canvas.locator(".cols .agenda")).toBeVisible({ timeout: 20_000 });
  expect(parseFloat((await box(".cols > div > p")).size)).toBe(18);
  expect(parseFloat((await box(".cols .agenda > li")).size)).not.toBe(20);
  // 字を上げない段の箱も中身の高さにし、340px までは伸ばさない（1 項目の目次と短い文の下に箱の 5 割が空いた）。
  expect((await box(".cols > div")).height).toBeLessThan(250);
  // 結論の帯が続く手順で、字を上げると帯が下端を越えるが箱にするだけなら収まるときは、字は既定のまま箱にし、
  // 箱を帯の上まで伸ばす（箱にしないと手順が上に詰まり、帯の下が空いた）。
  await filmstrip.nth(15).click();
  await expect(canvas.locator(".step")).toHaveCount(3, { timeout: 20_000 });
  const plainStep = await box(".step");
  expect(plainStep.bg).not.toBe("rgba(0, 0, 0, 0)");
  expect(parseFloat((await box(".step p:not(.step-num)")).size)).toBe(16);
  expect(parseFloat((await box(".step h3")).size)).toBe(22);
  const plainBand = await box(".takeaway");
  expect(plainBand.top - plainStep.bottom).toBeGreaterThanOrEqual(31);
  expect(plainBand.bottom).toBeGreaterThan(600);
  expect(plainBand.bottom).toBeLessThanOrEqual(720 - 72);
  // 導入文と段の文が長くても、帯まで下端に収まると見積もれる段組は箱にする（見積もりの余裕を詰めた分、箱にできる範囲が広がる）。
  await filmstrip.nth(16).click();
  await expect(canvas.locator(".lead")).toHaveText(long, { timeout: 20_000 });
  expect((await box(".cols > div")).bg).not.toBe("rgba(0, 0, 0, 0)");
  expect((await box(".takeaway")).bottom).toBeLessThanOrEqual(720 - 72);
  // 帯の続かない箱と同じ字では帯が下端を越えるが、一段上げるだけなら収まる手順は、一段上げるだけに留める。
  await filmstrip.nth(17).click();
  await expect(canvas.locator(".step")).toHaveCount(3, { timeout: 20_000 });
  await expect.poll(async () => (await box(".step h3")).size, { timeout: 20_000 }).toBe("24px");
  expect(parseFloat((await box(".step p:not(.step-num)")).size)).toBe(18);
  const midStep = await box(".step");
  expect(midStep.bg).not.toBe("rgba(0, 0, 0, 0)");
  // 箱は帯の上まで伸び、帯は下端の近くに来る。
  expect((await box(".takeaway")).top).toBeGreaterThan(midStep.bottom);
  expect((await box(".takeaway")).bottom).toBeGreaterThan(560);
  expect((await box(".takeaway")).bottom).toBeLessThanOrEqual(720 - 72);
  // pptx でも、手順の箱は角の丸い塗りの図形として写る（番号の丸に加えて、段の数だけ増える）。
  const xmls = await exportSlideXmls(page);
  const [four, boxed, , colsBoxed, colsPlain] = xmls;
  const plainXml = xmls[10];
  const rounded = (xml: string) => xml.match(/prst="roundRect"/g)?.length ?? 0;
  expect(rounded(boxed)).toBeGreaterThanOrEqual(rounded(plainXml) + 3);
  // 結論の帯が続いて箱にした手順も、同じく箱の図形が段の数だけ増える。
  expect(rounded(xmls[2])).toBeGreaterThanOrEqual(rounded(plainXml) + 3);
  // 字は既定のまま箱にだけした手順も、箱の図形が段の数だけ増える。
  expect(rounded(xmls[15])).toBeGreaterThanOrEqual(rounded(plainXml) + 3);
  // 段の箱も塗りの図形として写る（地の無い段より、段の数だけ四角い図形が増える）。
  const rects = (xml: string) => xml.match(/prst="rect"/g)?.length ?? 0;
  expect(rects(colsBoxed)).toBeGreaterThanOrEqual(rects(colsPlain) + 2);
  // 結論の帯が続いて箱にした段も同じ（同じ組みで箱にしなかった段より、段の数だけ増える）。
  expect(rects(xmls[11])).toBeGreaterThanOrEqual(rects(xmls[12]) + 2);
  // pptx でも、2 項目の目次の章名は 4 項目より大きい字で写る（文字の直前の sz がその字の大きさ）。
  const sizeOf = (xml: string, text: string) => {
    const at = xml.indexOf(`>${text}</a:t>`);
    expect(at).toBeGreaterThan(0);
    return Number([...xml.slice(0, at).matchAll(/sz="(\d+)"/g)].pop()?.[1]);
  };
  expect(sizeOf(xmls[7], "章1")).toBeGreaterThan(sizeOf(four, "現状と課題"));
  // 文の短い段の箱は、pptx でも本文が箱にしない段より大きい字で写る。
  expect(sizeOf(colsBoxed, "説明")).toBeGreaterThan(sizeOf(colsPlain, "説明"));
  // 帯が続く手順の字の段も pptx に写る（帯の続かない箱と同じ字・一段上げるだけの字・既定の字の順に小さい）。
  const stepText = (xml: string) => sizeOf(xml, "段階1");
  expect(stepText(xmls[2])).toBe(stepText(boxed));
  expect(sizeOf(xmls[2], "説明")).toBe(sizeOf(boxed, "説明"));
  expect(sizeOf(xmls[2], "説明")).toBeLessThan(stepText(xmls[2]));
  expect(stepText(xmls[2])).toBeGreaterThan(stepText(xmls[17]));
  expect(stepText(xmls[17])).toBeGreaterThan(stepText(xmls[15]));
});

test("縦に並べた手順だけ（結論の帯が続いてもよい）の本文は、段を残りの高さに均等に並べて字を大きくし、長い文は従来のまま", async ({
  page,
}) => {
  const steps = (n: number, text: string) =>
    '<div class="steps">' +
    Array.from({ length: n }, (_, i) => `<div class="step"><p class="step-num">${i + 1}</p><div><h3>段階${i + 1}</h3><p>${text}${i + 1}</p></div></div>`).join("") +
    "</div>";
  const long = "承認経路や権限設定の誤りは不正・誤承認につながるため、経理と情報システムが権限表と監査ログを確認します。".repeat(4);
  await openDeck(page, "pptx-steps-column", [
    `<section class="layout-content"><p class="eyebrow">進め方</p><h2>3 つの段階で進める</h2><p class="lead">導入の文を 1 行で書く。</p>${steps(3, "短い説明")}</section>`,
    `<section class="layout-content"><h2>3 つの段階で進める</h2>${steps(3, "短い説明")}<p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><p class="eyebrow">進め方</p><h2>3 つの段階で進める</h2><p class="lead">導入の文を 1 行で書く。</p>${steps(3, long)}</section>`,
    `<section class="layout-content"><h2>2 つの段階で進める</h2>${steps(2, "短い説明")}<p class="takeaway">結論の帯</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const box = (selector: string) =>
    canvas.locator(selector).first().evaluate((el) => {
      const s = el.closest("section")!.getBoundingClientRect();
      const r = el.getBoundingClientRect();
      const k = s.height / 720;
      const css = getComputedStyle(el);
      return { top: (r.top - s.top) / k, bottom: (r.bottom - s.top) / k, size: parseFloat(css.fontSize), line: css.borderBottomWidth };
    });
  // 段の文が短ければ、段は下端の近くまで均等に並び、罫で区切られ、説明の字は 18px に上がる。
  await expect(canvas.locator(".step")).toHaveCount(3, { timeout: 20_000 });
  const last = await box(".step:last-child");
  expect(last.bottom).toBeGreaterThan(560);
  expect(last.bottom).toBeLessThanOrEqual(720 - 72);
  expect(last.line).toBe("1px");
  expect((await box(".step p:not(.step-num)")).size).toBe(18);
  // 段の中身は段の中に収まる（段の高さの上限で文が次の段に重ならない）。
  const inside = await canvas.locator(".step").evaluateAll((els) =>
    els.every((el) => (el.lastElementChild?.getBoundingClientRect().bottom ?? 0) <= el.getBoundingClientRect().bottom + 1),
  );
  expect(inside).toBe(true);
  // 結論の帯が続いても、段は帯の上までの残りに並び、帯は下端の近くに来る。
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  await filmstrip.nth(1).click();
  await expect(canvas.locator(".takeaway")).toBeVisible({ timeout: 20_000 });
  const band = await box(".takeaway");
  expect(band.top).toBeGreaterThan((await box(".step:last-child")).bottom);
  expect(band.bottom).toBeGreaterThan(560);
  expect(band.bottom).toBeLessThanOrEqual(720 - 72);
  // 段が少なく、段の高さの上限で止まるときも、結論の帯は最後の段のすぐ下に続く（帯だけが下端へ離れない）。
  await filmstrip.nth(3).click();
  await expect(canvas.locator(".step")).toHaveCount(2, { timeout: 20_000 });
  const twoLast = await box(".step:last-child");
  expect((await box(".takeaway")).top - twoLast.bottom).toBeLessThanOrEqual(32 + 1);
  expect(twoLast.line).toBe("1px");
  // 文が長く段が上限の高さに収まらないときは、従来どおり上から詰めて並べ、字も罫も変えない。
  await filmstrip.nth(2).click();
  await expect(canvas.locator(".lead")).toBeVisible({ timeout: 20_000 });
  expect((await box(".step")).line).toBe("0px");
  expect((await box(".step p:not(.step-num)")).size).toBe(16);
  // pptx でも、段を区切る罫（下罫 3 本と先頭の上罫）が細い図形として写り、説明は大きい字のまま入る
  // （文字の直前の sz がその字の大きさ）。比べる 2 枚は文の長さだけが違う同じ組み（文字の枠も同じ数）。
  const xmls = await exportSlideXmls(page);
  const rects = (xml: string) => xml.match(/prst="rect"/g)?.length ?? 0;
  expect(rects(xmls[0])).toBeGreaterThanOrEqual(rects(xmls[2]) + 4);
  const sizeOf = (xml: string, text: string) => {
    const at = xml.indexOf(text);
    expect(at).toBeGreaterThan(0);
    return Number([...xml.slice(0, at).matchAll(/sz="(\d+)"/g)].pop()?.[1]);
  };
  expect(sizeOf(xmls[0], "短い説明1")).toBeGreaterThan(sizeOf(xmls[2], "承認経路や権限設定"));
});

test("カード・見出し帯の段組は、本文の最後か結論の帯だけが続くなら残りの高さを使い、数値はカードの中ほどに置く（pptx も同じ高さ）。数値の無い箱は中身の高さで、帯の下の文は隣の段とそろえて太さを決める", async ({
  page,
}) => {
  const stats =
    '<div class="cols"><div class="card"><p class="stat-value">4.8<span class="unit">億円</span></p><p class="stat-label">3年間の予算</p><p>計画総額</p></div>' +
    '<div class="card card-accent"><p class="stat-value">1.6<span class="unit">億円</span></p><p class="stat-label">初年度予算</p><p>初年度の枠</p></div></div>';
  // 説明の付いたカードと付かないカードが混ざる段（2 枚目だけ説明が無く、3 枚目の説明は 2 行に折り返す）。
  const mixed = (n: number) =>
    '<div class="cols">' +
    Array.from({ length: n }, (_, i) =>
      i === 1
        ? '<div class="card-accent"><p class="stat-value">120<span class="unit">名</span></p><p class="stat-label">受講者</p></div>'
        : `<div class="card"><p class="stat-value">${i + 3}<span class="unit">件</span></p><p class="stat-label">件数</p><p>${i === 2 ? "全体の75%を占め、前年度から2件増えて最多になった" : "全体の75%"}</p></div>`,
    ).join("") +
    "</div>";
  const bars =
    '<div class="cols">' +
    ["受注", "設備", "技能"].map((t) => `<div><p class="heading-bar">${t}</p><p>要約の一文</p><ul><li>箇条</li></ul></div>`).join("") +
    "</div>";
  await openDeck(page, "pptx-cards", [
    `<section class="layout-content"><h2>予算</h2><p class="lead">数値の文</p>${stats}<p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>施策</h2><p class="lead">帯の文</p>${bars}<p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>予算</h2><p class="lead">最後の文</p>${stats}</section>`,
    `<section class="layout-content"><h2>予算</h2><p class="lead">続く文</p>${stats}<p>段の後ろに続く文</p></section>`,
    '<section class="layout-content"><h2>指標</h2><p class="lead">札だけの文</p><div class="cols">' +
      '<div class="card"><p class="stat-value">100%</p><p class="stat-label">指標の説明</p></div>'.repeat(2) +
      "</div></section>",
    `<section class="layout-content"><h2>件数</h2><p class="lead">混ざる帯の文</p>${mixed(2)}<p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>件数</h2><p class="lead">混ざる地の文</p>${mixed(3)}<p>段の後ろに続く文</p></section>`,
    `<section class="layout-content"><h2>予算</h2><p class="lead">文のカード</p><div class="cols">${'<div class="card"><h3>承認事項</h3><p>総額2億円の計画検証と設計。</p></div>'.repeat(2)}</div><p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>予算</h2><p class="lead">長い文のカード</p><div class="cols">${`<div class="card"><h3>承認事項</h3>${"<p>営業5名の増員と給与ソフト連携の強化に向けて、総額2億円の計画を検証し設計する。</p>".repeat(3)}</div>`.repeat(2)}</div></section>`,
    `<section class="layout-content"><h2>提出と保管</h2><p class="lead">帯と文だけの箱</p><div class="cols">${["提出", "保管"].map((t) => `<div class="card"><p class="heading-bar">${t}</p><p>領収書を撮影して提出します。</p><p class="tag">撮影データ</p></div>`).join("")}</div><p class="takeaway">結論の帯</p></section>`,
    '<section class="layout-content"><h2>揃い</h2><p class="lead">隣の段の要約</p><div class="cols">' +
      '<div><p class="heading-bar">箇条の段</p><p>要約</p><ul><li>箇条</li></ul></div>' +
      '<div><p class="heading-bar">文だけの段</p><p>要約だけ</p></div>' +
      '<div><p class="heading-bar">文の続く段</p><p>要約</p><p>補足</p></div></div></section>',
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const box = (selector: string) =>
    canvas.locator(selector).first().evaluate((el) => {
      const s = el.closest("section")!.getBoundingClientRect();
      const r = el.getBoundingClientRect();
      const k = s.height / 720;
      return { top: (r.top - s.top) / k, bottom: (r.bottom - s.top) / k, height: r.height / k };
    });
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  // 数値のカードの後ろに結論の帯が続いても、カードは帯の上までの残りを使って伸び、帯は下端の余白の上まで来る
  // （中身の高さでは 265px ほどで、帯の下が 100px 余り空いた）。
  await expect(canvas.locator(".lead")).toHaveText("数値の文", { timeout: 20_000 });
  const card = await box(".card");
  expect(card.height).toBeGreaterThan(285);
  const band = await box(".takeaway");
  expect(band.bottom).toBeGreaterThan(610);
  expect(band.bottom).toBeLessThanOrEqual(720 - 72);
  // 伸びた分は札の下と説明の下に等しく分け、数値を札に寄せず下にも寄せない（カードの下の余白は 24px）。
  const label = await box(".card .stat-label");
  const value = await box(".card .stat-value");
  const caption = await box(".card .stat-value ~ p:not(.stat-label)");
  expect(value.top - label.bottom).toBeGreaterThan(8);
  expect(Math.abs(value.top - label.bottom - (card.bottom - 24 - caption.bottom))).toBeLessThan(4);
  // 和文の単位（億円）の前に和欧間の自動の空きを足さない。数値を複製して和欧間の空きを切った組みと、単位の位置を比べる。
  // text-autospace を解さないブラウザ（E2E の Chromium 131）では空きが入らないので、規則が入っていることだけを確かめる。
  const unit = await canvas.locator(".card .stat-value").first().evaluate((value) => {
    if (!CSS.supports("text-autospace", "no-autospace"))
      return Array.from(document.querySelectorAll("style")).some((s) => /\.line-value, \.donut-value\) \.unit \{ text-autospace: no-autospace; \}/.test(s.textContent ?? ""));
    const plain = value.cloneNode(true) as HTMLElement;
    // 複製は数値の後ろの兄弟になり説明の規則に当たるので、数値の字の設定をそのまま写す。
    const style = getComputedStyle(value);
    plain.style.cssText = `position: absolute; text-autospace: no-autospace; font-size: ${style.fontSize}; font-weight: ${style.fontWeight}; letter-spacing: ${style.letterSpacing};`;
    value.after(plain);
    const offset = (el: Element) => {
      const digits = document.createRange();
      digits.selectNodeContents(el.firstChild!);
      return el.querySelector(".unit")!.getBoundingClientRect().left - digits.getBoundingClientRect().left;
    };
    const shift = offset(value) - offset(plain);
    plain.remove();
    return Math.abs(shift) < 1;
  });
  expect(unit).toBe(true);
  // 数と単位は同じ太さ（600）にし、主従は字の大きさで付ける（数を細く単位を太くすると、小さい単位のほうが濃く見えた）。
  const weights = await canvas
    .locator(".card .stat-value")
    .first()
    .evaluate((v) => [getComputedStyle(v).fontWeight, getComputedStyle(v.querySelector(".unit")!).fontWeight]);
  expect(weights).toEqual(["600", "600"]);
  // 本文の最後に置いたカードは 340px まで伸びる。
  await filmstrip.nth(2).click();
  await expect(canvas.locator(".lead")).toHaveText("最後の文", { timeout: 20_000 });
  expect((await box(".card")).height).toBeGreaterThan(320);
  // 段の後ろに文が続くときは、これまでどおり中身の高さのまま。
  await filmstrip.nth(3).click();
  await expect(canvas.locator(".lead")).toHaveText("続く文", { timeout: 20_000 });
  expect((await box(".card")).height).toBeLessThan(280);
  // 説明の無い数値のカード（挿入の見本の組み）も、数値を下に寄せず中ほどに置く。
  await filmstrip.nth(4).click();
  await expect(canvas.locator(".lead")).toHaveText("札だけの文", { timeout: 20_000 });
  const bare = await box(".card");
  const bareLabel = await box(".card .stat-label");
  const bareValue = await box(".card .stat-value");
  expect(bare.height).toBeGreaterThan(320);
  expect(Math.abs(bareValue.top - bareLabel.bottom - (bare.bottom - 24 - bareValue.bottom))).toBeLessThan(4);
  // 説明の有無が混ざる段でも、数値の高さはカードどうしでそろう（説明の無いカードだけ数値が下に寄り、箱の段で 30px、
  // 地の段で 60px ほど低く見えた）。
  const valueTops = () =>
    canvas.locator(".stat-value").evaluateAll((els) => {
      const s = els[0].closest("section")!.getBoundingClientRect();
      return els.map((el) => ((el.getBoundingClientRect().top - s.top) * 720) / s.height);
    });
  for (const [i, lead, n] of [
    [5, "混ざる帯の文", 2],
    [6, "混ざる地の文", 3],
  ] as const) {
    await filmstrip.nth(i).click();
    await expect(canvas.locator(".lead")).toHaveText(lead, { timeout: 20_000 });
    const tops = await valueTops();
    expect(tops).toHaveLength(n);
    // 枠線の有無（.card は 1px の枠、.card-accent は枠なし）の 1px までは許す。
    expect(Math.max(...tops) - Math.min(...tops)).toBeLessThan(1.5);
  }
  // 文だけのカードは中身の高さにし、伸ばさない（340px では 1〜2 行の文の下にカードの 6 割が、240px でも 4 割が空いた）。
  // 文の下はカードの余白（24px）だけ。残りはカードの下に空け、カードを下へ寄せない（数値のカードと同じ上端。退行の確認）。帯はカードの下に続く。
  await filmstrip.nth(7).click();
  await expect(canvas.locator(".lead")).toHaveText("文のカード", { timeout: 20_000 });
  const textCard = await box(".card");
  const textEnd = await box(".card > p:last-child");
  expect(textCard.height).toBeLessThan(200);
  expect(textCard.bottom - textEnd.bottom).toBeLessThan(30);
  expect(Math.abs(textCard.top - card.top)).toBeLessThan(1);
  expect((await box(".takeaway")).top - textCard.bottom).toBeGreaterThanOrEqual(47);
  // 見出し帯の箱も、文だけのカードと同じく中身の高さにする（伸ばすと、1 行の文と札や、2 項目の箇条の下に箱の 4〜6 割が空いた）。
  // カードの箱（帯と文・札）と、地の無い段の箱（帯と文・箇条）の両方で確かめる。
  // 帯のすぐ下の文は、後ろに箇条が続くときだけ要約として太くし、文と札だけの箱では太くしない（帯の見出しと強さの差が無くなった）。
  for (const [i, lead, selector, bold] of [
    [9, "帯と文だけの箱", ".card", false],
    [1, "帯の文", ".cols > div", true],
  ] as const) {
    await filmstrip.nth(i).click();
    await expect(canvas.locator(".lead")).toHaveText(lead, { timeout: 20_000 });
    const barBox = await box(selector);
    const barEnd = await box(`${selector} > :last-child`);
    expect(barBox.height).toBeLessThan(220);
    expect(barBox.bottom - barEnd.bottom).toBeLessThan(44);
    expect(Math.abs(barBox.top - card.top)).toBeLessThan(1);
    const weight = await canvas
      .locator(`${selector} > .heading-bar + p`)
      .first()
      .evaluate((el) => Number(getComputedStyle(el).fontWeight));
    if (bold) expect(weight).toBeGreaterThanOrEqual(700);
    else expect(weight).toBeLessThan(700);
  }
  // 帯の下の文が 1 つだけの段も、隣の段に箇条や文が続くなら、隣とそろえて太くする（段ごとに太さが変わらない）。
  // 続く文（補足）は太くしない。
  await filmstrip.nth(10).click();
  await expect(canvas.locator(".lead")).toHaveText("隣の段の要約", { timeout: 20_000 });
  const summaryWeights = await canvas
    .locator(".cols > div > .heading-bar + p")
    .evaluateAll((els) => els.map((el) => Number(getComputedStyle(el).fontWeight)));
  expect(summaryWeights).toHaveLength(3);
  for (const w of summaryWeights) expect(w).toBeGreaterThanOrEqual(700);
  expect(await canvas.locator(".cols > div > p:last-child", { hasText: "補足" }).evaluate((el) => Number(getComputedStyle(el).fontWeight))).toBeLessThan(700);
  // 文の長いカードは中身の高さまで伸び、文はカードの中に収まる（余白は従来の 24px）。
  await filmstrip.nth(8).click();
  await expect(canvas.locator(".lead")).toHaveText("長い文のカード", { timeout: 20_000 });
  const longCard = await box(".card");
  const longText = await box(".card > p:last-child");
  expect(longCard.height).toBeGreaterThan(250);
  expect(longText.bottom).toBeLessThanOrEqual(longCard.bottom - 23);
  // pptx でも、伸ばしたカード（角の丸い塗り）は伸ばさないカードより高く写る。
  const xmls = await exportSlideXmls(page);
  const tallest = (xml: string) =>
    Math.max(
      ...[...xml.matchAll(/<p:sp>[\s\S]*?<\/p:sp>/g)]
        .filter((m) => m[0].includes('prst="roundRect"'))
        .map((m) => Number(/<a:ext cx="\d+" cy="(\d+)"/.exec(m[0])?.[1] ?? 0)),
    );
  expect(tallest(xmls[0])).toBeGreaterThan(tallest(xmls[3]) * 1.05);
  expect(tallest(xmls[2])).toBeGreaterThan(tallest(xmls[3]) * 1.2);
  // pptx でも数値は太字で写る（太さ 600 以上を太字にする）。
  expect(xmls.join("")).toMatch(/<a:rPr[^>]*\bb="1"[^>]*>(?:(?!<\/a:r>).)*?<a:t>4\.8<\/a:t>/s);
});

test("数値のカードの長い数値は、数の途中や単位の前で折れないよう縮め、同じスライドの数値は同じ大きさにそろえる（編集・閲覧・pptx で同じ大きさ）", async ({
  page,
}) => {
  const card = (value: string, unit: string, label: string) =>
    `<div class="card"><p class="stat-label">${label}</p><p class="stat-value">${value}<span class="unit">${unit}</span></p><p>前年から増加</p></div>`;
  const row = (title: string, cards: string[]) =>
    `<section class="layout-content"><h2>${title}</h2><div class="cols">${cards.join("")}</div></section>`;
  await openDeck(page, "stat-fit", [
    row("3つの指標", [card("123,456", "万円", "売上"), card("98.6", "%", "継続率"), card("12,000", "時間", "削減")]),
    row("4つの指標", [card("12,345", "万円", "売上"), card("98.6", "%", "継続率"), card("1,200", "時間", "削減"), card("3,456", "件", "問い合わせ")]),
    row("2つの指標", [card("71", "%", "承諾率"), card("84", "万円", "採用単価")]),
    // 幅の広いカードの長い数値は、上限の 96px のまま収まるので、隣の段の短い数値まで縮めない。
    `<section class="layout-content"><h2>全体と内訳</h2>${card("1,234,567,890", "円", "総額")}<div class="cols">${card("98", "%", "継続率")}${card("3.2", "倍", "伸び")}${card("120", "社", "導入")}</div></section>`,
    // 数値と単位の間に空白を打つと、空白も 1 字として描かれ、そこで折れうる。
    row("空白のある数値", [card("1,234 ", "万円", "売上"), card("98", "%", "継続率"), card("71", "%", "承諾率")]),
    // 単位の span に入れない和文（3分10秒）は、数字との境に和欧間の空きが入る（見込まないと「秒」が次の行へ折れた）。
    row("時間の数値", [card("3分10秒", "", "待ち時間"), card("8.1", "万", "入電数"), card("3.9", "点", "満足度")]),
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const thumb = (n: number) => page.frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// 各カードの数値の大きさ（px）、1 行に収まったか、カードの中の幅（左右の余白 28px を除く）に数値が占める割合。
  const values = (frame: FrameLocator) =>
    frame.locator(".card > .stat-value").evaluateAll((els) =>
      els.map((el) => {
        const style = getComputedStyle(el);
        const size = parseFloat(style.fontSize);
        const range = document.createRange();
        range.selectNodeContents(el);
        const card = el.parentElement as HTMLElement;
        const k = card.getBoundingClientRect().width / card.offsetWidth;
        const inner = card.clientWidth - 56;
        return {
          size,
          oneLine: el.clientHeight - parseFloat(style.paddingTop) < size * 1.5,
          share: range.getBoundingClientRect().width / k / inner,
          inner,
        };
      }),
    );
  const sizes: number[] = [];
  for (const [i, count] of [3, 4, 2].entries()) {
    await filmstrip.nth(i).click();
    await expect(canvas.locator(".card > .stat-value")).toHaveCount(count, { timeout: 20_000 });
    const edit = await values(canvas);
    const view = await values(thumb(i));
    for (const v of [...edit, ...view]) {
      expect(v.oneLine).toBe(true);
      expect(v.share).toBeLessThanOrEqual(1);
    }
    // スライドの数値はすべて同じ大きさで、編集画面と一覧（閲覧と同じ描画）で同じ。
    expect(new Set(edit.map((v) => v.size)).size).toBe(1);
    expect(view.map((v) => v.size)).toEqual(edit.map((v) => v.size));
    sizes.push(edit[0].size);
    // 長い数値の段は、従来の大きさ（カードの幅の 30%）より小さい。
    if (i < 2) expect(edit[0].size).toBeLessThan(edit[0].inner * 0.3 - 1);
  }
  // 短い数値は従来の大きさ（96px）のまま。
  expect(sizes[2]).toBe(96);
  await filmstrip.nth(3).click();
  await expect(canvas.locator(".card > .stat-value")).toHaveCount(4, { timeout: 20_000 });
  const mixed = await values(canvas);
  expect(mixed.every((v) => v.oneLine && v.share <= 1)).toBe(true);
  expect(mixed[0].size).toBe(96);
  for (const v of mixed.slice(1)) expect(Math.abs(v.size - v.inner * 0.3)).toBeLessThan(1);
  await filmstrip.nth(4).click();
  await expect(canvas.locator("h2")).toHaveText("空白のある数値", { timeout: 20_000 });
  for (const v of [...(await values(canvas)), ...(await values(thumb(4)))]) {
    expect(v.oneLine).toBe(true);
    expect(v.share).toBeLessThanOrEqual(1);
  }
  await filmstrip.nth(5).click();
  await expect(canvas.locator("h2")).toHaveText("時間の数値", { timeout: 20_000 });
  const clock = [...(await values(canvas)), ...(await values(thumb(5)))];
  expect(clock).toHaveLength(6);
  for (const v of clock) {
    expect(v.oneLine).toBe(true);
    expect(v.share).toBeLessThanOrEqual(1);
  }
  // pptx にも同じ大きさで写る（px → pt は 3/4。sz は 1/100 pt）。
  const xmls = await exportSlideXmls(page);
  const sizeOf = (xml: string, text: string) => {
    const run = new RegExp(`<a:rPr[^>]*\\bsz="(\\d+)"[^>]*>(?:(?!</a:r>).)*?<a:t>${text}</a:t>`, "s").exec(xml);
    return run ? Number(run[1]) : 0;
  };
  expect(Math.abs(sizeOf(xmls[0], "123,456") - sizes[0] * 75)).toBeLessThan(100);
  expect(Math.abs(sizeOf(xmls[1], "12,345") - sizes[1] * 75)).toBeLessThan(100);
});

test("編集画面で数値のカードの数値を長く書き換えると、その場で縮み、縮める段はスライドの HTML に入らない", async ({ page }) => {
  await openDeck(page, "stat-edit", [
    '<section class="layout-content"><h2>2つの指標</h2><div class="cols">' +
      '<div class="card"><p class="stat-label">承諾率</p><p class="stat-value">71<span class="unit">%</span></p></div>' +
      '<div class="card"><p class="stat-label">採用単価</p><p class="stat-value">84<span class="unit">万円</span></p></div></div></section>',
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const thumb = page.frameLocator('[data-testid="slide-frame"] iframe').first();
  const value = canvas.locator(".card > .stat-value").first();
  const size = (loc: Locator) => loc.evaluate((el) => parseFloat(getComputedStyle(el).fontSize));
  /// 数値が 1 行に収まっているか（上の余白を除いた高さが字の大きさの 1.5 倍未満）。
  const oneLine = (loc: Locator) =>
    loc.evaluate((el) => el.clientHeight - parseFloat(getComputedStyle(el).paddingTop) < parseFloat(getComputedStyle(el).fontSize) * 1.5);
  await expect(value).toHaveText("71%", { timeout: 20_000 });
  expect(await size(value)).toBe(96);
  await value.dblclick();
  await page.keyboard.press("Home");
  await page.keyboard.type("12,345,");
  await expect(value).toContainText("12,345,71");
  await expect.poll(() => size(value), { timeout: 10_000 }).toBeLessThan(96);
  expect(await oneLine(value)).toBe(true);
  // 保存したスライドを描く一覧も同じく縮み、スライドの HTML には段の属性が入らない。
  await expect(thumb.locator(".card > .stat-value").first()).toContainText("12,345,71", { timeout: 20_000 });
  await expect.poll(() => size(thumb.locator(".card > .stat-value").first())).toBeLessThan(96);
  await expect(thumb.locator("section[data-stat], section [data-stat]")).toHaveCount(0);
});

test("本文の最後か結論の帯の前の短い表は残りの高さへ行を広げて字を大きくし、中身の多い表は従来の高さと字のまま（pptx の行の高さ・字も同じ）", async ({
  page,
}) => {
  const rows = (n: number, cell = "値") =>
    '<table><thead><tr><th>項目</th><th class="num">金額</th></tr></thead><tbody>' +
    Array.from({ length: n }, (_, i) => `<tr><td>項目${i + 1}</td><td class="num">${cell}</td></tr>`).join("") +
    "</tbody></table>";
  await openDeck(page, "pptx-table-fill", [
    `<section class="layout-content"><h2>表</h2>${rows(3)}</section>`,
    `<section class="layout-content"><h2>表</h2>${rows(3)}<p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>表</h2>${rows(4, "一行目<br>二行目<br>三行目")}</section>`,
    `<section class="layout-content"><h2>表</h2>${rows(3)}<p>表の後ろに続く文</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  const table = () =>
    canvas.locator("table").evaluate((el) => {
      const s = el.closest("section")!.getBoundingClientRect();
      const r = el.getBoundingClientRect();
      const k = s.height / 720;
      return { height: r.height / k, top: (r.top - s.top) / k, bottom: (r.bottom - s.top) / k, size: getComputedStyle(el.querySelector("td")!).fontSize };
    });
  // 本文の最後の 3 行の表は、見出しの下の残りへ行を広げ、文が短いので字を二段（20px）上げる（広い行の中に 16px の字が
  // 小さく浮いていた）。見出しの行も同じ大きさにする。
  await expect(canvas.locator("td")).toHaveCount(6, { timeout: 20_000 });
  const filled = await table();
  expect(filled.height).toBeGreaterThan(260);
  expect(filled.size).toBe("20px");
  expect(await canvas.locator("th").first().evaluate((el) => getComputedStyle(el).fontSize)).toBe("20px");
  // 結論の帯が続く表も、帯の上まで行を広げ、帯は下端の近くに来る（表のすぐ下で帯が止まり、帯の下が空いていた）。
  await filmstrip.nth(1).click();
  await expect(canvas.locator(".takeaway")).toBeVisible({ timeout: 20_000 });
  const banded = await table();
  expect(banded.height).toBeGreaterThan(260);
  expect(banded.size).toBe("20px");
  const band = await canvas.locator(".takeaway").evaluate((el) => {
    const s = el.closest("section")!.getBoundingClientRect();
    const r = el.getBoundingClientRect();
    const k = s.height / 720;
    return { top: (r.top - s.top) / k, bottom: (r.bottom - s.top) / k };
  });
  expect(band.top - banded.bottom).toBeGreaterThanOrEqual(47);
  expect(band.bottom).toBeGreaterThan(560);
  expect(band.bottom).toBeLessThanOrEqual(720 - 72);
  // 表の後ろに文が続くときは、従来どおり中身の高さと字の大きさ。
  await filmstrip.nth(3).click();
  await expect(canvas.locator("table + p:not(.takeaway)")).toHaveText("表の後ろに続く文", { timeout: 20_000 });
  const followed = await table();
  expect(followed.height).toBeLessThan(250);
  expect(followed.size).toBe("16px");
  // 中身の多い表は広げず、字も上げない（下端を越えない）。
  await filmstrip.nth(2).click();
  await expect(canvas.locator("td")).toHaveCount(8, { timeout: 20_000 });
  const crowded = await table();
  expect(crowded.bottom).toBeLessThanOrEqual(720 - 24);
  expect(crowded.size).toBe("16px");
  // pptx でも、広げた表の行は文が続く表の行より高い（帯が続く表も同じ）。
  const xmls = await exportSlideXmls(page);
  const rowHeight = (xml: string) => Math.max(...[...xml.matchAll(/<a:tr h="(\d+)"/g)].map((m) => Number(m[1])));
  expect(rowHeight(xmls[0])).toBeGreaterThan(rowHeight(xmls[3]) * 1.4);
  expect(rowHeight(xmls[1])).toBeGreaterThan(rowHeight(xmls[3]) * 1.2);
  // 表のセルの字の大きさも pptx に写る（20px = 15pt・16px = 12pt）。
  const cellSize = (xml: string) =>
    Number(/<a:rPr[^>]*\bsz="(\d+)"[^>]*>(?:(?!<\/a:r>).)*?<a:t>項目1<\/a:t>/s.exec(xml)?.[1]);
  expect(cellSize(xmls[0])).toBe(1500);
  expect(cellSize(xmls[3])).toBe(1200);
});

test("色帯・強調カード・色面のスライドの手順の番号の丸は、色面の文字色の丸に色面の色の数字で描き、pptx にも同じ色で写る", async ({ page }) => {
  const steps =
    '<div class="steps"><div class="step"><p class="step-num">1</p><div><h3>現状を測る</h3><p>記録を集める。</p></div></div>' +
    '<div class="step"><p class="step-num">2</p><div><h3>兆候を捉える</h3><p>通知につなぐ。</p></div></div></div>';
  await openDeck(page, "step-num-panel", [
    `<section class="layout-split"><div class="panel"><h2>進め方</h2>${steps}</div><div><p>右の説明</p></div></section>`,
    `<section class="layout-content"><h2>進め方</h2><div class="card-accent">${steps}</div></section>`,
    `<section class="layout-center"><h2>進め方</h2>${steps.replace('class="steps"', 'class="steps row"')}</section>`,
    `<section class="layout-content"><h2>進め方</h2>${steps}</section>`,
    `<section class="layout-split"><div class="panel"><h2>進め方</h2><div class="card">${steps}</div></div><div><p>右の説明</p></div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  // 前のスライドにも同じ数の番号があるので、スライドごとに形の違う番号を待ってから測る（描き替えの途中を測らない）。
  const where = [
    ".layout-split > .panel > .steps .step-num",
    ".card-accent .step-num",
    ".layout-center .step-num",
    ".layout-content > .steps .step-num",
    ".layout-split > .panel > .card .step-num",
  ];
  /// 番号の丸の地と数字の色、工程名の色、丸を置いた色面（無ければスライド）の地と見出しの色。
  const circle = async (i: number) => {
    await filmstrip.nth(i).click();
    const num = canvas.locator(where[i]);
    await expect(num).toHaveCount(2, { timeout: 20_000 });
    return num.first().evaluate((el) => {
      const ground = el.closest('.card, .card-accent, .panel, [class*="layout-"]')!;
      const h3 = el.closest(".step")!.querySelector("h3")!;
      return {
        fill: getComputedStyle(el).backgroundColor,
        text: getComputedStyle(el).color,
        name: getComputedStyle(h3).color,
        ground: getComputedStyle(ground).backgroundColor,
        panelText: getComputedStyle(el.ownerDocument.querySelector("h2")!).color,
      };
    });
  };
  const got = [];
  for (const i of [0, 1, 2, 3, 4]) got.push(await circle(i));
  const [split, accent, hero, plain, lightCard] = got;
  // 既定のテーマは色面が差し色と同じ色で、丸が地に溶けて数字だけが浮いていた。
  for (const c of [split, accent]) {
    expect(c.fill).toBe(c.name);
    expect(c.fill).not.toBe(c.ground);
    expect(c.text).toBe(c.ground);
  }
  // 色面のスライドの地はグラデーションなので、丸は見出し（色面の文字色）と同じ色で、色帯の丸と同じ塗りにする。
  expect(hero.fill).toBe(hero.panelText);
  expect(hero.fill).toBe(split.fill);
  expect(hero.text).toBe(split.text);
  // 色面の外の手順と、色帯の中の淡いカードの手順は、差し色の丸のまま（白い丸だと淡い地に溶ける）。
  expect(plain.fill).not.toBe(split.fill);
  expect(lightCard.fill).toBe(plain.fill);
  expect(lightCard.text).toBe(plain.text);
  // 淡いカードの中の工程名は、色面の文字色（白）ではなく本文の手順と同じ見出しの色のまま。
  expect(lightCard.name).toBe(plain.name);
  expect(lightCard.name).not.toBe(split.name);
  // pptx: 番号の丸の塗りと数字の色が、画面の色のとおりに写る（数字の直前の色が数字、その前が丸の塗り）。
  const xmls = await exportSlideXmls(page);
  const hex = (rgb: string) =>
    rgb.match(/\d+/g)!.slice(0, 3).map((n) => Number(n).toString(16).padStart(2, "0")).join("").toUpperCase();
  const lastFills = (xml: string) => {
    const at = xml.indexOf("<a:t>1</a:t>");
    expect(at).toBeGreaterThan(0);
    return [...xml.slice(0, at).matchAll(/<a:srgbClr val="([0-9A-F]{6})"\/>/g)].map((m) => m[1]).slice(-2);
  };
  got.forEach((c, k) => expect(lastFills(xmls[k])).toEqual([hex(c.fill), hex(c.text)]));
});

test("色面の上の小さな淡い字（年表の文・値の単位・リード文）は、どのテーマでも色面との差を 4.5 以上残し、強調しない大きな値は強調する値と見分けられる色のままにする", async ({ page }) => {
  const hbars =
    '<div class="hbars"><div class="hbar"><p class="hbar-label">東日本</p><div class="hbar-fill w-80"></div><p class="hbar-value">8.2<span class="unit">億</span></p></div>' +
    '<div class="hbar dim"><p class="hbar-label">西日本</p><div class="hbar-fill w-50"></div><p class="hbar-value">5.1<span class="unit">億</span></p></div></div>';
  const timeline =
    '<div class="timeline"><div class="milestone dim"><p class="milestone-date">4月</p><h3>試行</h3><p>2 拠点で測る</p></div>' +
    '<div class="milestone"><p class="milestone-date">10月</p><h3>展開</h3><p>全拠点に広げる</p></div></div>';
  await openDeck(page, "hero-soft", [
    // 段組の中の年表（時期が 18px で大きな字に届かない）も色面のカードに置く。
    `<section class="layout-split"><div class="panel"><h2>流れ</h2>${timeline}</div><div><div class="cols"><div class="card-accent">${timeline}</div><div class="card-accent"><h3>売上</h3>${hbars}</div></div></div></section>`,
    '<section class="layout-title"><h1>来期の計画</h1><p class="lead">営業本部 2026年4月</p></section>',
    // 色面でないスライドで、強調しない値に字の色を付けたもの。単位も値の色を継ぐ。
    '<section class="layout-content"><h2>売上</h2><div class="hbars"><div class="hbar"><p class="hbar-label">東日本</p><div class="hbar-fill w-80"></div><p class="hbar-value">8.2<span class="unit">億</span></p></div><div class="hbar dim"><p class="hbar-label">西日本</p><div class="hbar-fill w-50"></div><p class="hbar-value" style="color: rgb(220, 38, 38)">5.1<span class="unit">億</span></p></div></div></section>',
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".card-accent .hbar.dim .hbar-value")).toHaveCount(1, { timeout: 20_000 });
  const title = page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(1);
  await expect(title.locator(".lead")).toHaveCount(1, { timeout: 20_000 });
  /// 淡い字と、その字が乗る色面の地・色面の字の色（見出し・強調する値）。
  const measure = async () => {
    const fig = await canvas.locator("section").first().evaluate((sec) => {
      const color = (sel: string, prop: "color" | "backgroundColor" = "color") => getComputedStyle(sec.querySelector(sel)!)[prop];
      return {
        panel: color(".panel", "backgroundColor"),
        card: color(".card-accent", "backgroundColor"),
        heading: color(".card-accent h3"),
        strong: color(".card-accent .hbar:not(.dim) .hbar-value"),
        value: color(".card-accent .hbar.dim .hbar-value"),
        unit: color(".card-accent .hbar.dim .hbar-value .unit"),
        date: color(".panel .milestone.dim > .milestone-date"),
        colsDate: color(".cols .milestone.dim > .milestone-date"),
        colsDateSize: parseFloat(getComputedStyle(sec.querySelector(".cols .milestone-date")!).fontSize),
        timeline: color(".panel .milestone > p:not(.milestone-date)"),
      };
    });
    // 色面のスライドの地は 3 色のグラデーション。リード文は中ほど（中間色）に乗る。
    const cover = await title.locator("section").first().evaluate((sec) => ({
      mid: getComputedStyle(sec).backgroundImage.match(/rgb\([^)]*\)/g)![1],
      lead: getComputedStyle(sec.querySelector(".lead")!).color,
    }));
    return { ...fig, ...cover };
  };
  const lum = (rgb: string) => {
    const [r, g, b] = rgb.match(/\d+/g)!.slice(0, 3).map((n) => {
      const v = Number(n) / 255;
      return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (a: string, b: string) => {
    const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
    return (x + 0.05) / (y + 0.05);
  };
  // 明るめの色面のテーマ（既定・warm・forest・ocean）では、小さな淡い字が色面との差 4.1〜4.2 で 4.5 に届いていなかった。
  let prev = "";
  let prevMid = "";
  for (const theme of ["plain", "warm", "forest", "ocean", "navy"]) {
    if (theme !== "plain") {
      await page.getByTestId("slide-theme").click();
      await page.getByTestId(`slide-theme-${theme}`).click();
      await page.keyboard.press("Escape");
    }
    await expect.poll(async () => (await measure()).card, { timeout: 20_000 }).not.toBe(prev);
    await expect.poll(async () => (await measure()).mid, { timeout: 20_000 }).not.toBe(prevMid);
    const m = await measure();
    prev = m.card;
    prevMid = m.mid;
    // 小さな字（12〜22px）は 4.5 以上。
    expect(contrast(m.timeline, m.panel), `${theme}: 年表の文`).toBeGreaterThanOrEqual(4.5);
    expect(contrast(m.unit, m.card), `${theme}: 強調しない値の単位`).toBeGreaterThanOrEqual(4.5);
    expect(contrast(m.lead, m.mid), `${theme}: 色面のスライドのリード文`).toBeGreaterThanOrEqual(4.5);
    // 段組の中の時期は 18.66px より小さいので、済んだ節目の時期も 4.5 以上。
    expect(m.colsDateSize).toBeLessThan(18.66);
    expect(contrast(m.colsDate, m.card), `${theme}: 段組の中の済んだ節目の時期`).toBeGreaterThanOrEqual(4.5);
    // 強調しない値・済んだ節目の時期は 20px 以上の太字（大きな字）なので 3 以上で足り、強調する値（色面の字の色）との差を
    // 残す（4.5 まで寄せると、明るめの色面のテーマで強調する値との差が 1.1 を切り、どれを強調したか見分けにくかった）。
    expect(contrast(m.value, m.card), `${theme}: 強調しない値`).toBeGreaterThanOrEqual(3);
    expect(contrast(m.date, m.panel), `${theme}: 済んだ節目の時期`).toBeGreaterThanOrEqual(3);
    expect(m.strong, theme).toBe(m.heading);
    expect(contrast(m.value, m.strong), `${theme}: 強調する値との差`).toBeGreaterThanOrEqual(1.2);
    expect(m.date, theme).toBe(m.value);
  }
  // 色面でないスライドでは、単位は値に付けた字の色を継ぐ（単位だけ補助の色に残らない）。
  const plainSlide = page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(2);
  await expect(plainSlide.locator(".hbar.dim .hbar-value .unit")).toHaveCSS("color", "rgb(220, 38, 38)", { timeout: 20_000 });
});

test("色面の中の淡いカードに置いた図（縦棒・折れ線・横棒・構成比・年表・体制図）は、色面の字の色でなく淡い地の上の色で描く（色面に直に置いた図は色面の字の色のまま）", async ({ page }) => {
  // 色面の淡いカードの中のグラフが、色面の字の色（白）の棒・字でカードの淡い地に溶けていた。
  const chart =
    '<div class="chart"><div class="chart-col dim"><p class="chart-value">42<span class="unit">万</span></p><div class="chart-bar h-60"></div><p class="chart-label">前年</p></div>' +
    '<div class="chart-col"><p class="chart-value">70<span class="unit">万</span></p><div class="chart-bar h-100"></div><p class="chart-label">今年</p></div></div>';
  const lcol = (v: string, h: number, l: string, dim = true) =>
    `<div class="line-col${dim ? " dim" : ""}"><p class="line-value">${v}<span class="unit">万</span></p><div class="line-dot h-${h}"></div><p class="line-label">${l}</p></div>`;
  const line = `<div class="line-chart">${lcol("120", 25, "1期")}${lcol("260", 55, "2期")}${lcol("470", 100, "3期", false)}</div>`;
  const hbars =
    '<div class="hbars"><div class="hbar"><p class="hbar-label">東</p><div class="hbar-fill w-80"></div><p class="hbar-value">8.2<span class="unit">億</span></p></div>' +
    '<div class="hbar dim"><p class="hbar-label">西</p><div class="hbar-fill w-50"></div><p class="hbar-value">5.1<span class="unit">億</span></p></div></div>';
  const ditem = (label: string, p: number, at: number, dim = false) =>
    `<div class="donut-item${dim ? " dim" : ""}"><div class="donut-slice${at ? ` at-${at}` : ""} p-${p}"></div><p class="donut-label">${label}</p><p class="donut-value">${p}<span class="unit">%</span></p></div>`;
  const donut = `<div class="donut">${ditem("店舗", 55, 0)}${ditem("通販", 30, 55, true)}${ditem("その他", 15, 85, true)}</div>`;
  const ms = (d: string, t: string, cls = "") => `<div class="milestone${cls ? ` ${cls}` : ""}"><p class="milestone-date">${d}</p><h3>${t}</h3></div>`;
  const timeline = `<div class="timeline">${ms("4月", "試行", "dim")}${ms("7月", "展開")}${ms("10月", "定着", "plan")}</div>`;
  const node = (t: string, x: string) => `<div class="org-node"><h3>${t}</h3><p>${x}</p></div>`;
  const org = `<div class="org">${node("PM", "情報システム部")}<div class="org-row">${node("業務", "各部署")}${node("移行", "データ")}</div></div>`;
  const card = (fig: string) => `<div class="card"><h3>推移</h3>${fig}</div>`;
  const split = (fig: string) => `<section class="layout-split"><div class="panel"><h2>色面</h2>${fig}</div><div><ul><li>本文</li></ul></div></section>`;
  await openDeck(page, "panel-light-card", [
    split(card(chart)),
    split(card(line)),
    split(card(hbars)),
    split(card(donut)),
    split(card(timeline)),
    split(card(org)),
    `<section class="layout-center"><h2>色面のスライド</h2>${card(chart)}</section>`,
    `<section class="layout-content"><h2>色面のカード</h2><div class="card-accent"><h3>色面</h3>${card(hbars)}</div></section>`,
    split(chart),
    // 色面のカードの中の淡いカードの見出し帯・手順の番号・太字・表の値の太字。
    '<section class="layout-content"><h2>色面のカード</h2><div class="card-accent"><h3>色面</h3><div class="card"><div class="heading-bar">手順</div>' +
      '<div class="steps"><div class="step"><p class="step-num">1</p><div><h3>測る</h3><p>記録を<strong>集める</strong>。</p></div></div></div>' +
      '<table><tbody><tr><td>費用</td><td><strong>40</strong></td></tr></tbody></table></div></div></section>',
    // 色面の淡いカードの表の値の太字は差し色のまま。
    split('<div class="card"><table><tbody><tr><td>費用</td><td><strong>40</strong></td></tr></tbody></table></div>'),
    // 淡いカードの中にさらに置いた色面のカードの図は、色面の字の色で描く。
    `<section class="layout-content"><h2>入れ子</h2><div class="card"><h3>外</h3><div class="card-accent"><h3>色面</h3>${hbars}</div></div></section>`,
  ]);
  const thumb = (n: number) => page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  const lum = (rgb: string) => {
    const [r, g, b] = rgb.match(/\d+/g)!.slice(0, 3).map((n) => {
      const v = Number(n) / 255;
      return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (a: string, b: string) => {
    const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
    return (x + 0.05) / (y + 0.05);
  };
  /// 図の中の字（color）と塗り（background-color、::after は点）を、カードの地と並べて読む。
  const read = (n: number, texts: string[], fills: string[]) =>
    thumb(n)
      .locator(".card:not(.card-accent)")
      .evaluate(
        (c, [texts, fills]) => {
          const pick = (sel: string) => {
            const [s, pseudo] = sel.split("::");
            const el = c.querySelector(s);
            if (!el) throw new Error(`no ${s}`);
            return getComputedStyle(el, pseudo ? `::${pseudo}` : null);
          };
          return {
            ground: getComputedStyle(c).backgroundColor,
            texts: texts.map((s) => [s, pick(s).color]),
            fills: fills.map((s) => [s, pick(s).backgroundColor]),
          };
        },
        [texts, fills] as const,
      );
  const cases: [number, string[], string[]][] = [
    [0, [".chart-col:not(.dim) > .chart-value", ".chart-label"], [".chart-col:not(.dim) > .chart-bar"]],
    [1, [".line-col:not(.dim) > .line-value", ".line-label"], [".line-col:not(.dim) > .line-dot::after"]],
    [2, [".hbar:not(.dim) > .hbar-value", ".hbar-label"], [".hbar:not(.dim) > .hbar-fill"]],
    [3, [".donut-label", ".donut-item:not(.dim) > .donut-value"], []],
    [4, [".milestone:not(.dim, .plan) > .milestone-date", ".milestone > h3"], [".milestone:not(.dim, .plan)::after"]],
    [5, [".org-row .org-node h3", ".org-row .org-node p"], [".org > .org-node:nth-child(1 of .org-node)"]],
    [6, [".chart-col:not(.dim) > .chart-value"], [".chart-col:not(.dim) > .chart-bar"]],
    [7, ["h3", ".hbar:not(.dim) > .hbar-value", ".hbar-label"], [".hbar:not(.dim) > .hbar-fill"]],
    [9, [".step h3", "p > strong"], [".heading-bar", ".step-num"]],
  ];
  await expect(thumb(8).locator(".chart")).toBeVisible({ timeout: 20_000 });
  for (const [n, texts, fills] of cases) {
    const m = await read(n, texts, fills);
    // 字は淡い地との差 4.5 以上、棒・点・先頭の箱は 3 以上（色面の字の色の白では 1.1 ほどだった）。
    for (const [sel, color] of m.texts) expect(contrast(color, m.ground), `#${n} ${sel}`).toBeGreaterThanOrEqual(4.5);
    for (const [sel, color] of m.fills) expect(contrast(color, m.ground), `#${n} ${sel}`).toBeGreaterThanOrEqual(3);
    // 透き通った塗りは差の計算で黒と読んでしまうので、不透明であることも確かめる。
    for (const [sel, color] of m.fills) expect(color, `#${n} ${sel}`).toMatch(/^rgb\(/);
  }
  // 見出し帯の字は帯の地と、表の値の太字は差し色のまま。
  for (const n of [9, 10]) {
    const t = await thumb(n)
      .locator(".card:not(.card-accent)")
      .evaluate((c) => {
        const probe = c.appendChild(document.createElement("span"));
        probe.style.color = "var(--slide-accent)";
        const accent = getComputedStyle(probe).color;
        probe.remove();
        const bar = c.querySelector(".heading-bar");
        return {
          accent,
          strong: getComputedStyle(c.querySelector("td strong")!).color,
          bar: bar && [getComputedStyle(bar).color, getComputedStyle(bar).backgroundColor],
        };
      });
    expect(t.strong, `#${n} td strong`).toBe(t.accent);
    if (t.bar) expect(contrast(t.bar[0], t.bar[1]), `#${n} heading-bar`).toBeGreaterThanOrEqual(4.5);
  }
  const nested = await thumb(11)
    .locator(".card-accent")
    .evaluate((a) => ({
      fg: getComputedStyle(a).color,
      fill: getComputedStyle(a.querySelector(".hbar:not(.dim) > .hbar-fill")!).backgroundColor,
      value: getComputedStyle(a.querySelector(".hbar:not(.dim) > .hbar-value")!).color,
    }));
  expect(nested.fill).toBe(nested.fg);
  expect(nested.value).toBe(nested.fg);
  // 色面に直に置いた図は、従来どおり色面の字の色の棒・値で描く。
  const direct = await thumb(8)
    .locator(".panel")
    .evaluate((p) => ({
      fg: getComputedStyle(p).color,
      bar: getComputedStyle(p.querySelector(".chart-col:not(.dim) > .chart-bar")!).backgroundColor,
      value: getComputedStyle(p.querySelector(".chart-col:not(.dim) > .chart-value")!).color,
    }));
  expect(direct.bar).toBe(direct.fg);
  expect(direct.value).toBe(direct.fg);
});

test("色面（左右分割の色面・色面のスライド・色面のカード）の上の見出し帯の段は淡い箱にせず、中の字・図を色面の字の色のまま読める色で描く（淡い地の上では淡い箱のまま）", async ({ page }) => {
  // 色面の見出し帯の段が淡い箱になり、中の字・横棒が色面の字の色（白）のまま淡い地に溶け、帯は色面に溶けていた。
  const hbars =
    '<div class="hbars"><div class="hbar"><p class="hbar-label">東</p><div class="hbar-fill w-80"></div><p class="hbar-value">8.2<span class="unit">億</span></p></div>' +
    '<div class="hbar dim"><p class="hbar-label">西</p><div class="hbar-fill w-50"></div><p class="hbar-value">5.1<span class="unit">億</span></p></div></div>';
  const box = (t: string, body: string) => `<div><div class="heading-bar">${t}</div>${body}</div>`;
  await openDeck(page, "panel-heading-box", [
    `<section class="layout-split"><div class="panel"><h2>色面</h2><div class="cols">${box("地域別", `${hbars}<p>本文の文</p>`)}</div></div><div><ul><li>本文</li></ul></div></section>`,
    `<section class="layout-center"><h2>色面のスライド</h2><div class="cols">${box("現状", "<p>受付に時間がかかる。</p>")}${box("打ち手", "<p>手順を見直す。</p>")}</div></section>`,
    `<section class="layout-content"><h2>色面のカード</h2><div class="card-accent"><h3>色面</h3><div class="cols">${box("現状", "<p>受付に時間がかかる。</p>")}${box("打ち手", "<p>手順を見直す。</p>")}</div></div></section>`,
    `<section class="layout-split"><div class="panel"><h2>淡いカード</h2><div class="card"><div class="cols">${box("地域別", hbars)}</div></div></div><div><ul><li>本文</li></ul></div></section>`,
    `<section class="layout-content"><h2>白い地</h2><div class="cols">${box("現状", "<p>受付に時間がかかる。</p>")}${box("打ち手", "<p>手順を見直す。</p>")}</div></section>`,
    // 色面のスライドの段（帯を p で書く形）の小見出し・補助の字・目標の線のある縦棒の値。
    '<section class="layout-center"><h2>色面のスライド</h2><div class="cols"><div><p class="heading-bar">売上</p><h4>補足</h4><p class="muted">注記</p>' +
      '<div class="chart"><p class="chart-target h-50">目標</p><div class="chart-col"><p class="chart-value">8</p><div class="chart-bar h-80"></div><p class="chart-label">今年</p></div></div></div>' +
      '<div><p class="heading-bar">費用</p><p>手順を見直す。</p><div class="card"><h3>内訳</h3><p>カードの文</p><p class="muted">カードの注記</p></div></div></div></section>',
  ]);
  const thumb = (n: number) => page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  const lum = (rgb: string) => {
    const [r, g, b] = rgb.match(/\d+/g)!.slice(0, 3).map((n) => {
      const v = Number(n) / 255;
      return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (a: string, b: string) => {
    const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
    return (x + 0.05) / (y + 0.05);
  };
  /// 見出し帯の段の地・帯の地と字・段の中の文と（あれば）横棒の色を、段の外の地（色面・色面のカード・淡いカード）と並べて読む。
  const read = (n: number) =>
    thumb(n)
      .locator(".cols > div:has(> .heading-bar)")
      .first()
      .evaluate((b) => {
        const outer = b.closest(".card, .card-accent, .panel, section")!;
        const bar = b.querySelector(".heading-bar")!;
        const fill = b.querySelector(".hbar:not(.dim) > .hbar-fill");
        return {
          outer: getComputedStyle(outer).backgroundColor,
          heading: getComputedStyle(outer.querySelector("h2, h3") ?? outer).color,
          box: getComputedStyle(b).backgroundColor,
          bar: [getComputedStyle(bar).backgroundColor, getComputedStyle(bar).color],
          text: getComputedStyle(b.querySelector("p:not([class])") ?? b.querySelector(".hbar-label")!).color,
          fill: fill && getComputedStyle(fill).backgroundColor,
        };
      });
  await expect(thumb(4).locator(".heading-bar").first()).toBeVisible({ timeout: 20_000 });
  const transparent = "rgba(0, 0, 0, 0)";
  // 色面の上: 段も帯も地を塗らず、帯の字は色面の見出しと同じ色、中の文・横棒は色面の上で読める色。
  for (const n of [0, 1, 2]) {
    const m = await read(n);
    expect(m.box, `#${n} box`).toBe(transparent);
    expect(m.bar[0], `#${n} bar`).toBe(transparent);
    expect(m.bar[1], `#${n} bar text`).toBe(m.heading);
    if (m.outer !== transparent) expect(contrast(m.text, m.outer), `#${n} text`).toBeGreaterThanOrEqual(4.5);
  }
  const panel = await read(0);
  expect(panel.fill).toBe(panel.heading);
  // 色面のスライドの段の中: 小見出し・補助の字・帯の字は色面の色との差 4.5 以上、目標の線の値の下は塗らない。
  const hero = await thumb(5)
    .locator(".cols > div:has(> .heading-bar)")
    .first()
    .evaluate((b) => {
      const probe = b.appendChild(document.createElement("span"));
      probe.style.backgroundColor = "var(--slide-panel)";
      const grounds = [getComputedStyle(probe).backgroundColor];
      probe.remove();
      return {
        grounds,
        box: getComputedStyle(b).backgroundColor,
        texts: ["h4", ".muted", ".heading-bar"].map((sel) => [sel, getComputedStyle(b.querySelector(sel)!).color]),
        value: getComputedStyle(b.querySelector(".chart-value")!).backgroundColor,
      };
    });
  expect(hero.box).toBe(transparent);
  expect(hero.value).toBe(transparent);
  for (const g of hero.grounds) {
    expect(g).toMatch(/^rgb\(/);
    for (const [sel, color] of hero.texts) expect(contrast(color, g), `#5 ${sel}`).toBeGreaterThanOrEqual(4.5);
  }
  // 色面のスライドの段の中に置いた淡いカード: 段で替えた字の色を受け継がず、淡い地の上の本文の色で読める。
  const inner = await thumb(5)
    .locator(".cols > div:has(> .heading-bar) .card")
    .evaluate((c) => ({
      ground: getComputedStyle(c).backgroundColor,
      texts: ["h3", "p:not([class])", ".muted"].map((sel) => [sel, getComputedStyle(c.querySelector(sel)!).color]),
    }));
  expect(inner.ground).toMatch(/^rgb\(/);
  for (const [sel, color] of inner.texts) expect(contrast(color, inner.ground), `#5 card ${sel}`).toBeGreaterThanOrEqual(4.5);
  // 淡いカードの中・白い地: 従来どおり淡い箱に色面の色の帯。
  for (const n of [3, 4]) {
    const m = await read(n);
    expect(m.box, `#${n} box`).toMatch(/^rgb\(/);
    expect(m.bar[0], `#${n} bar`).toMatch(/^rgb\(/);
    expect(contrast(m.bar[1], m.bar[0]), `#${n} bar text`).toBeGreaterThanOrEqual(4.5);
    expect(contrast(m.text, m.box), `#${n} text`).toBeGreaterThanOrEqual(4.5);
    if (m.fill) expect(contrast(m.fill, m.box), `#${n} fill`).toBeGreaterThanOrEqual(3);
  }
});

test("手順の段の文は段組の箱の文と同じ本文の色にし（補助色にしない）、pptx にも同じ色で写る", async ({ page }) => {
  const step = (n: number, text: string) =>
    `<div class="step"><p class="step-num">${n}</p><div><h3>段階${n}</h3><p>${text}</p></div></div>`;
  await openDeck(page, "step-text-color", [
    `<section class="layout-content"><h2>進め方</h2><div class="steps row">${step(1, "横の段の文")}${step(2, "横の段の文2")}${step(3, "横の段の文3")}</div><p class="takeaway">結論の帯</p><p class="footnote">補助色の注記</p></section>`,
    `<section class="layout-content"><h2>進め方</h2><div class="steps">${step(1, "縦の段の文")}${step(2, "縦の段の文2")}</div></section>`,
    // 段の中で補助色のクラスを付けた文（目安の期間など）は、補助色のまま。
    '<section class="layout-content"><h2>進め方</h2><div class="steps"><div class="step"><p class="step-num">1</p><div><h3>調査</h3><p>聞き取りを行う</p><p class="muted">目安は 2 週間</p></div></div></div><p class="footnote">注記の補助色</p></section>',
    '<section class="layout-content"><h2>論点</h2><div class="cols"><div><h3>論点A</h3><p>段組の文</p></div><div><h3>論点B</h3><p>段組の文2</p></div></div></section>',
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  const color = (text: string) => canvas.getByText(text, { exact: true }).evaluate((el) => getComputedStyle(el).color);
  await expect(canvas.getByText("横の段の文", { exact: true })).toHaveCount(1, { timeout: 20_000 });
  const row = await color("横の段の文");
  const muted = await color("補助色の注記");
  await filmstrip.nth(1).click();
  await expect(canvas.getByText("縦の段の文", { exact: true })).toHaveCount(1, { timeout: 20_000 });
  const column = await color("縦の段の文");
  await filmstrip.nth(2).click();
  await expect(canvas.getByText("目安は 2 週間", { exact: true })).toHaveCount(1, { timeout: 20_000 });
  const mutedInStep = await color("目安は 2 週間");
  const footnote = await color("注記の補助色");
  await filmstrip.nth(3).click();
  await expect(canvas.getByText("段組の文", { exact: true })).toHaveCount(1, { timeout: 20_000 });
  const cols = await color("段組の文");
  // 補助色（注記と同じ色）だと、見出しと文の組が同じでも手順の箱だけ文が薄く見えた。
  expect(row).toBe(cols);
  expect(column).toBe(cols);
  expect(row).not.toBe(muted);
  expect(mutedInStep).toBe(footnote);
  expect(mutedInStep).not.toBe(cols);
  // pptx の文字の色（ランの塗り）= その文字列の直前にある最後の色。
  const xmls = await exportSlideXmls(page);
  const colorOf = (xml: string, text: string) => {
    const at = xml.indexOf(`<a:t>${text}</a:t>`);
    expect(at, text).toBeGreaterThan(0);
    return [...xml.slice(0, at).matchAll(/<a:srgbClr val="([0-9A-F]{6})"\/>/g)].at(-1)?.[1];
  };
  const colsFill = colorOf(xmls[3], "段組の文");
  expect(colsFill).toMatch(/^[0-9A-F]{6}$/);
  expect(colorOf(xmls[0], "横の段の文")).toBe(colsFill);
  expect(colorOf(xmls[1], "縦の段の文")).toBe(colsFill);
  expect(colorOf(xmls[0], "補助色の注記")).not.toBe(colsFill);
  expect(colorOf(xmls[2], "目安は 2 週間")).toBe(colorOf(xmls[2], "注記の補助色"));
});

test("合計の行を含めて 5〜6 行の表も、本文の最後か結論の帯の前なら残りの高さへ行を広げて字を大きくし、7 行の表は詰めたまま", async ({
  page,
}) => {
  const rows = (n: number) =>
    '<table><thead><tr><th>地域</th><th class="num">売上（億円）</th><th class="num">計画比</th></tr></thead><tbody>' +
    Array.from({ length: n - 1 }, (_, i) => `<tr><td>地域${i + 1}</td><td class="num">${10 + i}.2</td><td class="num">9${i}%</td></tr>`).join("") +
    '<tr class="total"><td>合計</td><td class="num">39.8</td><td class="num">—</td></tr></tbody></table>';
  const lead = '<p class="lead">4 地域の売上合計は 39.8 億円。関東は計画を上回り、関西と中部は計画比が 90% 前後にとどまりました。</p>';
  await openDeck(page, "table-rows-fill", [
    `<section class="layout-content"><p class="eyebrow">地域別</p><h2>関東が計画超過、関西・中部が未達</h2>${lead}${rows(5)}<p class="takeaway">関西・中部の案件着地管理を強める。</p></section>`,
    `<section class="layout-content"><h2>5 地域の売上</h2>${rows(5)}</section>`,
    `<section class="layout-content"><h2>6 地域の売上</h2>${rows(6)}</section>`,
    `<section class="layout-content"><h2>7 地域の売上</h2>${rows(7)}</section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// 表の高さ・本文の最初の行の高さ・本文のセルの字の大きさと、結論の帯の上下端（無ければ null）。
  const measure = () =>
    canvas.locator("section").evaluate((s) => {
      const k = s.getBoundingClientRect().height / 720;
      const top = s.getBoundingClientRect().top;
      const table = s.querySelector("table")!;
      const band = s.querySelector(".takeaway");
      return {
        height: table.getBoundingClientRect().height / k,
        row: table.querySelector("tbody tr")!.getBoundingClientRect().height / k,
        size: getComputedStyle(table.querySelector("tbody td")!).fontSize,
        band: band ? { top: (band.getBoundingClientRect().top - top) / k, bottom: (band.getBoundingClientRect().bottom - top) / k } : null,
        tableBottom: (table.getBoundingClientRect().bottom - top) / k,
      };
    });
  // 合計を含めて 5 行の表と結論の帯: 4 行の表と同じく行を広げ、字を二段（20px）上げる（詰めた行のまま下が 130px 空いていた）。
  await expect(canvas.locator("tbody tr")).toHaveCount(5, { timeout: 20_000 });
  const five = await measure();
  expect(five.size).toBe("20px");
  expect(five.row).toBeGreaterThan(50);
  expect(five.height).toBeLessThanOrEqual(421);
  expect(five.band!.top - five.tableBottom).toBeGreaterThanOrEqual(47);
  expect(five.band!.bottom).toBeLessThanOrEqual(720 - 72);
  // 帯の無い 5 行の表は、残りの高さへ広げて 420px で止める。
  await filmstrip.nth(1).click();
  await expect(canvas.locator("h2")).toHaveText("5 地域の売上", { timeout: 20_000 });
  const fiveAlone = await measure();
  expect(fiveAlone.size).toBe("20px");
  expect(fiveAlone.height).toBeGreaterThan(400);
  expect(fiveAlone.height).toBeLessThanOrEqual(421);
  // 6 行の表も広げる（見出しの下の残りは上限の 460px にほぼ等しい）。
  await filmstrip.nth(2).click();
  await expect(canvas.locator("tbody tr")).toHaveCount(6, { timeout: 20_000 });
  const six = await measure();
  expect(six.size).toBe("20px");
  expect(six.height).toBeGreaterThan(400);
  expect(six.height).toBeLessThanOrEqual(461);
  // 7 行の表は従来どおり行を詰め、字も上げない。
  await filmstrip.nth(3).click();
  await expect(canvas.locator("tbody tr")).toHaveCount(7, { timeout: 20_000 });
  const seven = await measure();
  expect(seven.size).toBe("16px");
  expect(seven.row).toBeLessThan(45);
  // pptx でも、5〜6 行の表のセルの字は 20px（15pt）、7 行の表は 16px（12pt）。
  const xmls = await exportSlideXmls(page);
  const cellSize = (xml: string) =>
    Number(/<a:rPr[^>]*\bsz="(\d+)"[^>]*>(?:(?!<\/a:r>).)*?<a:t>地域1<\/a:t>/s.exec(xml)?.[1]);
  expect(xmls.slice(0, 3).map(cellSize)).toEqual([1500, 1500, 1500]);
  expect(cellSize(xmls[3])).toBe(1200);
});

test("見出しが文の列で文と数値のセルが混ざる列は数値も左に寄せ、数値だけの列は右寄せのままにし（見出しに num が無くても見出しも右に寄せる）、pptx にも同じ寄せで写る", async ({ page }) => {
  const table = (head: string, body: string, foot = "") =>
    `<section class="layout-content"><h2>表</h2><table>${head}<tbody>${body}</tbody>${foot}</table></section>`;
  await openDeck(page, "mixed-column", [
    // 0: 案ごとの比較表（列に文と数値が混ざる）。合計の行（tfoot）も本文と同じ寄せ。
    table(
      "<thead><tr><th>比較項目</th><th>A案 品川</th><th>B案 現ビル</th></tr></thead>",
      "<tr><td>面積・坪単価</td><td>1,600坪・2.1万円</td><td>1,800坪・1.6万円</td></tr>" +
        '<tr><td>月額賃料</td><td class="num">3,360万円</td><td class="num">2,880万円</td></tr>' +
        "<tr><td>実施条件</td><td>2027年7月入居可</td><td>改装中6カ月</td></tr>",
      '<tfoot><tr><td>2年の賃料</td><td class="num">8.1億円</td><td class="num">6.9億円</td></tr></tfoot>',
    ),
    // 1: 見出しに num が無い数値の列。空のセルは文のセルに数えない。列をまたぐセルのある表は、その後ろのセル（DOM の位置では
    //    2 列目、実際は 3 列目の「見込み」）を 2 列目の文のセルと取り違えるので当てない。
    table(
      "<thead><tr><th>項目</th><th>2024年度</th><th>2025年度</th></tr></thead>",
      '<tr><td>売上</td><td class="num">100億円</td><td class="num">120億円</td></tr>' +
        '<tr><td>新規事業</td><td></td><td class="num">5億円</td></tr>' +
        '<tr><td colspan="2">2025年度の注記</td><td>見込み</td></tr>',
    ),
    // 2: 見出しに num の付いた列。
    table('<thead><tr><th>費目</th><th class="num">金額</th></tr></thead>', '<tr><td>内装</td><td class="num">6.2億円</td></tr><tr><td>移転</td><td>未定</td></tr>'),
    // 3: thead の無い表。見出しの行を th で書いた混ざる列は左、見出しの行を td で書いた数値の列は右のまま。
    `<section class="layout-content"><h2>表</h2><table><tbody><tr><th>比較項目</th><th>C案</th></tr>` +
      '<tr><td>月額賃料</td><td class="num">3,100万円</td></tr><tr><td>実施条件</td><td>2028年1月入居可</td></tr></tbody></table>' +
      '<table><tbody><tr><td>費目</td><td>金額</td></tr><tr><td>内装</td><td class="num">7.2億円</td></tr><tr><td>移転</td><td class="num">1.3億円</td></tr></tbody></table></section>',
    // 4: rowspan のある表は列の番号が DOM の位置とずれるので当てない。
    table(
      "<thead><tr><th>案</th><th>項目</th><th>値</th></tr></thead>",
      '<tr><td rowspan="2">A案</td><td>面積</td><td class="num">1,600坪</td></tr><tr><td>賃料</td><td class="num">3,360万円/月</td></tr>',
    ),
    // 5: 見出しに num を付け忘れた比較表。数値だけの列（空のセルを含む）は見出しも右、文の列の見出しは左のまま。
    table(
      "<thead><tr><th>候補</th><th>5年総額</th><th>導入期間</th><th>連携</th></tr></thead>",
      '<tr><td>甲社</td><td class="num">7,450万円</td><td class="num">2カ月</td><td>CSV</td></tr>' +
        '<tr><td>乙社</td><td class="num">6,130万円</td><td></td><td>API</td></tr>',
    ),
    // 6: thead の無い表（見出しの行を th で書く）の数値だけの列は見出しも右。合計の行（tfoot）に文のセルのある列は見出しを左のまま。
    `<section class="layout-content"><h2>表</h2><table><tbody><tr><th>拠点</th><th>人数</th><th>備考</th></tr>` +
      '<tr><td>東</td><td class="num">40名</td><td>新設</td></tr><tr><td>西</td><td class="num">25名</td><td>移転</td></tr></tbody></table>' +
      '<table><thead><tr><th>費目</th><th>金額</th></tr></thead><tbody><tr><td>機器</td><td class="num">2.4億円</td></tr></tbody>' +
      '<tfoot><tr><td>工事</td><td>別途見積</td></tr></tfoot></table></section>',
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// 数値のセルの寄せと、その文字の左端・右端（セルの中の文の範囲）、同じ列の文の td の文字の左端。
  const measure = (text: string) =>
    canvas.getByText(text, { exact: true }).evaluate((cell) => {
      const span = (el: Element) => {
        const range = el.ownerDocument.createRange();
        range.selectNodeContents(el);
        return range.getBoundingClientRect();
      };
      const col = Array.from(cell.parentElement!.children).indexOf(cell);
      const textCell = Array.from(cell.closest("table")!.tBodies[0].rows)
        .map((row) => row.cells[col])
        .find((c) => c && c.tagName === "TD" && !c.classList.contains("num") && c.textContent);
      return {
        align: getComputedStyle(cell).textAlign,
        left: span(cell).left,
        right: span(cell).right,
        cellRight: cell.getBoundingClientRect().right - parseFloat(getComputedStyle(cell).paddingRight),
        textLeft: textCell ? span(textCell).left : null,
      };
    });
  const show = async (k: number, text: string) => {
    await filmstrip.nth(k).click();
    await expect(canvas.getByText(text, { exact: true })).toBeVisible({ timeout: 20_000 });
  };
  // 実 LLM の比較表では、3,360万円だけが列の右端に寄り、隣の B 案の列の値に見えていた。
  await show(0, "3,360万円");
  const mixed = await measure("3,360万円");
  expect(mixed.align).toBe("left");
  expect(Math.abs(mixed.left - mixed.textLeft!)).toBeLessThan(1);
  expect((await measure("8.1億円")).align).toBe("left");
  // 見出しに num が無くても、空のセルしかない数値の列と、列をまたぐセルのある表の数値の列は右寄せのまま。
  await show(1, "100億円");
  for (const text of ["100億円", "120億円"]) {
    const m = await measure(text);
    expect(m.align, text).toBe("right");
    expect(Math.abs(m.right - m.cellRight), text).toBeLessThan(1);
  }
  await show(2, "6.2億円");
  expect((await measure("6.2億円")).align).toBe("right");
  await show(3, "3,100万円");
  expect((await measure("3,100万円")).align).toBe("left");
  expect((await measure("7.2億円")).align).toBe("right");
  await show(4, "1,600坪");
  expect((await measure("1,600坪")).align).toBe("right");
  expect((await measure("3,360万円/月")).align).toBe("right");
  // 実 LLM の比較表では、見出しに num の無い「5年総額」が列の左端に、金額が右端に離れ、見出しが左の列の値の見出しに見えた。
  await show(5, "7,450万円");
  for (const [head, value] of [["5年総額", "7,450万円"], ["導入期間", "2カ月"]]) {
    const h = await measure(head);
    expect(h.align, head).toBe("right");
    expect(Math.abs(h.right - (await measure(value)).right), head).toBeLessThan(1);
  }
  expect((await measure("連携")).align).toBe("left");
  // 右に寄せた列のすぐ右の文の列は、見出しに num のある列の後ろと同じく左を広げる（右寄せの数値が次の列の文の頭に付かない）。
  const padLeft = (text: string) => canvas.getByText(text, { exact: true }).evaluate((cell) => getComputedStyle(cell).paddingLeft);
  for (const text of ["連携", "CSV"]) expect(await padLeft(text), text).toBe("32px");
  await show(6, "40名");
  expect((await measure("人数")).align).toBe("right");
  expect((await measure("備考")).align).toBe("left");
  expect((await measure("金額")).align).toBe("left");
  // 文と数値の混ざる列・列をまたぐセルのある表・見出しに num のある列の見出しは、これまでどおり。
  await show(0, "3,360万円");
  expect((await measure("A案 品川")).align).toBe("left");
  await show(1, "100億円");
  expect((await measure("2024年度")).align).toBe("left");
  // DOM の 3 列目は数値だけだが、列をまたぐセルのある表なので当てない。
  expect((await measure("2025年度")).align).toBe("left");
  await show(3, "3,100万円");
  expect((await measure("C案")).align).toBe("left");
  await show(4, "1,600坪");
  expect((await measure("値")).align).toBe("left");
  // pptx: 段落の寄せ（algn）も画面と同じ。
  const xmls = await exportSlideXmls(page);
  const alignOf = (xml: string, text: string) => {
    const at = xml.indexOf(`<a:t>${text}</a:t>`);
    expect(at, text).toBeGreaterThan(0);
    const para = xml.slice(xml.lastIndexOf("<a:p>", at), at);
    const algn = /<a:pPr\b[^>]*\balgn="(\w+)"/.exec(para)?.[1];
    expect(algn, text).toBeDefined();
    return algn;
  };
  expect(alignOf(xmls[0], "3,360万円")).toBe("l");
  expect(alignOf(xmls[0], "8.1億円")).toBe("l");
  expect(alignOf(xmls[1], "100億円")).toBe("r");
  expect(alignOf(xmls[2], "6.2億円")).toBe("r");
  expect(alignOf(xmls[3], "3,100万円")).toBe("l");
  expect(alignOf(xmls[3], "7.2億円")).toBe("r");
  expect(alignOf(xmls[4], "3,360万円/月")).toBe("r");
  expect(alignOf(xmls[5], "5年総額")).toBe("r");
  expect(alignOf(xmls[5], "連携")).toBe("l");
  expect(alignOf(xmls[0], "A案 品川")).toBe("l");
  expect(alignOf(xmls[6], "人数")).toBe("r");
});

test("見出しに num の付いた列は、num の無い文のセルも数値と同じく右に寄せ（見出しに num の無い列・中央揃えのセル・列をまたぐセルのある表には当てない）、pptx にも同じ寄せで写る", async ({ page }) => {
  await openDeck(page, "num-column-text", [
    // 0: 数値の比較表の最後に文の行と、合計の行（tfoot）の文のセルがある。最後の列は見出しに num の無い文の列、
    //    乙案の列には中央揃えのセルもある。
    `<section class="layout-content"><h2>表</h2><table><thead><tr><th>項目</th><th class="num">現行</th><th class="num">甲案</th><th class="num">乙案</th><th>評価</th></tr></thead>` +
      '<tbody><tr><td>床面積</td><td class="num">5,100m²</td><td class="num">3,300m²</td><td class="num">3,900m²</td><td>可</td></tr>' +
      "<tr><td>備考</td><td>3フロア</td><td>—</td><td>倉庫付き</td><td>要再見積</td></tr>" +
      '<tr><td>駐輪場</td><td class="num">40台</td><td class="num">25台</td><td class="center">○</td><td>不足</td></tr></tbody>' +
      '<tfoot><tr><td>工期</td><td>不要</td><td class="num">4カ月</td><td>調整中</td><td>短い</td></tr></tfoot></table></section>',
    // 1: 列をまたぐセルのある表は、列の番号が DOM の位置とずれるので当てない。
    `<section class="layout-content"><h2>表</h2><table><thead><tr><th>項目</th><th class="num">丙案</th><th class="num">丁案</th></tr></thead>` +
      '<tbody><tr><td>床面積</td><td class="num">2,700m²</td><td class="num">2,900m²</td></tr>' +
      '<tr><td colspan="2">丙案の注記</td><td>要確認</td></tr><tr><td>特記</td><td>眺望</td><td>駐車場</td></tr></tbody></table></section>',
    // 2: thead の無い表（見出しの行を th で書く）。見出しに num の付いた列の文のセルは右に寄せる。
    `<section class="layout-content"><h2>表</h2><table><tbody><tr><th>費目</th><th class="num">金額</th></tr>` +
      '<tr><td>内装</td><td class="num">8.4億円</td></tr><tr><td>移設</td><td>見積中</td></tr></tbody></table></section>',
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// セルの寄せと、その文字の右端（セルの中の文の範囲）。
  const measure = (text: string) =>
    canvas.getByText(text, { exact: true }).evaluate((cell) => {
      const range = cell.ownerDocument.createRange();
      range.selectNodeContents(cell);
      return { align: getComputedStyle(cell).textAlign, right: range.getBoundingClientRect().right };
    });
  // 実 LLM の比較表では、右寄せの数値の下で文の行だけが列の左端に寄り、左の列の値に見えた。
  await filmstrip.nth(0).click();
  await expect(canvas.getByText("3フロア", { exact: true })).toBeVisible({ timeout: 20_000 });
  for (const [text, num] of [["3フロア", "5,100m²"], ["—", "3,300m²"], ["倉庫付き", "3,900m²"], ["不要", "5,100m²"], ["調整中", "3,900m²"]]) {
    const m = await measure(text);
    expect(m.align, text).toBe("right");
    expect(Math.abs(m.right - (await measure(num)).right), text).toBeLessThan(1);
  }
  // 先頭の列と、見出しに num の無い列の文は左のまま。中央揃えのセルは中央のまま。
  for (const text of ["備考", "可", "要再見積", "短い"]) expect((await measure(text)).align, text).toBe("left");
  expect((await measure("○")).align).toBe("center");
  await filmstrip.nth(1).click();
  await expect(canvas.getByText("眺望", { exact: true })).toBeVisible({ timeout: 20_000 });
  for (const text of ["眺望", "駐車場", "要確認"]) expect((await measure(text)).align, text).toBe("left");
  await filmstrip.nth(2).click();
  await expect(canvas.getByText("見積中", { exact: true })).toBeVisible({ timeout: 20_000 });
  const pending = await measure("見積中");
  expect(pending.align).toBe("right");
  expect(Math.abs(pending.right - (await measure("8.4億円")).right)).toBeLessThan(1);
  // pptx: 段落の寄せ（algn）も画面と同じ。
  const xmls = await exportSlideXmls(page);
  const alignOf = (xml: string, text: string) => {
    const at = xml.indexOf(`<a:t>${text}</a:t>`);
    expect(at, text).toBeGreaterThan(0);
    const para = xml.slice(xml.lastIndexOf("<a:p>", at), at);
    const algn = /<a:pPr\b[^>]*\balgn="(\w+)"/.exec(para)?.[1];
    expect(algn, text).toBeDefined();
    return algn;
  };
  for (const text of ["3フロア", "倉庫付き", "不要", "調整中"]) expect(alignOf(xmls[0], text), text).toBe("r");
  for (const text of ["備考", "要再見積", "短い"]) expect(alignOf(xmls[0], text), text).toBe("l");
  expect(alignOf(xmls[0], "○")).toBe("ctr");
  for (const text of ["眺望", "駐車場"]) expect(alignOf(xmls[1], text), text).toBe("l");
  expect(alignOf(xmls[2], "見積中")).toBe("r");
});

test("短い表の字を上げても結論の帯は下の余白の内側に収まり、帯との間に注記を書いた表も帯の前で広げ、文を挟んだ表は広げない", async ({ page }) => {
  const rows = (n: number) =>
    "<table><thead><tr><th>観点</th><th>内容</th></tr></thead><tbody>" +
    Array.from({ length: n }, (_, i) => `<tr><td>項目${i + 1}</td><td>値</td></tr>`).join("") +
    "</tbody></table>";
  await openDeck(page, "pptx-table-font", [
    `<section class="layout-content"><h2>表</h2>${rows(4)}</section>`,
    `<section class="layout-content"><h2>表</h2>${rows(2)}<p class="footnote">出典</p><p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>表</h2>${rows(2)}<p>表の後ろに続く文</p><p class="takeaway">結論の帯</p></section>`,
    // 見出し・帯が長く、字を二段上げると帯が下の余白に届く表（帯の上の間 48px まで見積もって一段に留める）。
    `<section class="layout-content"><h2>主力製品の販売が好調に推移している、社内の承認フローに合わせる、月額の費用が高い、売上高は前年比で12%増加した、Cloud API の応答時間は 120ms</h2><table><tbody><tr><td>拡張性</td><td>現場の負担が少ない、初期費用は抑えられるが、Kubernetes 上で動かす</td></tr><tr><td>導入実績</td><td>来期の予算に計上する、現場の負担が少ない、運用の手間が大きく減る、売上高は前年比で12%増加した</td></tr><tr><td>セキュリティ</td><td>初期費用は抑えられるが、主力製品の販売が好調に推移している</td></tr><tr><td>サポート</td><td>解約率は2.1%で横ばい</td></tr></tbody></table><p class="takeaway">月額の費用が高い、初期費用は抑えられるが、サポート体制が整っている、Cloud API の応答時間は 120ms、社内の承認フローに合わせる</p></section>`,
    `<section class="layout-content"><h2>表</h2>${rows(4)}<p class="footnote">出典: 社内の販売管理システムから集計した各地域の受注と出荷の記録（2026 年 12 月末時点・税抜・返品と値引きを控除した後の金額）。地域の区分は 2026 年度の組織に合わせて組み替えた。代理店経由の販売は代理店からの報告をもとに計上している。</p><p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>見出し</h2><p class="lead">導入文</p><p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>表</h2>${rows(2)}<p class="footnote">注1</p><p class="footnote">注2</p><p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>段組</h2><div class="cols"><div><h3>段1</h3><p>文</p></div><div><h3>段2</h3><p>文</p></div></div><p class="footnote">出典</p><p class="takeaway">結論の帯</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  const box = (sel: string) =>
    canvas.locator(sel).evaluate((el) => {
      const s = el.closest("section")!.getBoundingClientRect();
      const r = el.getBoundingClientRect();
      const k = s.height / 720;
      return { height: r.height / k, bottom: (r.bottom - s.top) / k, size: getComputedStyle(el.querySelector("td") ?? el).fontSize };
    });
  // 4 行の短い表も行を広げて（上限 360px）字を二段上げる。
  await expect(canvas.locator("td")).toHaveCount(8, { timeout: 20_000 });
  const four = await box("table");
  expect(four.size).toBe("20px");
  expect(four.height).toBeGreaterThan(300);
  // 注記は下端に別に置くので、表と帯の間に書いても帯は表のすぐ下に来る。帯の前の表として行を広げ（2 行は上限 220px）、
  // 字を二段上げ、帯の上を 48px あける。帯は注記より上に収まる（実 LLM の稟議デッキで、表が広がらず帯が表に詰まっていた）。
  await filmstrip.nth(1).click();
  await expect(canvas.locator(".footnote")).toHaveText("出典", { timeout: 20_000 });
  // 注記は映しても読める 14px にする（12px では読めなかった）。
  expect(await canvas.locator(".footnote").evaluate((el) => getComputedStyle(el).fontSize)).toBe("14px");
  const noted = await box("table");
  expect(noted.size).toBe("20px");
  expect(noted.height).toBeGreaterThan(200);
  expect(noted.height).toBeLessThanOrEqual(221);
  const band = await canvas.locator(".takeaway").evaluate((el) => {
    const s = el.closest("section")!.getBoundingClientRect();
    const k = s.height / 720;
    const y = (e: Element, edge: "top" | "bottom") => (e.getBoundingClientRect()[edge] - s.top) / k;
    const doc = el.ownerDocument;
    return { gap: y(el, "top") - y(doc.querySelector("table")!, "bottom"), bottom: y(el, "bottom"), footnote: y(doc.querySelector(".footnote")!, "top") };
  });
  expect(band.gap).toBeGreaterThanOrEqual(47);
  expect(band.bottom).toBeLessThan(band.footnote);
  // 表と帯の間に文があると、表は本文の最後でも帯の直前でもないので、広げず字も上げない。
  await filmstrip.nth(2).click();
  await expect(canvas.getByText("表の後ろに続く文")).toBeVisible({ timeout: 20_000 });
  expect((await box("table")).size).toBe("16px");
  // 帯まで含めて見積もり、二段では収まらないので一段（18px）に留める。帯は下の余白（72px）に入らない。
  await filmstrip.nth(3).click();
  await expect(canvas.locator("td")).toHaveCount(8, { timeout: 20_000 });
  expect((await box("table")).size).toBe("18px");
  expect((await box(".takeaway")).bottom).toBeLessThanOrEqual(720 - 72 - 8);
  /// 帯の上の間（直前の部品の下端から）・帯の下端・注記の上端と下端（720 を基準にした px）。
  const around = (prev: string) =>
    canvas.locator(".takeaway").evaluate((el, prevSel) => {
      const s = el.closest("section")!.getBoundingClientRect();
      const k = s.height / 720;
      const y = (e: Element, edge: "top" | "bottom") => (e.getBoundingClientRect()[edge] - s.top) / k;
      const notes = [...el.ownerDocument.querySelectorAll(".footnote")];
      return {
        gap: y(el, "top") - y(el.ownerDocument.querySelector(prevSel)!, "bottom"),
        bottom: y(el, "bottom"),
        notes: notes.map((n) => ({ top: y(n, "top"), bottom: y(n, "bottom") })),
      };
    }, prev);
  // 2 行の注記を挟んでも、注記は下端（下から 56px）に置いたままで、帯の前で広げた表と帯は注記より上に収まる（注記に帯の間の
  // 48px を当てると、注記が浮いて帯に重なった）。
  await filmstrip.nth(4).click();
  // 前のスライドも td が 8 つなので、切り替わったことはこのスライドだけにある注記の文で待つ。
  await expect(canvas.getByText(/代理店経由の販売/)).toBeVisible({ timeout: 20_000 });
  const twoLine = await around("table");
  expect(twoLine.notes[0].bottom).toBeGreaterThan(720 - 56 - 2);
  expect(twoLine.notes[0].bottom - twoLine.notes[0].top).toBeGreaterThan(30);
  // 14px でも 2 行に収まる注記（3 行に折り返すと、2 行の注記を確かめられない）。
  expect(twoLine.notes[0].bottom - twoLine.notes[0].top).toBeLessThan(50);
  expect(twoLine.bottom).toBeLessThan(twoLine.notes[0].top);
  expect(twoLine.gap).toBeGreaterThanOrEqual(47);
  // 注記の無いスライドの導入文の下の間は、従来どおり 32px（帯の前の 48px の規則が導入文の規則に勝たない）。
  await filmstrip.nth(5).click();
  await expect(canvas.getByText("導入文")).toBeVisible({ timeout: 20_000 });
  expect(Math.round((await around(".lead")).gap)).toBe(32);
  // 注記が 2 つ続くと帯の前の部品として扱わないので、表を広げず字も上げない（見積もりと描画をそろえる）。
  await filmstrip.nth(6).click();
  await expect(canvas.getByText("注2")).toBeVisible({ timeout: 20_000 });
  expect((await box("table")).size).toBe("16px");
  // 段組も、注記を挟んだ帯との間を 48px あける。
  await filmstrip.nth(7).click();
  await expect(canvas.getByText("段1")).toBeVisible({ timeout: 20_000 });
  expect((await around(".cols")).gap).toBeGreaterThanOrEqual(47);
});

test("本文が短い箇条だけのスライドは箇条の字を上げ（3 項目まで・帯なしは二段、5 項目までは一段）、長い箇条・文の続く箇条は従来の大きさのまま（pptx も同じ大きさ）", async ({ page }) => {
  const long =
    "<li>既存の上位 50 社に担当を専任で付け、追加発注の提案を四半期ごとに行い、提案の結果を営業会議で共有して次の提案に生かす</li>" +
    "<li>展示会で受け取った名刺を 3 日以内に電話でフォローし、商談化率を上げ、フォローの結果を顧客管理の記録に残して担当を引き継ぐ</li>" +
    "<li>Web の問い合わせ窓口を一本化し、返信を当日中にそろえ、よくある質問を毎月見直して答えを窓口の担当全員で同じにする</li>" +
    "<li>失注した案件の理由を毎月集計し、価格と納期の条件を見直し、見直した条件を次の四半期の提案から当てて効果を確かめる</li>" +
    "<li>代理店経由の販売の条件を見直し、利益率の低い取引を減らし、直販に切り替える顧客を選んで担当を付け、移行の計画を作る</li>";
  // 長い片仮名の語・欧文の続く項目は、折り返しを少なく見積もりやすい。
  const kana =
    "<li>インフラストラクチャー担当を専任で付け、マーケティングオートメーションデータウェアハウスの移行問い合わせ窓口を一本化しAPI Gateway</li>" +
    "<li>展示会の名刺を四半期ごとに行うコミュニケーションプラットフォームコミュニケーションプラットフォームAPI Gateway</li>" +
    "<li>マーケティングオートメーション3 億 5,000 万円マーケティングオートメーションインフラストラクチャー四半期ごとに行うコミュニケーションプラットフォーム既存の上位顧客にKPI を 120% に3 億 5,000 万円</li>";
  await openDeck(page, "list-fit", [
    `<section class="layout-content"><h2>ご承認ください</h2><p class="lead">2 件の承認をお願いします。</p><ul><li>設備の投資 3 億円</li><li>保守の契約を 1 年</li></ul><p class="takeaway">2 件の承認をお願いします。</p></section>`,
    `<section class="layout-content"><h2>ご承認ください</h2><ul><li>設備の投資を承認する</li><li>保守の契約を延ばす</li></ul></section>`,
    `<section class="layout-content"><h2>来期の施策</h2><ul><li>既存の上位顧客に担当を付ける</li><li>展示会の名刺を 3 日以内に追う</li><li>問い合わせの窓口を一本化する</li><li>失注の理由を毎月集計する</li></ul></section>`,
    `<section class="layout-content"><h2>来期の施策</h2><ul><li>既存の上位顧客に担当を付ける</li><li>展示会の名刺を 3 日以内に追う</li></ul><p>箇条の後ろに続く文</p></section>`,
    `<section class="layout-content"><h2>主力製品の販売が好調に推移している中で、来期の重点施策と体制をこう組み替える</h2><p class="lead">既存顧客の深耕を軸に、新規の入口を足します。現場の負担が少なく、初期費用を抑えられる施策から順に始め、四半期ごとに効果を見て次の施策に進みます。</p><ul>${long}</ul><p class="takeaway">専任化は 4 月から、残りの施策は上期中に順に始め、四半期ごとに効果を見て次の施策に進む。</p></section>`,
    `<section class="layout-content"><h2>来期の施策</h2><ul>${kana}</ul><p class="footnote">出所: 営業企画部の調べ</p><p class="takeaway">失注の理由を毎月集計する</p></section>`,
    `<section class="layout-content"><h2>来期の施策</h2><ul>${kana}</ul><p class="footnote">出所: 営業企画部の調べ</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// 箇条の字の大きさ・項目の間・帯の上の間・帯の下端・注記の上端と箇条の下端の間（720 を基準にした px）。
  const look = () =>
    canvas.locator("section > ul").evaluate((ul) => {
      const s = ul.closest("section")!.getBoundingClientRect();
      const k = s.height / 720;
      const band = ul.closest("section")!.querySelector(":scope > .takeaway");
      const note = ul.closest("section")!.querySelector(":scope > .footnote");
      const items = ul.querySelectorAll("li");
      return {
        size: getComputedStyle(items[0]).fontSize,
        itemGap: items.length > 1 ? (items[1].getBoundingClientRect().top - items[0].getBoundingClientRect().bottom) / k : null,
        gap: band ? (band.getBoundingClientRect().top - ul.getBoundingClientRect().bottom) / k : null,
        bottom: band ? (band.getBoundingClientRect().bottom - s.top) / k : null,
        noteGap: band && note ? (note.getBoundingClientRect().top - band.getBoundingClientRect().bottom) / k : null,
      };
    });
  // 結論の帯の続く 2 項目の箇条は一段（22px）まで（帯の 18px の太字より大きいと結論が弱く見える）。項目の間を広げ、
  // 帯の上の間（箇条の下の余白 16px を含めて 48px）と下の余白は保つ。
  await expect(canvas.getByText("設備の投資 3 億円")).toBeVisible({ timeout: 20_000 });
  const two = await look();
  expect(two.size).toBe("22px");
  expect(two.itemGap).toBeGreaterThanOrEqual(11);
  expect(two.gap).toBeGreaterThanOrEqual(47);
  expect(two.bottom).toBeLessThanOrEqual(720 - 72);
  // エディタが箇条をなぞった・選んだときに付ける一時的なクラス（gjs-）が付いても、字の大きさは戻らない。目次など
  // クラスの付いた箇条は、選ばれても上げない。
  const withClass = (cls: string) =>
    canvas.locator("section > ul").evaluate((ul, c) => {
      const before = ul.getAttribute("class");
      ul.setAttribute("class", c);
      const size = getComputedStyle(ul.querySelector("li")!).fontSize;
      if (before === null) ul.removeAttribute("class");
      else ul.setAttribute("class", before);
      return size;
    }, cls);
  expect(await withClass("gjs-selected gjs-hovered")).toBe("22px");
  expect(await withClass("other gjs-selected")).toBe("18px");
  // 帯の無い 2 項目の箇条は二段（24px）に上げる。
  await filmstrip.nth(1).click();
  await expect(canvas.getByText("保守の契約を延ばす")).toBeVisible({ timeout: 20_000 });
  expect((await look()).size).toBe("24px");
  // 4 項目は一段（22px）まで（4〜5 項目を 24px にすると詰まった重い面になる）。
  await filmstrip.nth(2).click();
  await expect(canvas.getByText("失注の理由を毎月集計する")).toBeVisible({ timeout: 20_000 });
  expect((await look()).size).toBe("22px");
  // 箇条の後ろに文が続くと、本文が箇条だけではないので上げない。
  await filmstrip.nth(3).click();
  await expect(canvas.getByText("箇条の後ろに続く文")).toBeVisible({ timeout: 20_000 });
  expect((await look()).size).toBe("18px");
  // 一段上げると下の余白に届く長い箇条は従来の大きさのまま。帯は下の余白の内側に収まる。
  await filmstrip.nth(4).click();
  await expect(canvas.getByText(/代理店経由の販売の条件/)).toBeVisible({ timeout: 20_000 });
  const longer = await look();
  expect(longer.size).toBe("18px");
  expect(longer.bottom).toBeLessThanOrEqual(720 - 72);
  // 長い片仮名の語の箇条と注記があっても、帯の上の間は縮まず、帯は注記に重ならない。
  await filmstrip.nth(5).click();
  await expect(canvas.getByText(/展示会の名刺を四半期ごとに/)).toBeVisible({ timeout: 20_000 });
  const kanaLook = await look();
  expect(kanaLook.gap).toBeGreaterThanOrEqual(47);
  expect(kanaLook.noteGap).toBeGreaterThan(0);
  // 帯が無く字を上げても、箇条の下端は注記に届かない。
  // 6 枚目と箇条・注記が同じなので、帯の無い 7 枚目に切り替わったことを 1 つのセレクタで待ち、注記は箇条と同じ section から取る。
  await filmstrip.nth(6).click();
  await expect(canvas.locator("section:not(:has(> .takeaway)) > .footnote")).toBeVisible({ timeout: 20_000 });
  const clear = await canvas.locator("section:not(:has(> .takeaway)) > ul").evaluate((ul) => {
    const section = ul.closest("section")!;
    const k = section.getBoundingClientRect().height / 720;
    const note = section.querySelector(":scope > .footnote")!.getBoundingClientRect();
    return (note.top - ul.getBoundingClientRect().bottom) / k;
  });
  expect(clear).toBeGreaterThanOrEqual(8);

  // pptx も同じ大きさ（24px = 18pt、22px = 16.5pt、18px = 13.5pt）で写る。
  const xmls = await exportSlideXmls(page);
  const size = (xml: string, text: string) =>
    Number(new RegExp(`<a:rPr[^>]*\\bsz="(\\d+)"[^>]*>(?:(?!</a:r>).)*?<a:t>${text}`, "s").exec(xml)?.[1]);
  expect(size(xmls[0], "設備の投資")).toBe(1650);
  expect(size(xmls[1], "設備の投資を")).toBe(1800);
  expect(size(xmls[2], "既存の上位顧客")).toBe(1650);
  expect(size(xmls[4], "既存の上位 50 社")).toBe(1350);
});

test("合計の行が年度の列をまたぐ短い表は、年度の列を等分して字を上げ、2 行の表は行を広げすぎない", async ({ page }) => {
  const head = '<table><thead><tr><th>項目</th><th class="num">1年目</th><th class="num">2年目</th><th class="num">3年目</th></tr></thead><tbody>';
  const year = (name: string, a: string, b: string, c: string) =>
    `<tr><td>${name}</td><td class="num">${a}</td><td class="num">${b}</td><td class="num">${c}</td></tr>`;
  const total = '<tr class="total"><td>3年投資合計</td><td class="num" colspan="3">18億円</td></tr>';
  await openDeck(page, "table-span", [
    `<section class="layout-content"><h2>投資は年々絞る</h2>${head}${year("投資額", "8億円", "6億円", "4億円")}${total}</tbody></table><p class="takeaway">投資の段階ごとに点検する。</p></section>`,
    `<section class="layout-content"><h2>投資と効果</h2>${head}${year("投資額", "8億円", "6億円", "4億円")}${year("年間効果", "1億円", "5億円", "12億円")}${total}</tbody></table></section>`,
    // 項目と金額だけの内訳表は、従来どおり項目の列を広く取る。
    `<section class="layout-content"><h2>内訳</h2><table><tbody><tr><td>開発</td><td class="num">1.8億円</td></tr><tr><td>マーケティング</td><td class="num">1.2億円</td></tr><tr class="total"><td>合計</td><td class="num">3.0億円</td></tr></tbody></table></section>`,
    // 見出しの行で項目を 2 列にまたがせた内訳表も、項目の列を広く取る（列の幅は先頭の行で決まる）。
    `<section class="layout-content"><h2>費目の内訳</h2><table><thead><tr><th colspan="2">項目</th><th class="num">金額</th></tr></thead><tbody><tr><td>開発</td><td>人件費</td><td class="num">1.2億円</td></tr><tr><td>開発</td><td>外注費</td><td class="num">0.6億円</td></tr><tr class="total"><td colspan="2">合計</td><td class="num">1.8億円</td></tr></tbody></table></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// 表の高さ・先頭の列の幅の割合・本文のセルの字の大きさ。
  const table = () =>
    canvas.locator("table").evaluate((el) => {
      const s = el.closest("section")!.getBoundingClientRect();
      const r = el.getBoundingClientRect();
      const first = el.querySelector("tbody td")!.getBoundingClientRect();
      return { height: r.height / (s.height / 720), first: first.width / r.width, size: getComputedStyle(el.querySelector("tbody td")!).fontSize };
    });
  // 2 行の表: 合計の行が 2 セルでも項目の列は広げない（年度の列が右端に詰まっていた）。行は 220px までしか広げず
  // （300px まで広げると 1 行が 120px ほどになった）、列をまたぐ合計の行があっても字を上げる。
  await expect(canvas.locator("td")).toHaveCount(6, { timeout: 20_000 });
  const two = await table();
  expect(two.first).toBeLessThan(0.4);
  expect(two.height).toBeLessThanOrEqual(221);
  expect(two.size).toBe("20px");
  // 3 行の表も同じく年度の列を等分し、字を上げる。
  await filmstrip.nth(1).click();
  await expect(canvas.locator("td")).toHaveCount(10, { timeout: 20_000 });
  const three = await table();
  expect(three.first).toBeLessThan(0.4);
  expect(three.size).toBe("20px");
  // 項目と金額だけの表は項目の列を 68% に取る。
  await filmstrip.nth(2).click();
  await expect(canvas.locator("td", { hasText: "マーケティング" })).toHaveCount(1, { timeout: 20_000 });
  expect((await table()).first).toBeGreaterThan(0.6);
  // 見出しの行で項目をまたがせた表は、またいだ 2 列で 68% を分ける（3 セルの本文の行があっても 26% に戻さない）。
  await filmstrip.nth(3).click();
  await expect(canvas.locator("td", { hasText: "外注費" })).toHaveCount(1, { timeout: 20_000 });
  expect((await table()).first).toBeGreaterThan(0.3);
});

test("期限・連絡先のように文の短い列のある表は、長い文の列に幅を回し、行の見出しが短い表・数値の列のある表は従来の幅のまま（pptx も同じ幅）", async ({
  page,
}) => {
  const asks = (rows: [string, string, string][]) =>
    "<table><thead><tr><th>お願い</th><th>期限</th><th>連絡先</th></tr></thead><tbody>" +
    rows.map(([a, b, c]) => `<tr><td>${a}</td><td>${b}</td><td>${c}</td></tr>`).join("") +
    "</tbody></table>";
  await openDeck(page, "table-narrow", [
    `<section class="layout-content"><h2>各店へのお願い</h2>${asks([
      ["各店：棚卸の担当者2名を出し、新しい端末の操作説明会に参加させる", "9月末まで", "事務局"],
      ["旧端末の返却品をまとめ、回収の日に引き渡せるよう準備する", "10月15日まで", "事務局"],
      ["新しい端末で初回の棚卸を行い、差異の一覧を提出する", "11月末まで", "事務局"],
    ])}</section>`,
    // 行の見出しが短い表は、行の見出しの列を詰めない（従来の 26% のまま。列の幅を中身に合わせても 1 行に収まらない長さにする）。
    `<section class="layout-content"><h2>工程ごとの作業</h2><table><thead><tr><th>工程</th><th>作業の中身</th><th>期限</th></tr></thead><tbody><tr><td>準備</td><td>各店で担当者を決め、新しい端末の操作説明会に参加させ、旧端末の返却品を種類ごとにまとめて回収の日まで保管する</td><td>9月末</td></tr><tr><td>切替</td><td>新しい端末で初回の棚卸を行い、差異の一覧を事務局に提出する</td><td>11月末</td></tr></tbody></table></section>`,
    // 数値の列のある表は、列の幅を従来どおり決める（列の幅を中身に合わせても 1 行に収まらない長さにする）。
    `<section class="layout-content"><h2>費用の内訳</h2><table><thead><tr><th>費目</th><th class="num">金額</th><th>備考</th></tr></thead><tbody><tr><td>端末の購入と各店への配送・設置・初期設定・旧端末の回収と廃棄・操作説明会の開催にかかる費用の合計</td><td class="num">1,200万円</td><td>一括</td></tr><tr><td>保守</td><td class="num">80万円</td><td>年額</td></tr></tbody></table></section>`,
    // 挿入したばかりの空の列のある表は詰めない（空の列がつかめないほど細くなる）。
    `<section class="layout-content"><h2>空の列</h2><table><thead><tr><th>お願い</th><th>期限</th><th></th></tr></thead><tbody><tr><td>各店：棚卸の担当者2名を出し、新しい端末の操作説明会に参加させる</td><td>9月末まで</td><td></td></tr><tr><td>返却品をまとめ、回収の日に引き渡す</td><td>10月15日まで</td><td></td></tr></tbody></table></section>`,
    // 改行（br）で分けただけで、どの列も折り返さない表は詰めない。
    `<section class="layout-content"><h2>改行</h2>${asks([
      ["返却品をまとめる<br>回収の日に引き渡す", "10月15日まで", "事務局"],
      ["初回の棚卸を行う", "11月末まで", "事務局"],
    ])}</section>`,
    // tag の入った表は 1 行の幅を見積もれないので詰めない。
    `<section class="layout-content"><h2>状況</h2><table><thead><tr><th>作業</th><th>端末</th><th>返却</th></tr></thead><tbody>${[1, 2, 3, 4, 5, 6]
      .map(() => '<tr><td>新しい端末の操作説明会に参加させ、返却品をまとめる</td><td><span class="tag">確認待ち</span></td><td><span class="tag">確認待ち</span></td></tr>')
      .join("")}</tbody></table></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  const thumb = (n: number) => page.frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  /// 表の列の幅の割合と、先頭の列の本文のセルの行数。表がスライドの下端から 24px 以上内側にあるか。
  const cols = (frame: FrameLocator = canvas) =>
    frame.locator("table").evaluate((el) => {
      const table = el.getBoundingClientRect().width;
      const cells = Array.from(el.querySelectorAll("tbody tr:first-child > td"));
      // 行は残りの高さへ広がるので、セルの高さではなく文の行の矩形の上端の数で行数を数える。
      const range = document.createRange();
      range.selectNodeContents(cells[0]);
      const tops = new Set(Array.from(range.getClientRects()).map((r) => Math.round(r.top)));
      const slide = el.closest("section")?.getBoundingClientRect();
      return {
        widths: cells.map((c) => c.getBoundingClientRect().width / table),
        firstLines: tops.size,
        narrow: el.closest("[data-tnarrow]")?.getAttribute("data-tnarrow") ?? null,
        inside: !!slide && slide.bottom - el.getBoundingClientRect().bottom >= (24 * slide.height) / 720,
      };
    });
  await expect(canvas.locator("td", { hasText: "差異の一覧を提出する" })).toHaveCount(1, { timeout: 20_000 });
  // 列の番号はスライドを読み込んだ後にキャンバスの地へ付く。
  const narrowOf = () =>
    canvas.locator("table").evaluate((el) => el.closest("[data-tnarrow]")?.getAttribute("data-tnarrow") ?? null);
  await expect.poll(narrowOf).toBe("2 3");
  const narrowed = await cols();
  expect(narrowed.narrow).toBe("2 3");
  // お願いの列が 1 行に収まり（等分のままでは 26% の列で 3 行に折れた）、期限・連絡先の列は細い。
  expect(narrowed.widths[0]).toBeGreaterThan(0.55);
  expect(narrowed.widths[2]).toBeLessThan(0.15);
  expect(narrowed.firstLines).toBe(1);
  // 列を詰めて字を大きくしても、表はスライドの下端からはみ出さない。
  expect(narrowed.inside).toBe(true);
  // 一覧（閲覧・発表と同じ描画）でも同じ列を詰める。
  const listed = await cols(thumb(0));
  expect(listed.narrow).toBe("2 3");
  expect(listed.widths[0]).toBeGreaterThan(0.55);
  // 期限は折り返さない。
  const deadline = await canvas.locator("td", { hasText: "10月15日まで" }).evaluate((el) => getComputedStyle(el).whiteSpace);
  expect(deadline).toBe("nowrap");
  // 行の見出しが短い表は詰めない。
  await filmstrip.nth(1).click();
  await expect(canvas.locator("td", { hasText: "準備" })).toHaveCount(1, { timeout: 20_000 });
  await expect.poll(narrowOf).toBeNull();
  const header = await cols();
  expect(header.widths[0]).toBeGreaterThan(0.24);
  expect(header.widths[0]).toBeLessThan(0.28);
  // 数値の列のある表も従来どおり。
  await filmstrip.nth(2).click();
  await expect(canvas.locator("td", { hasText: "保守" })).toHaveCount(1, { timeout: 20_000 });
  await expect.poll(narrowOf).toBeNull();
  // 空の列のある表は詰めない。
  await filmstrip.nth(3).click();
  await expect(canvas.locator("td", { hasText: "回収の日に引き渡す" })).toHaveCount(1, { timeout: 20_000 });
  await expect.poll(narrowOf).toBeNull();
  const empty = await cols();
  expect(empty.widths[2]).toBeGreaterThan(0.2);
  // 改行で分けただけの表は詰めない。
  await filmstrip.nth(4).click();
  await expect(canvas.locator("td", { hasText: "初回の棚卸を行う" })).toHaveCount(1, { timeout: 20_000 });
  await expect.poll(narrowOf).toBeNull();
  // tag の入った表は詰めず、はみ出さない。
  await filmstrip.nth(5).click();
  await expect(canvas.locator(".tag")).toHaveCount(12, { timeout: 20_000 });
  await expect.poll(narrowOf).toBeNull();
  const tagged = await cols();
  expect(tagged.inside).toBe(true);
  // pptx の列の幅も描画面と同じ割合にする（1 枚目の表）。折り返さない列には、PowerPoint の字の幅の違いで折れないよう余裕を足す。
  const xml = (await exportSlideXmls(page))[0];
  const grid = Array.from(xml.matchAll(/<a:gridCol w="(\d+)"/g)).map((m) => Number(m[1]));
  expect(grid).toHaveLength(3);
  const sum = grid.reduce((a, b) => a + b, 0);
  expect(grid[0] / sum).toBeGreaterThan(0.55);
  expect(grid[2] / sum).toBeLessThan(0.15);
  expect(grid[2] / sum).toBeGreaterThan(narrowed.widths[2] * 1.04);
});

test("決まった列の幅では折り返し、列の幅を中身の長さで分ければ 1 行に収まる表は、強調の行・数値の列のある表でも列の幅を中身に合わせ、収まらない表・折り返さない表は従来の幅のまま（pptx も同じ幅）", async ({
  page,
}) => {
  await openDeck(page, "table-content-width", [
    // 強調の行の太字の期限が、等分の列では 2 行に折れる（行の見出しの列の右は大きく空く）。
    `<section class="layout-content"><h2>3 案の違い</h2><table><thead><tr><th>案</th><th>費用</th><th>体制</th><th>時期</th></tr></thead><tbody><tr><td>A 増設</td><td>設備費3.0億円</td><td>技術者3名を採用</td><td>2028年度に稼働</td></tr><tr><td>B 現状</td><td>追加費用なし</td><td>現行の4名で運営</td><td>—</td></tr><tr class="accent"><td>C 外部委託</td><td>委託費年1.4億円</td><td>委託先2社と協議中</td><td>2028年6月までに契約が必要</td></tr></tbody></table><p class="takeaway">C 案は期限までに委託先を決める必要がある。</p></section>`,
    // 文の列に数値の列が混ざる表（途中の数値の列は 16%・行の見出しの列は 20%）で、文の列が決まった列の幅では 2 行に折れる。
    `<section class="layout-content"><h2>案ごとの費用</h2><table><thead><tr><th>案</th><th>内容</th><th class="num">初期費用</th><th class="num">年額</th><th>稼働</th></tr></thead><tbody><tr class="accent"><td>A 外部ツール</td><td>問い合わせ窓口に自動応答を導入</td><td class="num">900万円</td><td class="num">700万円</td><td>2027年度上期</td></tr><tr><td>B 自社開発</td><td>社内で応答の仕組みを開発する</td><td class="num">2,600万円</td><td class="num">300万円</td><td>2028年度</td></tr></tbody></table></section>`,
    // 中身の長さで分けても 1 行に収まらない表は、決まった列の幅のまま。
    `<section class="layout-content"><h2>作業の中身</h2><table><thead><tr><th>工程</th><th>作業の中身</th><th>担当</th></tr></thead><tbody><tr><td>準備</td><td>各店で担当者を決めて新しい端末の操作説明会に参加させ、旧端末の返却品を種類ごとにまとめて回収の日まで保管する</td><td>各店</td></tr><tr><td>切替</td><td>新しい端末で初回の棚卸を行う</td><td>各店</td></tr></tbody></table></section>`,
    // どのセルも決まった列の幅で 1 行に収まる表は、決まった列の幅のまま（列の頭をそろえて見せる）。
    `<section class="layout-content"><h2>担当</h2><table><thead><tr><th>工程</th><th>担当</th><th>時期</th></tr></thead><tbody><tr><td>準備</td><td>各店</td><td>9月</td></tr><tr><td>切替</td><td>事務局</td><td>10月</td></tr></tbody></table></section>`,
    // 7 行の表は字を上げず 16px で描く。20px なら決まった列の幅で折れる文も、16px では 1 行に収まるので決まった列の幅のまま。
    `<section class="layout-content"><h2>棚卸の工程</h2><table><thead><tr><th>工程</th><th>作業</th><th>担当</th></tr></thead><tbody>${Array.from(
      { length: 7 },
      (_, i) => `<tr><td>工程${i + 1}</td><td>新しい端末で初回の棚卸を行い差異を出す</td><td>各店</td></tr>`,
    ).join("")}</tbody></table></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  const thumb = (n: number) => page.frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  const narrowOf = () =>
    canvas.locator("table").evaluate((el) => el.closest("[data-tnarrow]")?.getAttribute("data-tnarrow") ?? null);
  /// 表の列の幅の割合、どのセルにも 2 行以上に折れたものがあるか、表がスライドの下端から 24px 以上内側にあるか。
  const shape = (frame: FrameLocator = canvas) =>
    frame.locator("table").evaluate((el) => {
      const table = el.getBoundingClientRect().width;
      const lines = (cell: Element) => {
        // 行は残りの高さへ広がるので、セルの高さではなく文の行の矩形の上端の数で行数を数える。
        const range = document.createRange();
        range.selectNodeContents(cell);
        return new Set(Array.from(range.getClientRects()).map((r) => Math.round(r.top))).size;
      };
      const slide = el.closest("section")?.getBoundingClientRect();
      return {
        widths: Array.from((el as HTMLTableElement).rows[0].cells).map((c) => c.getBoundingClientRect().width / table),
        wrapped: Array.from(el.querySelectorAll("th, td")).filter((c) => lines(c) > 1).map((c) => c.textContent),
        narrow: el.closest("[data-tnarrow]")?.getAttribute("data-tnarrow") ?? null,
        inside: !!slide && slide.bottom - el.getBoundingClientRect().bottom >= (24 * slide.height) / 720,
      };
    });
  await expect(canvas.locator("td", { hasText: "委託先2社と協議中" })).toHaveCount(1, { timeout: 20_000 });
  await expect.poll(narrowOf).toBe("0");
  const accent = await shape();
  // 強調の行の期限も 1 行に収まり、短い行の見出しの列は中身に合わせて狭まる（等分の 26% では右が大きく空いた）。
  expect(accent.wrapped).toEqual([]);
  expect(accent.widths[0]).toBeLessThan(0.2);
  expect(accent.widths[3]).toBeGreaterThan(0.26);
  expect(accent.inside).toBe(true);
  // 折り返しは止めない（中身の幅で 1 行に収まるだけ）。
  const accentWrap = await canvas.locator("td", { hasText: "2028年6月までに契約が必要" }).evaluate((el) => getComputedStyle(el).whiteSpace);
  expect(accentWrap).not.toBe("nowrap");
  // 一覧（閲覧・発表と同じ描画）でも同じ幅にする。
  const listed = await shape(thumb(0));
  expect(listed.narrow).toBe("0");
  expect(listed.wrapped).toEqual([]);
  // 数値の列のある表も、文の列を 1 行に収める（数値の列の 16%・行の見出しの 20% の幅を外し、数値の列は中身に合わせて狭まる）。
  await filmstrip.nth(1).click();
  await expect(canvas.locator("td", { hasText: "B 自社開発" })).toHaveCount(1, { timeout: 20_000 });
  await expect.poll(narrowOf).toBe("0");
  const values = await shape();
  expect(values.wrapped).toEqual([]);
  expect(values.widths[3]).toBeLessThan(0.14);
  expect(values.inside).toBe(true);
  // 中身の長さで分けても収まらない表は、決まった列の幅（先頭の列 26%）のまま。
  await filmstrip.nth(2).click();
  await expect(canvas.locator("td", { hasText: "初回の棚卸を行う" })).toHaveCount(1, { timeout: 20_000 });
  await expect.poll(narrowOf).toBeNull();
  const long = await shape();
  expect(long.widths[0]).toBeGreaterThan(0.24);
  expect(long.widths[0]).toBeLessThan(0.28);
  // 折り返さない表も決まった列の幅のまま。
  await filmstrip.nth(3).click();
  await expect(canvas.locator("td", { hasText: "事務局" })).toHaveCount(1, { timeout: 20_000 });
  await expect.poll(narrowOf).toBeNull();
  const short = await shape();
  expect(short.widths[0]).toBeGreaterThan(0.24);
  expect(short.widths[0]).toBeLessThan(0.28);
  // 16px で描く表は、16px で折り返すかで決める。
  await filmstrip.nth(4).click();
  await expect(canvas.locator("td", { hasText: "工程7" })).toHaveCount(1, { timeout: 20_000 });
  await expect.poll(narrowOf).toBeNull();
  const small = await shape();
  expect(small.wrapped).toEqual([]);
  expect(small.widths[0]).toBeGreaterThan(0.24);
  expect(small.widths[0]).toBeLessThan(0.28);
  // pptx の列の幅も描画面と同じ割合にする（1 枚目の表）。
  const xml = (await exportSlideXmls(page))[0];
  const grid = Array.from(xml.matchAll(/<a:gridCol w="(\d+)"/g)).map((m) => Number(m[1]));
  expect(grid).toHaveLength(4);
  const sum = grid.reduce((a, b) => a + b, 0);
  grid.forEach((w, i) => expect(Math.abs(w / sum - accent.widths[i])).toBeLessThan(0.02));
});

test("「あり」「なし」のような短い文の列の右に数値の列が続く、値の短い比較表は値を中央にそろえて値の列を等分し、長い値・桁の違う数値・文の列が数値の列の右にだけある表は従来のまま（pptx も同じ寄せ・幅）", async ({
  page,
}) => {
  const compare = (price: [string, string, string], alert: [string, string, string]) =>
    `<table><thead><tr><th>製品</th><th class="num">月額/人</th><th>残業アラート</th><th class="num">給与連携</th></tr></thead><tbody>` +
    `<tr class="accent"><td>勤怠クラウド Pro</td><td class="num">${price[0]}</td><td>${alert[0]}</td><td class="num">5社</td></tr>` +
    `<tr><td>A社</td><td class="num">${price[1]}</td><td>${alert[1]}</td><td class="num">—</td></tr>` +
    `<tr><td>B社</td><td class="num">${price[2]}</td><td>${alert[2]}</td><td class="num">2社</td></tr></tbody></table>`;
  await openDeck(page, "table-center", [
    `<section class="layout-content"><h2>アラートと連携の数で比べる</h2>${compare(["400円", "300円", "500円"], ["あり", "なし", "—"])}</section>`,
    // 値の長い表（7 字）は中央にそろえない。
    `<section class="layout-content"><h2>値の長い表</h2>${compare(["400円", "300円", "500円"], ["上限の前に通知", "なし", "—"])}</section>`,
    // 桁の違う数値の列のある表は中央にそろえない（位がずれる）。
    `<section class="layout-content"><h2>桁の違う表</h2>${compare(["400円", "1,200円", "500円"], ["あり", "なし", "—"])}</section>`,
    // 文の列が数値の列の右にだけある表は、間が空かないので従来のまま。
    `<section class="layout-content"><h2>数値の後ろの文</h2><table><thead><tr><th>製品</th><th class="num">月額/人</th><th>アラート</th></tr></thead><tbody><tr><td>勤怠クラウド Pro</td><td class="num">400円</td><td>あり</td></tr><tr><td>A社</td><td class="num">300円</td><td>なし</td></tr></tbody></table></section>`,
    // 見出しの行の無い表は、先頭の行も値として見る（先頭の行の長い値・桁の違う数値で中央にそろえない）。
    `<section class="layout-content"><h2>見出しの無い表</h2><table><tbody><tr><td>A社</td><td>上限の前に通知</td><td class="num">1,200円</td></tr><tr><td>B社</td><td>なし</td><td class="num">300円</td></tr><tr><td>C社</td><td>あり</td><td class="num">500円</td></tr></tbody></table></section>`,
    // 空の列は数値の列と見ない（文だけの表を中央にそろえない）。
    `<section class="layout-content"><h2>空の列</h2><table><thead><tr><th>製品</th><th>残業アラート</th><th>備考</th></tr></thead><tbody><tr><td>勤怠クラウド Pro</td><td>あり</td><td></td></tr><tr><td>A社</td><td>なし</td><td></td></tr></tbody></table></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  const thumb = (n: number) => page.frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  /// 本文の 1 行目のセルの幅の割合と寄せ、見出しのセルの寄せ。
  const shape = (frame: FrameLocator = canvas) =>
    frame.locator("table").evaluate((el) => {
      const table = el.getBoundingClientRect().width;
      const cells = Array.from(el.querySelectorAll("tbody tr:first-child > td"));
      return {
        widths: cells.map((c) => c.getBoundingClientRect().width / table),
        align: cells.map((c) => getComputedStyle(c).textAlign),
        head: Array.from(el.querySelectorAll("thead th")).map((c) => getComputedStyle(c).textAlign),
        center: !!el.closest("[data-tcenter]"),
      };
    });
  const centerOf = () => canvas.locator("table").evaluate((el) => !!el.closest("[data-tcenter]"));
  await expect(canvas.locator("td", { hasText: "勤怠クラウド Pro" })).toHaveCount(1, { timeout: 20_000 });
  // 中央にそろえるかはスライドを読み込んだ後にキャンバスの地へ付く。
  await expect.poll(centerOf).toBe(true);
  const centered = await shape();
  // 行の見出しは左のまま、値（本文・見出し）は中央。
  expect(centered.align).toEqual(["left", "center", "center", "center"]);
  expect(centered.head).toEqual(["left", "center", "center", "center"]);
  // 値の列は等分する（途中の数値の列を 16% に細めない）。
  for (const w of centered.widths.slice(2)) expect(Math.abs(w - centered.widths[1])).toBeLessThan(0.01);
  // 一覧（閲覧・発表と同じ描画）でも同じ。
  const listed = await shape(thumb(0));
  expect(listed.center).toBe(true);
  expect(listed.align).toEqual(centered.align);
  for (const [i, w] of listed.widths.entries()) expect(Math.abs(w - centered.widths[i])).toBeLessThan(0.01);
  // 値の長い表・桁の違う表・文の列が数値の列の右にだけある表は従来のまま（数値は右、文は左）。
  for (const [n, heading] of [
    [1, "値の長い表"],
    [2, "桁の違う表"],
    [3, "数値の後ろの文"],
  ] as const) {
    await filmstrip.nth(n).click();
    await expect(canvas.locator("h2", { hasText: heading })).toHaveCount(1, { timeout: 20_000 });
    await expect.poll(centerOf).toBe(false);
    const plain = await shape();
    expect(plain.align[1]).toBe("right");
    expect(plain.align[2]).toBe("left");
    expect(plain.widths[1]).toBeLessThan(plain.widths[2] - 0.05);
  }
  // 見出しの行の無い表・空の列のある表も中央にそろえない（文は左のまま）。
  for (const [n, heading] of [
    [4, "見出しの無い表"],
    [5, "空の列"],
  ] as const) {
    await filmstrip.nth(n).click();
    await expect(canvas.locator("h2", { hasText: heading })).toHaveCount(1, { timeout: 20_000 });
    await expect.poll(centerOf).toBe(false);
    expect((await shape()).align[1]).toBe("left");
  }
  // pptx: 段落の寄せ（algn）と列の幅も描画面と同じ。
  const xmls = await exportSlideXmls(page);
  const alignOf = (xml: string, text: string) => {
    const at = xml.indexOf(`<a:t>${text}</a:t>`);
    expect(at, text).toBeGreaterThan(0);
    const para = xml.slice(xml.lastIndexOf("<a:p>", at), at);
    return /<a:pPr\b[^>]*\balgn="(\w+)"/.exec(para)?.[1] ?? "l";
  };
  expect(alignOf(xmls[0], "勤怠クラウド Pro")).toBe("l");
  for (const text of ["400円", "あり", "5社", "給与連携"]) expect(alignOf(xmls[0], text)).toBe("ctr");
  expect(alignOf(xmls[1], "上限の前に通知")).toBe("l");
  expect(alignOf(xmls[1], "400円")).toBe("r");
  const grid = Array.from(xmls[0].matchAll(/<a:gridCol w="(\d+)"/g)).map((m) => Number(m[1]));
  expect(grid).toHaveLength(4);
  const sum = grid.reduce((a, b) => a + b, 0);
  grid.forEach((w, i) => expect(Math.abs(w / sum - centered.widths[i])).toBeLessThan(0.02));
});

test("2〜4 行の横棒は、本文の最後か結論の帯の前なら残りの高さへ行を広げて棒を太く・値を大きくし、1 行・5 行以上・2 つ並べた横棒や後ろに本文が続く横棒は従来のまま", async ({
  page,
}) => {
  const hbars = (rows: [string, number, string][]) =>
    '<div class="hbars">' +
    rows.map(([label, w, value]) => `<div class="hbar"><p class="hbar-label">${label}</p><div class="hbar-fill w-${w}"></div><p class="hbar-value">${value}</p></div>`).join("") +
    "</div>";
  const three = hbars([
    ["関東", 100, '21.4<span class="unit">億円</span>'],
    ["関西", 62, '13.3<span class="unit">億円</span>'],
    ["九州", 39, '8.3<span class="unit">億円</span>'],
  ]);
  const longLabels = hbars([
    ["首都圏（東京・神奈川・千葉・埼玉）の法人向け直販チャネルと、オンラインストア経由の個人向け販売の合計（前年度比較・税抜）", 100, '21.4<span class="unit">億円</span>'],
    ["近畿圏（大阪・京都・兵庫・奈良・滋賀・和歌山）の代理店経由の販売チャネルと、直販の合計（前年度比較・税抜）", 62, '13.3<span class="unit">億円</span>'],
    ["九州・沖縄の地場パートナー経由の中小企業向けチャネルと、直販営業の合計（前年度比較・税抜）", 39, '8.3<span class="unit">億円</span>'],
  ]);
  await openDeck(page, "slides-hbars-fill", [
    `<section class="layout-content"><h2>主要 3 地域の売上</h2>${three}</section>`,
    `<section class="layout-content"><h2>導入前後の処理時間</h2>${hbars([
      ["導入前", 100, '12<span class="unit">分</span>'],
      ["導入後", 42, '5<span class="unit">分</span>'],
    ])}<p class="takeaway">処理時間は半分以下になった。</p></section>`,
    `<section class="layout-content"><h2>地域別の売上</h2>${longLabels}<p class="takeaway">九州の発注見直しの要因を洗い出す。</p></section>`,
    `<section class="layout-content"><h2>地域別の売上</h2><p>関東は新規の大口顧客が寄与した。九州は主要顧客 2 社の発注見直しが響いた。</p><ul><li>関東: 大口 3 社</li><li>関西: 前年並み</li><li>九州: 2 社が発注見直し</li></ul>${three}<p class="takeaway">九州は主要 2 社の発注見直しの要因を 1 月までに洗い出し、第 4 四半期の提案に反映する。関西は代理店向けの販促を継続し、下期の持ち直しを確実にする。</p><p class="footnote">出典: 販売管理システム（12 月末時点）</p></section>`,
    `<section class="layout-content"><h2>地域別の売上</h2><p>関東は新規の大口顧客が寄与した。九州は主要顧客 2 社の発注見直しが響いた。</p><ul><li>関東: 大口 3 社</li><li>九州: 2 社が発注見直し</li></ul>${hbars([
      ["関東", 100, '21.4<span class="unit">億円</span>'],
      ["近畿圏（大阪・京都・兵庫）の代理店経由の販売チャネル", 62, '13.3<span class="unit">億円</span>'],
      ["九州", 39, '8.3<span class="unit">億円</span>'],
    ])}<p class="takeaway">九州は主要 2 社の発注見直しの要因を 1 月までに洗い出し、第 4 四半期の提案に反映する。関西は代理店向けの販促を継続し、下期の持ち直しを確実にする。</p><p class="footnote">出典: 販売管理システム（12 月末時点）。税抜。返品・値引きを控除後。</p></section>`,
    `<section class="layout-content"><h2>5 地域の売上</h2>${hbars([
      ["関東", 100, "21"],
      ["関西", 62, "13"],
      ["九州", 39, "8"],
      ["東北", 20, "4"],
      ["北海道", 15, "3"],
    ])}<p class="takeaway">関東が伸びた。</p></section>`,
    `<section class="layout-content"><h2>主要 3 地域の売上</h2>${three}<p>横棒の後ろに続く文</p></section>`,
    `<section class="layout-content"><h2>上期と下期</h2><h3>上期</h3>${three}<h3>下期</h3>${three}</section>`,
    `<section class="layout-content"><h2>関東の売上</h2>${hbars([["関東", 100, "21"]])}<p class="takeaway">関東が伸びた。</p></section>`,
    `<section class="layout-content"><p class="eyebrow">獲得</p><h2>紹介の獲得単価は広告 2 チャネルより低い</h2><p class="lead">紹介は 1,500 円、提携銀行は 2,300 円で、検索広告・SNS 広告を下回る。</p>${hbars([
      ["紹介", 24, '1,500<span class="unit">円</span>'],
      ["提携銀行", 37, '2,300<span class="unit">円</span>'],
      ["検索広告", 77, '4,800<span class="unit">円</span>'],
      ["SNS 広告", 100, '6,200<span class="unit">円</span>'],
    ])}<p class="takeaway">紹介施策の強化で低単価チャネルの拡大を狙う。</p></section>`,
    `<section class="layout-content"><h2>4 地域の売上</h2>${hbars([
      ["関東", 100, '21.4<span class="unit">億円</span>'],
      ["関西", 62, '13.3<span class="unit">億円</span>'],
      ["九州", 39, '8.3<span class="unit">億円</span>'],
      ["東北", 20, '4.2<span class="unit">億円</span>'],
    ])}</section>`,
    `<section class="layout-content"><h2>地域別の売上</h2>${hbars([
      ["関東", 100, '21.4<span class="unit">億円</span>'],
      ["近畿圏（大阪・京都・兵庫・奈良・滋賀・和歌山）の代理店経由の販売チャネルと直販の合計", 62, '13.3<span class="unit">億円</span>'],
      ["九州", 39, '8.3<span class="unit">億円</span>'],
    ])}</section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  const measure = (index = 0) =>
    canvas
      .locator(".hbars")
      .nth(index)
      .evaluate((el) => {
        const s = el.closest("section")!.getBoundingClientRect();
        const k = s.height / 720;
        const box = (e: Element | null) => {
          if (!e) return null;
          const r = e.getBoundingClientRect();
          return { top: Math.round((r.top - s.top) / k), bottom: Math.round((r.bottom - s.top) / k) };
        };
        const parts = [...el.querySelectorAll(".hbar > *")].map((p) => box(p)!);
        return {
          chart: box(el)!,
          // 行の中身（項目名・棒・値）の最も下。図の箱の外へあふれていないか見る。
          content: Math.max(...parts.map((p) => p.bottom)),
          fills: [...el.querySelectorAll(".hbar-fill")].map((f) => Math.round(f.getBoundingClientRect().height / k)),
          rows: [...el.children].map((row) => Math.round(row.getBoundingClientRect().height / k)),
          label: getComputedStyle(el.querySelector(".hbar-label")!).fontSize,
          value: getComputedStyle(el.querySelector(".hbar-value")!).fontSize,
          band: box(el.closest("section")!.querySelector(".takeaway")),
          note: box(el.closest("section")!.querySelector(".footnote")),
        };
      });
  // 本文の最後の 3 行は、見出しの下の残りへ行を広げ（1 行 88px まで）、棒を太く・値を大きくする。項目名の字は変えない。
  await expect(canvas.locator(".hbar")).toHaveCount(3, { timeout: 20_000 });
  const last = await measure();
  expect(last.rows).toEqual([88, 88, 88]);
  expect(last.fills).toEqual([52, 52, 52]);
  expect(last.value).toBe("28px");
  expect(last.label).toBe("18px");
  expect(last.content).toBeLessThanOrEqual(last.chart.bottom);
  // 結論の帯が続く 2 行も広げるが、2 行のぶんの高さで止め、間延びさせない。
  await filmstrip.nth(1).click();
  await expect(canvas.locator(".hbar")).toHaveCount(2, { timeout: 20_000 });
  const two = await measure();
  expect(two.rows).toEqual([88, 88]);
  expect(two.fills).toEqual([52, 52]);
  expect(two.chart.bottom - two.chart.top).toBe(2 * 88 + 24);
  // 項目名が長く折り返しても、行は中身より低くならず、帯にも下の余白にも掛からない。
  await filmstrip.nth(2).click();
  await expect(canvas.locator(".takeaway")).toHaveText("九州の発注見直しの要因を洗い出す。", { timeout: 20_000 });
  const long = await measure();
  expect(long.content).toBeLessThanOrEqual(long.chart.bottom);
  expect(long.band!.top - long.content).toBeGreaterThanOrEqual(47);
  expect(long.band!.bottom).toBeLessThanOrEqual(720 - 72);
  // 全行の項目名が折り返すと、余りは項目名が使うので棒は太らないが、広げる対象のまま（値は大きい）で、棒の太さは全行でそろう。
  expect(long.value).toBe("28px");
  expect(Math.min(...long.fills)).toBeGreaterThanOrEqual(40);
  expect(new Set(long.fills).size).toBe(1);
  // 前に文と箇条があり、帯が 2 行で注記もあって残りが無いときは、従来の 40px の棒のまま、行も棒より低くならず、帯は注記に掛からない。
  await filmstrip.nth(3).click();
  await expect(canvas.locator(".footnote")).toBeVisible({ timeout: 20_000 });
  const crowd = await measure();
  expect(crowd.fills).toEqual([40, 40, 40]);
  expect(Math.min(...crowd.rows)).toBeGreaterThanOrEqual(40);
  expect(crowd.content).toBeLessThanOrEqual(crowd.chart.bottom);
  expect(crowd.band!.bottom).toBeLessThanOrEqual(crowd.note!.top);
  expect(crowd.value).toBe("28px");
  // 項目名の折り返す行が 1 つだけでも、ほかの行をその高さにそろえない（そろえると帯が注記に掛かった）。箇条を 3 つにすると、
  // 帯が 14px の注記に 2px 掛かるほど詰まるので 2 つにする（そろえないことは行の高さで確かめる）。
  await filmstrip.nth(4).click();
  await expect(canvas.locator(".hbar-label").nth(1)).toHaveText("近畿圏（大阪・京都・兵庫）の代理店経由の販売チャネル", { timeout: 20_000 });
  const mixed = await measure();
  expect(mixed.rows[1]).toBeGreaterThan(mixed.rows[0]);
  expect(mixed.rows[0]).toBe(mixed.rows[2]);
  expect(mixed.band!.bottom).toBeLessThanOrEqual(mixed.note!.top);
  // 結論の帯が続く 4 行も広げる（40px の棒が上に並び、帯の下に 90px ほど空いていた）。帯は本文の下端まで下り、行は 4 行のぶんの
  // 高さで止まる。
  await filmstrip.nth(9).click();
  await expect(canvas.locator(".hbar")).toHaveCount(4, { timeout: 20_000 });
  const four = await measure();
  expect(Math.min(...four.rows)).toBeGreaterThan(48);
  expect(new Set(four.rows).size).toBe(1);
  expect(four.value).toBe("28px");
  expect(four.content).toBeLessThanOrEqual(four.chart.bottom);
  expect(four.chart.bottom - four.chart.top).toBeLessThanOrEqual(4 * 88 + 3 * 24);
  expect(720 - 72 - four.band!.bottom).toBeLessThanOrEqual(32);
  // 本文の最後の 4 行は、残りが多くても 1 行 88px・棒 52px で止める（4 行のぶんの高さが上限）。
  await filmstrip.nth(10).click();
  await expect(canvas.locator("h2")).toHaveText("4 地域の売上", { timeout: 20_000 });
  const fourLast = await measure();
  expect(fourLast.rows).toEqual([88, 88, 88, 88]);
  expect(fourLast.fills).toEqual([52, 52, 52, 52]);
  expect(fourLast.chart.bottom - fourLast.chart.top).toBe(4 * 88 + 3 * 24);
  // 項目名の折り返す行が 1 つだけあっても、その行の棒だけを太くしない（太い棒が強調に見えた）。棒は行の高さの中ほどに置き、
  // 左端は全行でそろい、値は棒の端の右に置く。
  await filmstrip.nth(11).click();
  await expect(canvas.locator(".hbar-label").nth(1)).toContainText("和歌山", { timeout: 20_000 });
  const wrapped = await measure();
  expect(wrapped.rows[1]).toBeGreaterThan(wrapped.rows[0] + 20);
  expect(Math.min(...wrapped.fills)).toBeGreaterThan(40);
  expect(new Set(wrapped.fills).size).toBe(1);
  const place = await canvas.locator(".hbars").evaluate((el) =>
    [...el.querySelectorAll(".hbar")].map((row) => {
      const r = row.getBoundingClientRect();
      const f = row.querySelector(".hbar-fill")!.getBoundingClientRect();
      const v = row.querySelector(".hbar-value")!.getBoundingClientRect();
      return { left: Math.round(f.left), mid: Math.abs((f.top + f.bottom) / 2 - (r.top + r.bottom) / 2), gap: v.left - f.right };
    }),
  );
  expect(new Set(place.map((p) => p.left)).size).toBe(1);
  for (const p of place) {
    expect(p.mid).toBeLessThanOrEqual(1);
    expect(p.gap).toBeGreaterThan(0);
  }
  // 値の字を書式で大きくした行も、その行の棒だけを太くしない。
  await canvas.locator(".hbar-value").nth(2).evaluate((v) => ((v as HTMLElement).style.fontSize = "44px"));
  const bigValue = await measure();
  expect(bigValue.rows[2]).toBeGreaterThan(wrapped.rows[2]);
  expect(new Set(bigValue.fills).size).toBe(1);
  // 5 行、後ろに本文が続く、2 つ並べた、1 行だけの横棒は、従来どおり 40px の棒と 22px の値。
  for (const [i, n] of [
    [5, 5],
    [6, 3],
    [7, 6],
    [8, 1],
  ]) {
    await filmstrip.nth(i).click();
    await expect(canvas.locator(".hbar")).toHaveCount(n, { timeout: 20_000 });
    for (const k of n === 6 ? [0, 1] : [0]) {
      const kept = await measure(k);
      expect(kept.fills.every((h) => h === 40)).toBe(true);
      expect(kept.value).toBe("22px");
      expect(kept.rows.every((h) => h < 48)).toBe(true);
    }
  }
});

test("横棒の値は棒の端のすぐ右に置き、一番広い値も図の右端を越えない（単位を分けない値・大きくした値・サムネイル・pptx でも）", async ({
  page,
}) => {
  const hbars = (rows: [string, number, string][]) =>
    '<div class="hbars">' +
    rows.map(([label, w, value]) => `<div class="hbar"><p class="hbar-label">${label}</p><div class="hbar-fill w-${w}"></div><p class="hbar-value">${value}</p></div>`).join("") +
    "</div>";
  // 単位を span で分けない値は、数字と和字の間に描画面が 1/8em の間を入れる。その幅も見込まないと右端を越えた。
  const plain = hbars([
    ["評価", 100, "42人"],
    ["給与", 64, "27人"],
    ["働き方", 31, "13人"],
    ["その他", 12, "5人"],
  ]);
  await openDeck(page, "slides-hbar-value-end", [
    `<section class="layout-content"><h2>退職理由の内訳</h2>${plain}<p>横棒の後ろに続く文</p></section>`,
    `<section class="layout-content"><h2>案ごとの費用</h2>${hbars([
      ["A 案", 100, '3,450<span class="unit">万円</span>'],
      ["B 案", 58, '2,010<span class="unit">万円</span>'],
      ["C 案", 24, '820<span class="unit">万円</span>'],
    ])}<p class="takeaway">C 案の費用が最も小さい。</p></section>`,
    // 幅の違う、単位を分けない値（値の幅は 1/4em 刻みで取っておくので、刻みの端数しだいで 1/8em の見込み漏れが隠れる。幅を変えて並べる）。
    ...["128件", "7台", "1,250人", "36.5点", "9日", "64社"].map(
      (v) => `<section class="layout-content"><h2>件数</h2>${hbars([["A", 100, v], ["B", 40, "1件"]])}<p>横棒の後ろに続く文</p></section>`,
    ),
    // 文のように長い値・改行した値も、右端を越えず、取りすぎもしない。
    `<section class="layout-content"><h2>伸び</h2>${hbars([["今期", 100, "前年同期比で約 1.25 倍に増加"], ["前期", 30, "約 0.4 倍"]])}<p>横棒の後ろに続く文</p></section>`,
    `<section class="layout-content"><h2>費用</h2>${hbars([["A", 100, "3,450万円<br>(前年比+5%)"], ["B", 30, "1,000万円<br>(前年比-2%)"]])}<p>横棒の後ろに続く文</p></section>`,
    // 4 段のカードの中の狭い横棒。
    `<section class="layout-content"><h2>地域別</h2><div class="cols"><div class="card">${hbars([
      ["東日本エリア", 100, '12,345<span class="unit">万円</span>'],
      ["西日本", 60, '7,400<span class="unit">万円</span>'],
      ["九州", 20, '2,100<span class="unit">万円</span>'],
    ])}</div><div class="card"><p>y</p></div><div class="card"><p>z</p></div><div class="card"><p>w</p></div></div></section>`,
    // 書式で値の字だけ大きくした横棒（値に直接 font-size が付く）。
    `<section class="layout-content"><h2>件数</h2>${hbars([["A", 100, "42人"], ["B", 50, "21人"]]).replace(/class="hbar-value"/g, 'class="hbar-value" style="font-size: 40px"')}<p>横棒の後ろに続く文</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  // 棒の端から値までの間・図の右端から一番右の値の右端までの空き（スライドの px）、棒の幅、値の字の大きさ。
  const measure = (el: Element) => {
    const s = el.closest("section")!.getBoundingClientRect();
    const k = s.width / 1280;
    const rows = [...el.querySelectorAll(".hbar")].map((row) => {
      const f = row.querySelector(".hbar-fill")!.getBoundingClientRect();
      const v = row.querySelector(".hbar-value")!.getBoundingClientRect();
      return { gap: (v.left - f.right) / k, fill: f.width / k, right: v.right };
    });
    return {
      gaps: rows.map((r) => Math.round(r.gap)),
      fills: rows.map((r) => r.fill),
      slack: (el.getBoundingClientRect().right - Math.max(...rows.map((r) => r.right))) / k,
      size: parseFloat(getComputedStyle(el.querySelector(".hbar-value")!).fontSize),
    };
  };
  // 値は棒の端から 12px、棒の長さの比は w- の比のまま。
  const checkBars = (m: Awaited<ReturnType<typeof measure>>, widths: number[]) => {
    expect(m.gaps.every((g) => Math.abs(g - 12) <= 1), JSON.stringify(m.gaps)).toBe(true);
    expect(m.fills[widths.length - 1]).toBeGreaterThan(0);
    m.fills.forEach((f, i) => expect(Math.abs(f / m.fills[0] - widths[i] / widths[0])).toBeLessThan(0.01));
  };
  const check = (m: Awaited<ReturnType<typeof measure>>, widths: number[]) => {
    checkBars(m, widths);
    // 一番広い値（一番長い棒の値）は右端を越えず、右端との間も値の字 1 つ分に収まる（値の幅を多く取りすぎて棒を縮めない）。
    expect(m.slack, JSON.stringify(m)).toBeGreaterThanOrEqual(-0.5);
    expect(m.slack, JSON.stringify(m)).toBeLessThanOrEqual(m.size);
  };
  await expect(canvas.locator(".hbar")).toHaveCount(4, { timeout: 20_000 });
  const first = await canvas.locator(".hbars").evaluate(measure);
  check(first, [100, 64, 31, 12]);
  expect(first.size).toBe(22);
  // 一覧のサムネイル（スクリプトの動かない砂箱の描画面）でも同じ。
  const thumb = (n: number) => page.frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  check(await thumb(0).locator(".hbars").evaluate(measure), [100, 64, 31, 12]);
  for (let n = 2; n < 8; n++) check(await thumb(n).locator(".hbars").evaluate(measure), [100, 40]);
  check(await thumb(8).locator(".hbars").evaluate(measure), [100, 30]);
  check(await thumb(9).locator(".hbars").evaluate(measure), [100, 30]);
  // 4 段のカードのように棒の列が狭くても、棒は消えず、値は棒の端のすぐ右で、長い棒ほど右に来る（右端を越えるのは許す）。
  checkBars(await thumb(10).locator(".hbars").evaluate(measure), [100, 60, 20]);
  // 値の字だけ大きくしても、値は棒の端から 12px のまま（棒に重ならない）。
  checkBars(await thumb(11).locator(".hbars").evaluate(measure), [100, 50]);

  // 本文の最後で値を 28px に大きくした横棒も、大きくした値の幅で取っておく。
  await filmstrip.nth(1).click();
  await expect(canvas.locator(".hbar")).toHaveCount(3, { timeout: 20_000 });
  const large = await canvas.locator(".hbars").evaluate(measure);
  check(large, [100, 58, 24]);
  expect(large.size).toBe(28);

  // pptx でも、短い棒の値の文字の箱は棒の端のすぐ右から始まる（右端の列ではない）。
  const emu = 12192000 / 1280;
  const left = (xml: string, text: string) => {
    const sp = [...xml.matchAll(/<p:sp>[\s\S]*?<\/p:sp>/g)].find((m) => m[0].includes(`<a:t>${text}</a:t>`));
    expect(sp, text).toBeTruthy();
    return Number(/<a:off x="(\d+)"/.exec(sp![0])![1]) / emu;
  };
  const xmls = await exportSlideXmls(page);
  expect(left(xmls[1], "820")).toBeLessThan(left(xmls[1], "3,450") - 400);
  expect(left(xmls[0], "5人")).toBeLessThan(left(xmls[0], "42人") - 400);
});

test("値の列がすべて数値の表は列を等分し、左右分割の本文は小さい字の添え書きがあっても字を大きくする（添え書きは小さいまま）", async ({
  page,
}) => {
  const head = (last: string) =>
    `<thead><tr><th>指標</th><th class="num">1年目</th><th class="num">2年目</th>${last}</tr></thead>`;
  await openDeck(page, "table-split", [
    '<section class="layout-content"><h2>収益計画</h2><table>' +
      head('<th class="num">3年目</th>') +
      '<tbody><tr><td>売上高</td><td class="num">2億円</td><td class="num">5億円</td><td class="num">10億円</td></tr></tbody></table></section>',
    '<section class="layout-content"><h2>費用の内訳</h2><table>' +
      head("<th>備考</th>") +
      '<tbody><tr><td>広告費</td><td class="num">1億円</td><td class="num">2億円</td><td>初年度に集中</td></tr>' +
      '<tr><td>人件費</td><td class="num">1億円</td><td>—</td><td>据え置き</td></tr></tbody></table></section>',
    '<section class="layout-split"><div class="panel"><h2>検証段階の承認を求める</h2></div><div><h3>承認事項</h3>' +
      "<ul><li>限定テスト販売の実施</li><li>検証予算の上限設定</li></ul>" +
      '<p class="small">市場成長と配送採算は未検証。</p></div></section>',
    '<section class="layout-content"><h2>前年との比較</h2><table><thead><tr><th>項目</th><th class="num">金額</th><th>内容</th><th class="num">前年比</th></tr></thead>' +
      '<tbody><tr><td>広告費</td><td class="num">1億円</td><td>初年度に集中</td><td class="num">120%</td></tr></tbody></table></section>',
    '<section class="layout-content"><h2>地域別の売上</h2><table>' +
      head('<th class="num">3年目</th>') +
      '<tbody><tr><td colspan="4">国内</td></tr><tr><td>売上高</td><td class="num">2億円</td><td class="num">5億円</td><td>—</td></tr></tbody></table></section>',
    '<section class="layout-split"><div class="panel"><h2>費用の内訳</h2></div><div><table>' +
      head("<th>備考</th>") +
      '<tbody><tr><td>広告費</td><td class="num">1億円</td><td class="num">2億円</td><td>初年度</td></tr></tbody></table></div></section>',
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const widths = () => canvas.locator("thead th").evaluateAll((els) => els.map((el) => el.getBoundingClientRect().width));
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  // 値の列がすべて数値なら、年度の列は同じ幅（最後の列に残りの幅が寄らない）。
  await expect(canvas.locator("thead th").last()).toHaveText("3年目", { timeout: 20_000 });
  const [, a, b, c] = await widths();
  expect(Math.abs(a - c)).toBeLessThan(2);
  expect(Math.abs(b - c)).toBeLessThan(2);
  // 数値の後ろに文の列が続く表は、これまでどおり途中の数値の列を狭く取る。
  await filmstrip.nth(1).click();
  await expect(canvas.locator("thead th").last()).toHaveText("備考", { timeout: 20_000 });
  const mixed = await widths();
  const [label, n1, , memo] = mixed;
  expect(n1).toBeLessThan(memo * 0.6);
  // 途中に数値の列がある表は、行の見出しの列も既定の 26% から 20% に狭める（短い見出しの右が空かない）。
  expect(label / mixed.reduce((a, b) => a + b, 0)).toBeCloseTo(0.2, 2);
  // 右寄せの数値の後ろの文の列は、数値の右端から 44px 以上離れて始まる（数値が後ろの文の頭に付かない）。
  const gap = await canvas.locator("tbody tr").first().evaluate((tr) => {
    const cells = [...tr.children];
    const i = cells.findIndex((c, k) => c.classList.contains("num") && cells[k + 1] && !cells[k + 1].classList.contains("num"));
    const text = (el: Element) => {
      const range = document.createRange();
      range.selectNodeContents(el);
      return range.getBoundingClientRect();
    };
    const k = tr.closest("section")!.getBoundingClientRect().width / 1280;
    return (text(cells[i + 1]).left - text(cells[i]).right) / k;
  });
  expect(gap).toBeGreaterThanOrEqual(44);
  // 数値の列の空欄（num の無い「—」）の行でも、後ろの文の列の左端はほかの行とそろう。
  const starts = await canvas.locator("tbody tr").evaluateAll((trs) =>
    trs.map((tr) => {
      const range = document.createRange();
      range.selectNodeContents(tr.children[3]);
      return range.getBoundingClientRect().left;
    }),
  );
  expect(Math.abs(starts[0] - starts[1])).toBeLessThan(1);
  // 左右分割の本文は、小さい字の添え書きがあっても箇条の字を大きくし、添え書きは 14px のまま。
  await filmstrip.nth(2).click();
  await expect(canvas.locator("h3")).toHaveText("承認事項", { timeout: 20_000 });
  const size = (selector: string) => canvas.locator(selector).first().evaluate((el) => parseFloat(getComputedStyle(el).fontSize));
  expect(await size("li")).toBeGreaterThan(18.5);
  expect(await size("p.small")).toBeCloseTo(14, 0);
  // 値の列の途中に文の列があれば、最後の列が数値でも途中の数値の列は狭いまま（文の列に幅を回す）。
  await filmstrip.nth(3).click();
  await expect(canvas.locator("thead th").last()).toHaveText("前年比", { timeout: 20_000 });
  const [, amount, text] = await widths();
  expect(amount).toBeLessThan(text * 0.8);
  // 見出しの行がすべて数値なら、本文に区切りの行や num の無い空欄があっても等分のまま。
  await filmstrip.nth(4).click();
  await expect(canvas.locator("h2")).toHaveText("地域別の売上", { timeout: 20_000 });
  const [, y1, , y3] = await widths();
  expect(Math.abs(y1 - y3)).toBeLessThan(2);
  // 左右分割の段の中の細い表は、行の見出しの列を既定の 26% のままにする（狭めると短い見出しまで折れる）。
  await filmstrip.nth(5).click();
  await expect(canvas.locator(".layout-split thead th").last()).toHaveText("備考", { timeout: 20_000 });
  const narrow = await widths();
  expect(narrow[0] / narrow.reduce((a, b) => a + b, 0)).toBeCloseTo(0.26, 2);
});

test("縦棒の見込み・計画の列（chart-col.plan）は淡い地と破線の枠で描き、色面と過去の見込みでは枠だけにし、pptx にも破線で写す", async ({ page }) => {
  const chart =
    '<div class="chart"><div class="chart-col dim"><p class="chart-value">42<span class="unit">万t</span></p><div class="chart-bar h-100"></div><p class="chart-label">基準年</p></div>' +
    '<div class="chart-col"><p class="chart-value">35<span class="unit">万t</span></p><div class="chart-bar h-83"></div><p class="chart-label">実績</p></div>' +
    '<div class="chart-col dim plan"><p class="chart-value">32<span class="unit">万t</span></p><div class="chart-bar h-76"></div><p class="chart-label">前回の見込み</p></div>' +
    '<div class="chart-col plan"><p class="chart-value">30<span class="unit">万t</span></p><div class="chart-bar h-71"></div><p class="chart-label">見込み</p></div></div>';
  await openDeck(page, "chart-plan", [
    `<section class="layout-content"><h2>排出量の推移</h2>${chart}</section>`,
    `<section class="layout-message"><p class="statement">見込みでは目標に届かない</p>${chart}</section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const look = () =>
    canvas.locator(".chart").evaluate((chart) => {
      const probe = (value: string) => {
        const el = document.createElement("span");
        el.style.color = value;
        chart.append(el);
        const color = getComputedStyle(el).color;
        el.remove();
        return color;
      };
      const bar = (sel: string) => {
        const cs = getComputedStyle(chart.querySelector(`${sel} > .chart-bar`)!);
        return { bg: cs.backgroundColor, style: cs.borderTopStyle, width: cs.borderTopWidth, color: cs.borderTopColor, height: cs.height };
      };
      return {
        actual: bar(".chart-col:not(.dim, .plan)"),
        plan: bar(".chart-col.plan:not(.dim)"),
        pastPlan: bar(".chart-col.dim.plan"),
        accent: probe("var(--slide-accent)"),
        dim: probe("var(--slide-dim)"),
        soft: probe("var(--slide-accent-soft)"),
      };
    });
  await expect(canvas.locator(".chart-col.plan")).toHaveCount(2, { timeout: 20_000 });
  const body = await look();
  // 実績の棒は塗りのまま、見込みの棒は淡い地に差し色の破線の枠（高さは h- のまま）。
  expect(body.actual.style).toBe("none");
  expect(body.actual.bg).toBe(body.accent);
  expect(body.plan.style).toBe("dashed");
  expect(body.plan.width).toBe("2px");
  expect(body.plan.color).toBe(body.accent);
  expect(body.plan.bg).toBe(body.soft);
  expect(body.plan.bg).not.toBe(body.actual.bg);
  // 枠を付けても棒の高さは h- の比のまま（h-71 ÷ h-83）。
  expect(parseFloat(body.plan.height) / parseFloat(body.actual.height)).toBeCloseTo(71 / 83, 1);
  // 過去の見込み（dim と plan）は地を抜き、淡い色の破線の枠だけにする（いまの見込みより目立たない）。
  expect(body.pastPlan.style).toBe("dashed");
  expect(body.pastPlan.color).toBe(body.dim);
  expect(body.pastPlan.bg).toBe("rgba(0, 0, 0, 0)");
  // 色面に置いた図では、見込みの棒は地を抜いて破線の枠だけにする（淡い地が色面の上で浮かない）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".statement")).toBeVisible({ timeout: 20_000 });
  const hero = await look();
  expect(hero.plan.style).toBe("dashed");
  expect(hero.plan.color).toBe(hero.accent);
  expect(hero.plan.bg).toBe("rgba(0, 0, 0, 0)");

  // pptx: 見込みの棒は破線の枠の図形になり、実績の棒は枠の無い塗りのまま。
  const xmls = await exportSlideXmls(page);
  const dashedShapes = (xml: string) =>
    (xml.match(/<p:sp>[\s\S]*?<\/p:sp>/g) ?? []).filter((sp) => /<a:prstDash val="dash"\/>/.test(sp));
  const dashed = dashedShapes(xmls[0]);
  expect(dashed).toHaveLength(2);
  const hex = (rgb: string) =>
    rgb
      .match(/\d+/g)!
      .slice(0, 3)
      .map((n) => Number(n).toString(16).padStart(2, "0"))
      .join("")
      .toUpperCase();
  const lineOf = (color: string) => new RegExp(`<a:ln[^>]*>\\s*<a:solidFill>\\s*<a:srgbClr val="${hex(color)}"`);
  const current = dashed.find((sp) => lineOf(body.accent).test(sp));
  expect(current).toContain(`<a:srgbClr val="${hex(body.soft)}"`);
  expect(dashed.filter((sp) => lineOf(body.dim).test(sp))).toHaveLength(1);
  // 色面のスライドでも、見込みの棒は地の無い破線の枠として写る。
  const heroDashed = dashedShapes(xmls[1]);
  expect(heroDashed).toHaveLength(2);
  expect(heroDashed.filter((sp) => lineOf(hero.accent).test(sp))).toHaveLength(1);
});

test("強調の行のある表は、両端のセルの内側の余白も見込んで字を上げ、結論の帯を下の余白の内側に収める", async ({ page }) => {
  // 7 列の表の最後の列（約 134px）に 6 字の文。強調の行が無ければ 18px でも 1 行に収まるが、両端を 12px 空けると折れる。
  const body = (accent: boolean) =>
    Array.from(
      { length: 6 },
      (_, i) =>
        `<tr${accent && i === 2 ? ' class="accent"' : ""}><td>項目${i + 1}</td><td>a</td><td>b</td><td>c</td><td>d</td><td>e</td><td>要個別見積り</td></tr>`,
    ).join("");
  const slide = (accent: boolean) =>
    `<section class="layout-content"><h2>案ごとの比較</h2><table><thead><tr><th>項目</th><th>A</th><th>B</th><th>C</th><th>D</th><th>E</th><th>備考</th></tr></thead><tbody>${body(accent)}</tbody></table><p class="takeaway">結論の帯</p></section>`;
  await openDeck(page, "table-accent-fit", [slide(true), slide(false)]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const measure = () =>
    canvas.locator("table").evaluate((table) => {
      const s = table.closest("section")!.getBoundingClientRect();
      const k = s.height / 720;
      const note = table.querySelector("tbody tr td:last-child")!;
      const line = parseFloat(getComputedStyle(note).lineHeight);
      const pad = parseFloat(getComputedStyle(note).paddingTop) + parseFloat(getComputedStyle(note).paddingBottom);
      return {
        size: getComputedStyle(note).fontSize,
        lines: Math.round((note.getBoundingClientRect().height / k - pad) / line),
        band: (table.ownerDocument.querySelector(".takeaway")!.getBoundingClientRect().bottom - s.top) / k,
      };
    });
  await expect(canvas.locator("tbody tr")).toHaveCount(6, { timeout: 20_000 });
  const accented = await measure();
  // 字を上げても最後の列の文は 1 行のまま、帯は下の余白（72px）に入らない。
  expect(accented.lines).toBe(1);
  expect(accented.band).toBeLessThanOrEqual(720 - 72 + 1);
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator("tr.accent")).toHaveCount(0, { timeout: 20_000 });
  const plain = await measure();
  expect(plain.lines).toBe(1);
  expect(plain.band).toBeLessThanOrEqual(720 - 72 + 1);
});

test("比較表の accent の行は行全体を淡い地と太字で強調し、地を表の罫の幅に収める（色面のスライドでも読め、pptx にも写る）", async ({ page }) => {
  const table =
    '<table><thead><tr><th>会社</th><th class="num">月額</th><th>強み</th></tr></thead><tbody>' +
    '<tr><td>A 社</td><td class="num">300 円</td><td>シフト作成</td></tr>' +
    '<tr><td>B 社</td><td class="num">400 円</td><td>給与ソフト連携</td></tr>' +
    '<tr class="accent"><td>当社</td><td class="num">350 円</td><td>既存顧客への<strong>横展開</strong></td></tr>' +
    "</tbody></table>";
  await openDeck(page, "table-accent-row", [
    `<section class="layout-content"><h2>競合との比較</h2>${table}</section>`,
    `<section class="layout-message"><p class="statement">価格ではなく連携で選ばれる</p>${table}</section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const look = () =>
    canvas.locator("table").evaluate((table) => {
      const probe = (value: string) => {
        const el = document.createElement("span");
        el.style.color = value;
        table.closest("section")!.append(el);
        const color = getComputedStyle(el).color;
        el.remove();
        return color;
      };
      const cells = (tr: Element) =>
        [...tr.children].map((td) => {
          const cs = getComputedStyle(td);
          const box = td.getBoundingClientRect();
          return {
            bg: cs.backgroundColor,
            weight: Number(cs.fontWeight),
            color: cs.color,
            shadow: cs.boxShadow,
            left: box.left,
            right: box.right,
            textLeft: box.left + parseFloat(cs.paddingLeft),
            textRight: box.right - parseFloat(cs.paddingRight),
          };
        });
      const rows = [...table.querySelectorAll("tbody tr")];
      const edge = table.getBoundingClientRect();
      return {
        table: { left: edge.left, right: edge.right },
        head: cells(table.querySelector("thead tr")!),
        strong: getComputedStyle(rows[2].querySelector("strong")!).color,
        ground: getComputedStyle(table.closest("section")!).backgroundImage,
        plain: cells(rows[0]),
        accent: cells(rows[2]),
        accentColor: probe("var(--slide-accent)"),
        heading: probe("var(--slide-heading)"),
        panelFg: probe("var(--slide-panel-fg)"),
        surface: probe("var(--slide-surface)"),
      };
    });
  await expect(canvas.locator("tbody tr")).toHaveCount(3, { timeout: 20_000 });
  const body = await look();
  // 強調の行は、1 列目を含むすべてのセルが淡い地・見出しの色・太字になる（数値も差し色にしない）。
  for (const cell of body.accent) {
    expect(cell.bg).toBe(body.surface);
    expect(cell.color).toBe(body.heading);
    expect(cell.weight).toBeGreaterThanOrEqual(700);
  }
  expect(body.accent[1].color).not.toBe(body.accentColor);
  // 行の中の太字（strong）も差し色にせず、行の字の色にそろえる（差し色は淡い地の上で読める濃さに届かないテーマがある）。
  expect(body.strong).toBe(body.heading);
  // 地は表の罫の幅に収め（外へ伸ばさない）、両端のセルの内側に 12px の余白を取って字が地の縁に付かない。
  for (const cell of body.accent) expect(cell.shadow).toBe("none");
  expect(body.accent[0].left).toBeCloseTo(body.table.left, 0);
  expect(body.accent[2].right).toBeCloseTo(body.table.right, 0);
  expect(body.accent[0].textLeft - body.table.left).toBeCloseTo(12, 0);
  expect(body.table.right - body.accent[2].textRight).toBeCloseTo(12, 0);
  // 字の左右の位置は、見出しの行・ほかの行とそろう。
  for (const row of [body.head, body.plain]) {
    expect(row[0].textLeft).toBeCloseTo(body.accent[0].textLeft, 0);
    expect(row[2].textRight).toBeCloseTo(body.accent[2].textRight, 0);
  }
  // ほかの行は地が付かず、1 列目（行の見出し）のほかは太字にならない。
  for (const cell of body.plain) expect(cell.bg).toBe("rgba(0, 0, 0, 0)");
  for (const cell of body.plain.slice(1)) expect(cell.weight).toBeLessThan(700);

  // 色面のスライドの表では、強調の行の地は色面を透かして字の色と反対の側へ寄せ（明るい字なら暗く）、字は色面の文字色のまま。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".statement")).toBeVisible({ timeout: 20_000 });
  const hero = await look();
  const lum = (rgb: string) => {
    const [r, g, b] = rgb.match(/\d+/g)!.slice(0, 3).map((n) => {
      const v = Number(n) / 255;
      return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (a: string, b: string) => {
    const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
    return (x + 0.05) / (y + 0.05);
  };
  // 透かした地をグラデーションの各色に重ねた色で、字が読めるかを確かめる（どこに乗っても 4.5 以上）。
  const nums = (c: string) => c.match(/[\d.]+/g)!.map(Number);
  const over = (fill: string, ground: string) => {
    const [r, g, b, a = 1] = nums(fill);
    const base = nums(ground);
    return `rgb(${[r, g, b].map((v, i) => Math.round(v * a + base[i] * (1 - a))).join(", ")})`;
  };
  const stops = hero.ground.match(/rgba?\([^)]*\)/g) ?? [];
  expect(stops.length).toBeGreaterThanOrEqual(2);
  for (const cell of hero.accent) {
    expect(cell.bg).toMatch(/^rgba\(.*, 0\.\d+\)$/);
    expect(cell.color).toBe(hero.panelFg);
    for (const stop of stops) expect(contrast(cell.color, over(cell.bg, stop))).toBeGreaterThanOrEqual(4.5);
  }
  expect(hero.strong).toBe(hero.panelFg);
  // 色面のスライドの表も、地を表の外へ伸ばさず、どの行も両端の字を 12px 内側にそろえる。
  for (const cell of hero.accent) expect(cell.shadow).toBe("none");
  for (const row of [hero.head, hero.plain, hero.accent]) {
    expect(row[0].textLeft - hero.table.left).toBeCloseTo(12, 0);
    expect(hero.table.right - row[2].textRight).toBeCloseTo(12, 0);
  }

  // pptx: 強調の行の 3 つのセルにだけ淡い地が付き、表の外に地の矩形を敷かない。字は太字（1 列目以外も）。
  const xmls = await exportSlideXmls(page);
  const xml = xmls[0];
  const hex = (rgb: string) =>
    rgb
      .match(/\d+/g)!
      .slice(0, 3)
      .map((n) => Number(n).toString(16).padStart(2, "0"))
      .join("")
      .toUpperCase();
  const fill = `val="${hex(body.surface)}"`;
  const cellProps = xml.match(/<a:tcPr\b[\s\S]*?<\/a:tcPr>/g) ?? [];
  expect(cellProps.filter((p) => p.includes(fill))).toHaveLength(3);
  // 両端のセルの内側の余白（12px = 9pt）は、セルの左右の余白として写る。
  expect(xml.match(/<p:sp>[\s\S]*?<\/p:sp>/g)?.filter((sp) => sp.includes(fill)) ?? []).toHaveLength(0);
  const accentProps = cellProps.filter((p) => p.includes(fill));
  expect(accentProps[0]).toMatch(/\bmarL="114300"/);
  expect(accentProps[2]).toMatch(/\bmarR="114300"/);
  // 見出しの行の両端のセルも同じ余白で写る（字の位置が行どうしでそろう）。
  expect(cellProps[0]).toMatch(/\bmarL="114300"/);
  expect(cellProps[2]).toMatch(/\bmarR="114300"/);
  const bold = (text: string) => new RegExp(`<a:rPr[^>]*\\bb="1"[^>]*>(?:(?!</a:r>).)*?<a:t>${text}</a:t>`, "s");
  expect(xml).toMatch(bold("既存顧客への"));
  expect(xml).not.toMatch(bold("シフト作成"));
  // 色面のスライドの強調の行は、透かした地のまま pptx のセルに写る。
  const heroCells = xmls[1].match(/<a:tcPr\b[\s\S]*?<\/a:tcPr>/g) ?? [];
  expect(heroCells.filter((p) => /<a:alpha val="\d+"\/>/.test(p))).toHaveLength(3);
});

test("表の見出しの行は下の罫にそろえ、折り返した見出しと 1 行の見出しの下端がそろう（thead の無い表の先頭の見出しの行も・pptx でも下にそろう）", async ({
  page,
}) => {
  const head =
    '<tr><th>案</th><th class="num">投資額（億円）</th><th class="num">年間削減額の見込み（万円）</th>' +
    '<th class="num">工期（月）</th><th>補助金</th></tr>';
  // 補助金の列の文が長いので、列の幅を中身に合わせても 1 行に収まらず、決まった列の幅のまま長い見出しが折り返す。
  const rows =
    '<tr><td>A 冷凍機更新</td><td class="num">2.4</td><td class="num">6,200</td><td class="num">6</td><td>省エネ設備の補助で費用の 1/3 を受ける見込み</td></tr>' +
    '<tr><td>B 屋根置き太陽光</td><td class="num">1.9</td><td class="num">3,800</td><td class="num">4</td><td>なし</td></tr>';
  await openDeck(page, "table-head", [
    `<section class="layout-content"><h2>案の比較 1</h2><table><thead>${head}</thead><tbody>${rows}</tbody></table></section>`,
    // thead の無い表（先頭の行がすべて th）。残りの高さへ広げる表でも、文を続けて広げない表でも同じ。
    `<section class="layout-content"><h2>案の比較 2</h2><table>${head}${rows}</table></section>`,
    `<section class="layout-content"><h2>案の比較 3</h2><table>${head}${rows}</table><p>補足の文。</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const look = () =>
    canvas.locator("table").evaluate((table) => {
      const heads = [...table.querySelector("tr")!.children].map((th) => {
        const range = document.createRange();
        range.selectNodeContents(th);
        const rects = [...range.getClientRects()];
        return { lines: new Set(rects.map((r) => Math.round(r.top))).size, bottom: Math.max(...rects.map((r) => r.bottom)) };
      });
      const rule = table.querySelector("th")!.getBoundingClientRect().bottom;
      const body = [...table.querySelectorAll("td")].map((td) => getComputedStyle(td).verticalAlign);
      return { heads, rule, body };
    });
  for (let i = 0; i < 3; i++) {
    await page.getByTestId("slide-filmstrip").getByRole("option").nth(i).click();
    // 前のスライドの表と取り違えないよう、見出しで切り替わりを待つ。
    await expect(canvas.locator("h2")).toHaveText(`案の比較 ${i + 1}`, { timeout: 20_000 });
    await expect(canvas.locator("tr")).toHaveCount(3);
    const got = await look();
    // 長い見出しだけが折り返し、ほかの 1 行の見出しはその下端（罫の上）にそろう。本文のセルは下にそろえない（従来どおり）。
    expect(got.heads[2].lines).toBeGreaterThanOrEqual(2);
    for (const h of got.heads) {
      expect(Math.abs(h.bottom - got.heads[2].bottom)).toBeLessThanOrEqual(1);
      expect(got.rule - h.bottom).toBeLessThanOrEqual(20);
    }
    for (const v of got.body) expect(v).not.toBe("bottom");
  }
  // pptx: 見出しの行のセルは下にそろえ、本文の行のセルは下にそろえない。
  const xmls = await exportSlideXmls(page);
  expect(xmls).toHaveLength(3);
  for (const xml of xmls) {
    const cells = xml.match(/<a:tcPr\b[^>]*>/g) ?? [];
    expect(cells).toHaveLength(15);
    for (const tcPr of cells.slice(0, 5)) expect(tcPr).toContain('anchor="b"');
    for (const tcPr of cells.slice(5)) expect(tcPr).not.toContain('anchor="b"');
  }
});

test("左右分割・メッセージ・引用・締めの短い文は字を大きくし、長い文ほど従来の大きさに戻す（編集・閲覧・pptx で同じ大きさ）", async ({ page }) => {
  const split = (items: string[], tail = "") =>
    `<section class="layout-split"><div class="panel"><h2>要点</h2></div><div><ul>${items.map((x) => `<li>${x}</li>`).join("")}</ul>${tail}</div></section>`;
  const long = "回答の元は、協会が確かめた 120 項目の Q&A に限ります。分からない質問は推測で答えず、窓口へ引き継ぎます。";
  await openDeck(page, "fit", [
    split(["短い要点をひとつ", "もうひとつの要点"], "<p>補足の段落</p>"),
    split(Array.from({ length: 4 }, () => long)),
    split(Array.from({ length: 6 }, () => long)),
    '<section class="layout-quote"><blockquote>「夜に着いたら、誰にも聞けなかった。」</blockquote><p class="quote-by">— 来訪者</p></section>',
    '<section class="layout-message"><div class="cols"><div class="grow"><p class="statement">7割は同じ質問だった</p></div><div><p>決まった答えを届ける。</p></div></div></section>',
    // 字の大きさを直接指定した文は、見積もりと合わないので大きくしない。
    split(['<span style="font-size: 40px">指定した大きさ</span>']),
    '<section class="layout-center"><p class="statement">待ち時間を減らし、人の力を集中する。</p></section>',
    `<section class="layout-center"><p class="statement">${"顧客の待ち時間を減らし、難しい相談に人の力を集中する。".repeat(4)}</p></section>`,
    // 小見出しの付いた左右分割の本文。
    '<section class="layout-split"><div class="panel"><h2>要点</h2></div><div><h3>決めていただきたいこと</h3><ul><li>短い要点をひとつ</li><li>もうひとつの要点</li></ul></div></section>',
    `<section class="layout-split"><div class="panel"><h2>要点</h2></div><div><h3>実行上の重点</h3><ul>${`<li>${long.slice(0, 30)}</li>`.repeat(5)}</ul></div></section>`,
    // 26px で 2 行に収まる 35 字前後の箇条 4 つ（従来は 3 項目を 3 行と数えて 22px に落としていた）。
    split([
      "問い合わせの受付を一つの窓口にまとめ、担当者が同じ履歴を見て答える。",
      "よくある質問は回答の型を決めて共有し、新しい担当者も同じ品質で答える。",
      "答えに迷う相談だけを専門の担当へ回し、回した理由と結果を記録しておく。",
      "月ごとに回答の型を見直し、古い案内や重複した説明を整理して手間を減らす。",
    ]),
    // 日付・範囲・接頭語と数字（行末で分けない塊）の混ざる箇条（閲覧と一覧では塊ごと次の行へ送る）。
    split([
      "2027年4月1日から受付を一つの窓口にまとめ、同じ履歴を見ながら答える。",
      "第2四半期までに回答の型を決め、新しく入った担当者も同じ品質で答える。",
      "答えに迷う相談は専門の担当へ回し、毎月120件の理由と結果を記録する。",
      "3月31日までに台帳を一つにまとめ、営業と物流が同じ情報を見て判断する。",
    ]),
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const fontSize = (loc: Locator) => loc.first().evaluate((el) => parseFloat(getComputedStyle(el).fontSize));
  const thumb = (n: number) => page.frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// 中身（注記と枠を除く）の上端・下端が、スライドの上下の端から 24px 以上内側にあるか。
  const inside = (frame: FrameLocator) =>
    frame.locator("section").first().evaluate((s) => {
      const box = s.getBoundingClientRect();
      const k = box.height / 720;
      const els = Array.from(s.querySelectorAll("li, p, h2, h3, blockquote")).filter((el) => !el.closest(".panel"));
      return els.every((el) => {
        const r = el.getBoundingClientRect();
        return r.top - box.top >= 24 * k && box.bottom - r.bottom >= 24 * k;
      });
    });
  // 編集画面と一覧（閲覧と同じ描画）で同じ段になる。項目が増えるほど 26 → 22 → 18px（従来）へ戻る。
  const expected = [26, 22, 18];
  for (const [i, px] of expected.entries()) {
    await filmstrip.nth(i).click();
    await expect(canvas.locator("li")).toHaveCount(i === 0 ? 2 : i === 1 ? 4 : 6, { timeout: 20_000 });
    await expect.poll(() => fontSize(canvas.locator("li"))).toBe(px);
    expect(await fontSize(thumb(i).locator("li"))).toBe(px);
    // 大きくしても、どの描画面でもスライドの上下からはみ出さない。
    expect(await inside(canvas)).toBe(true);
    expect(await inside(thumb(i))).toBe(true);
  }
  // 段落も箇条と同じ大きさになり、編集画面で要素をなぞったり選んだりしても大きさは変わらない。
  await filmstrip.nth(0).click();
  await expect.poll(() => fontSize(canvas.locator("section > div:not(.panel) > p"))).toBe(26);
  await canvas.locator("section > div:not(.panel) > p").hover();
  await canvas.locator("li").first().hover();
  await canvas.locator("section > div:not(.panel) > p").click();
  await canvas.locator("li").first().click();
  expect(await fontSize(canvas.locator("section > div:not(.panel) > p"))).toBe(26);
  expect(await fontSize(thumb(0).locator("section > div:not(.panel) > p"))).toBe(26);
  // 短い引用は、引用も出典も大きくなる。短いメッセージは言い切りも補足も大きくなる。
  expect(await fontSize(thumb(3).locator("blockquote"))).toBe(52);
  expect(await fontSize(thumb(3).locator(".quote-by"))).toBe(20);
  expect(await fontSize(thumb(4).locator(".statement"))).toBe(52);
  expect(await fontSize(thumb(4).locator(".cols > :not(.grow) > p"))).toBe(22);
  expect(await inside(thumb(3))).toBe(true);
  expect(await inside(thumb(4))).toBe(true);
  // 字の大きさを直接指定したスライドは、従来の大きさのまま。
  expect(await fontSize(thumb(5).locator("li"))).toBe(18);
  // 締めの言い切りも、短ければメッセージと同じく大きくし（36px の 1 行が色面に小さく浮いていた）、長ければ一段に留める。
  expect(await fontSize(thumb(6).locator(".statement"))).toBe(52);
  expect(await fontSize(thumb(7).locator(".statement"))).toBe(44);
  expect(await inside(thumb(7))).toBe(true);
  // 左右分割の本文を大きくしたら、小見出しも箇条より大きくする（22px のままだと 26px の箇条より小さく、見出しに見えなかった）。
  // 段 2 は箇条 26px・小見出し 28px、段 1 は箇条 22px・小見出し 24px（編集画面と一覧で同じ）。
  for (const [i, li, h3] of [
    [8, 26, 28],
    [9, 22, 24],
  ]) {
    await filmstrip.nth(i).click();
    await expect.poll(() => fontSize(canvas.locator("h3"))).toBe(h3);
    expect(await fontSize(canvas.locator("li"))).toBe(li);
    expect(await fontSize(thumb(i).locator("h3"))).toBe(h3);
    expect(await fontSize(thumb(i).locator("li"))).toBe(li);
    expect(await inside(canvas)).toBe(true);
    expect(await inside(thumb(i))).toBe(true);
  }
  // 26px で 2 行に収まる箇条は、行を多く数えて一段小さくせず 26px にする（はみ出さない）。行末で分けない塊の混ざる箇条も同じ。
  for (const i of [10, 11]) {
    await filmstrip.nth(i).click();
    await expect(canvas.locator("li").first()).toContainText(i === 10 ? "問い合わせの受付" : "2027年4月1日から", { timeout: 20_000 });
    await expect.poll(() => fontSize(canvas.locator("li"))).toBe(26);
    expect(await fontSize(thumb(i).locator("li"))).toBe(26);
    expect(await inside(canvas)).toBe(true);
    expect(await inside(thumb(i))).toBe(true);
    // 見積もりの前提どおり、どの箇条も 2 行に収まっている（行の高さは字の 1.8 倍。一覧は縮めて描くので、スライドの高さで割り戻す）。
    const rows = await thumb(i)
      .locator("li")
      .evaluateAll((els) =>
        els.map((el) => {
          const k = el.closest("section")!.getBoundingClientRect().height / 720;
          return el.getBoundingClientRect().height / k / (parseFloat(getComputedStyle(el).fontSize) * 1.8);
        }),
      );
    expect(rows).toHaveLength(4);
    for (const r of rows) expect(Math.round(r)).toBe(2);
  }
  // pptx にも同じ大きさで写る（px → pt は 3/4。sz は 1/100 pt）。
  const xmls = await exportSlideXmls(page);
  const sizeOf = (xml: string, text: string) => {
    const run = new RegExp(`<a:rPr[^>]*\\bsz="(\\d+)"[^>]*>(?:(?!</a:r>).)*?${text}`).exec(xml);
    return run ? Number(run[1]) : null;
  };
  expect(sizeOf(xmls[0], "短い要点をひとつ")).toBe(26 * 75);
  expect(sizeOf(xmls[0], "補足の段落")).toBe(26 * 75);
  expect(sizeOf(xmls[1], "回答の元は")).toBe(22 * 75);
  expect(sizeOf(xmls[2], "回答の元は")).toBe(18 * 75);
  expect(sizeOf(xmls[3], "夜に着いたら")).toBe(52 * 75);
  expect(sizeOf(xmls[4], "7割は同じ質問")).toBe(52 * 75);
  expect(sizeOf(xmls[6], "待ち時間を減らし")).toBe(52 * 75);
  expect(sizeOf(xmls[8], "決めていただきたいこと")).toBe(28 * 75);
  expect(sizeOf(xmls[9], "実行上の重点")).toBe(24 * 75);
  expect(sizeOf(xmls[10], "問い合わせの受付")).toBe(26 * 75);
  expect(sizeOf(xmls[11], "台帳を一つに")).toBe(26 * 75);
});

test("色面のカードの先頭の見出し帯は、カードの色面のまま罫で本文と分ける（段組の外のカードも同じ）", async ({ page }) => {
  await openDeck(page, "card-accent-bar", [
    '<section class="layout-content"><h2>決めてほしいこと</h2><div class="cols">' +
      '<div class="card-accent"><p class="heading-bar">承認いただきたいこと</p><p>検証を始めること。</p></div>' +
      '<div class="card"><p class="heading-bar">本導入の前に確かめること</p><p>費用対効果と回答の正確性。</p></div></div></section>',
    '<section class="layout-content"><h2>決めてほしいこと</h2><div class="card-accent"><p class="heading-bar">段組の外</p><p>本文</p></div></section>',
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".heading-bar")).toHaveCount(2, { timeout: 20_000 });
  const bar = (n: number) =>
    canvas.locator(".heading-bar").nth(n).evaluate((el) => {
      const css = getComputedStyle(el);
      const card = getComputedStyle(el.parentElement!);
      return { top: el.getBoundingClientRect().top, bg: css.backgroundColor, color: css.color, cardColor: card.color, line: css.borderBottomWidth };
    });
  const [accent, plain] = [await bar(0), await bar(1)];
  // 色面のカードの帯は地を敷かず（スライドの白い地に溶けて見出しがカードの外に浮いていた）、文字はカードと同じ色面の文字色で、
  // 下に罫を引く。
  expect(accent.bg).toBe("rgba(0, 0, 0, 0)");
  expect(accent.color).toBe(accent.cardColor);
  expect(accent.line).toBe("1px");
  // 隣の淡いカードの帯と上端は揃ったまま（罫の 1px の差まで）。
  expect(Math.abs(accent.top - plain.top)).toBeLessThanOrEqual(1.5);
  // 段組の外に置いた色面のカードでも同じ。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".heading-bar")).toHaveCount(1, { timeout: 20_000 });
  const alone = await bar(0);
  expect(alone.bg).toBe("rgba(0, 0, 0, 0)");
  expect(alone.color).toBe(alone.cardColor);
  expect(alone.line).toBe("1px");
});

test("中央寄せのスライドに置いたカード・図は、潰れず読める幅で描き、前の要素から本文のスライドと同じだけ離す", async ({ page }) => {
  const card = (cls: string, title: string, body: string) => `<div class="${cls}"><h3>${title}</h3><p>${body}</p></div>`;
  await openDeck(page, "center-card", [
    '<section class="layout-center"><h2>持ち出しは確認されなかった</h2><div class="card"><p class="stat-value">0<span class="unit">件</span></p><p class="stat-label">確認された持ち出し</p><p>外部調査会社の報告</p></div></section>',
    `<section class="layout-center"><h2>判断をお願いしたい 2 点</h2><div class="cols">${card("card", "外部委託の予算", "年間 1,500 万円。")}${card("card-accent", "通知の範囲", "52 社か 9 社か。")}</div></section>`,
    `<section class="layout-center"><h1>まとめ</h1>${card("card", "原因", "添付を開いた。")}${card("card-accent", "対策", "訓練を年 4 回にする。")}</section>`,
    `<section class="layout-center"><h2>次の一手</h2><p class="lead">来週の役員会で決める。</p><div>${card("card", "決めること", "予算の上限。")}</div></section>`,
    '<section class="layout-center"><h2>開封率は下がった</h2><div class="hbars"><div class="hbar"><p class="hbar-label">訓練前</p><div class="hbar-fill w-100"></div><p class="hbar-value">32<span class="unit">%</span></p></div><div class="hbar dim"><p class="hbar-label">訓練後</p><div class="hbar-fill w-35"></div><p class="hbar-value">11<span class="unit">%</span></p></div></div></section>',
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const open = async (n: number, only: string) => {
    await page.getByTestId("slide-filmstrip").getByRole("option").nth(n).click();
    await expect(canvas.locator(only)).toHaveCount(1, { timeout: 20_000 });
  };
  /// カードごとの、スライドの座標（px。編集画面は縮めて描くので、スライドの幅 1280 に直す）での幅と、前の要素（段組や
  /// div に包んだカードは、包んだ箱の前の要素）の下端からの間、数値の字の大きさ、本文の行の数。
  const cards = () =>
    canvas.locator("section :is(.card, .card-accent)").evaluateAll((els) =>
      els.map((el) => {
        const section = el.closest("section")!;
        const k = section.getBoundingClientRect().width / 1280;
        const box = el.getBoundingClientRect();
        const outer = el.parentElement === section ? el : el.parentElement!;
        const prev = outer.previousElementSibling!.getBoundingClientRect();
        // 行の数は字の範囲の高さで数える（数値のカードでは段落が縦に伸びる）。
        const text = el.querySelector("p:not([class])")!;
        const lineHeight = parseFloat(getComputedStyle(text).lineHeight);
        const range = document.createRange();
        range.selectNodeContents(text);
        const stat = el.querySelector(".stat-value");
        return {
          width: box.width / k,
          gap: (outer.getBoundingClientRect().top - prev.bottom) / k,
          stat: stat ? parseFloat(getComputedStyle(stat).fontSize) : null,
          lines: Math.round(range.getBoundingClientRect().height / k / lineHeight),
        };
      }),
    );
  // カードを直接置くと、中身の幅に縮めて左右の余白の幅（56px）まで潰れ、字が 1 字ずつ折り返して数値も 0px になっていた。
  await expect(canvas.locator(".layout-center .card .stat-value")).toHaveCount(1, { timeout: 20_000 });
  const [alone] = await cards();
  expect(alone.width).toBeGreaterThan(600);
  expect(alone.stat).toBeGreaterThan(48);
  expect(alone.lines).toBe(1);
  expect(Math.abs(alone.gap - 32)).toBeLessThanOrEqual(1);
  // 段組に包んでも同じく潰れていた。段組は本文の幅いっぱいに取る。
  await open(1, ".layout-center > .cols");
  for (const c of await cards()) {
    expect(c.width).toBeGreaterThan(480);
    expect(c.lines).toBe(1);
    expect(Math.abs(c.gap - 32)).toBeLessThanOrEqual(1);
  }
  // 見出しが h1 でも間は 32px。縦に重ねたカードは、くっつけず 16px 離す。
  await open(2, ".layout-center > h1");
  const [first, second] = await cards();
  expect(first.width).toBeGreaterThan(600);
  expect(second.width).toBeGreaterThan(600);
  expect(Math.abs(first.gap - 32)).toBeLessThanOrEqual(1);
  expect(Math.abs(second.gap - 16)).toBeLessThanOrEqual(1);
  // div に包んだカードも潰さない。リードの後ろでも 32px 離す。
  await open(3, ".layout-center > .lead");
  const [wrapped] = await cards();
  expect(wrapped.width).toBeGreaterThan(600);
  expect(wrapped.lines).toBe(1);
  expect(Math.abs(wrapped.gap - 32)).toBeLessThanOrEqual(1);
  // 図も同じく縮んで、横棒が幅 0 で消えていた。本文の幅いっぱいに取る。
  await open(4, ".layout-center > .hbars");
  const bars = await canvas.locator(".layout-center .hbar-fill").evaluateAll((els) =>
    els.map((el) => el.getBoundingClientRect().width / (el.closest("section")!.getBoundingClientRect().width / 1280)),
  );
  expect(bars[0]).toBeGreaterThan(400);
  expect(bars[1]).toBeGreaterThan(100);
});

test("色面のカードを「card card-accent」と重ねて書いても、色面のカードと同じに描く（淡い縁が残らず、数値が地に溶けない）", async ({ page }) => {
  const bars = (cls: string) =>
    `<section class="layout-content"><h2>決めてほしいこと</h2><div class="cols">` +
    `<div class="${cls}"><p class="heading-bar">承認事項 1</p><h3>監視の外部委託</h3><p>年間 1,500 万円。</p></div>` +
    `<div class="card"><p class="heading-bar">承認事項 2</p><h3>通知の範囲</h3><p>52 社か 9 社か。</p></div></div></section>`;
  const message = (cls: string) =>
    `<section class="layout-message"><p class="statement">持ち出しは確認されなかった</p><div class="cols">` +
    `<div class="${cls}"><p class="stat-value">0<span class="unit">件</span></p><p class="stat-label">確認された持ち出し</p></div>` +
    `<div class="${cls}"><h3>次に決めること</h3><p class="lead">通知の範囲</p><p>52 社か 9 社か。</p></div></div></section>`;
  await openDeck(page, "card-accent-both", [bars("card card-accent"), bars("card-accent"), message("card card-accent"), message("card-accent")]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// 色面のカードごとの地・縁・高さ・幅と、中の見出し・リード・本文・数値の色。見出し帯があれば、カードの上端からの帯の位置も。
  const look = () =>
    canvas.locator("section .cols > .card-accent").evaluateAll((cards) =>
      cards.map((el) => {
        const color = (selector: string) => {
          const e = el.querySelector(selector);
          return e ? getComputedStyle(e).color : null;
        };
        const c = getComputedStyle(el);
        const box = el.getBoundingClientRect();
        const bar = el.querySelector(".heading-bar");
        return {
          bg: c.backgroundColor,
          border: `${c.borderTopWidth} ${c.borderTopStyle}`,
          height: Math.round(box.height),
          width: Math.round(box.width),
          h3: color("h3"),
          lead: color(".lead"),
          p: color("p:not([class])"),
          stat: color(".stat-value"),
          barTop: bar ? bar.getBoundingClientRect().top - box.top : null,
        };
      }),
    );
  /// n 番目のスライドを開き、そのスライドだけにある書き方のカードが現れてから測る。
  const open = async (n: number, only: string, count: number) => {
    await filmstrip.nth(n).click();
    await expect(canvas.locator(only)).toHaveCount(count, { timeout: 20_000 });
    return look();
  };
  // 見出し帯の段組: 淡いカードの縁が残らず（帯が縁の分だけ下がって、隣の淡いカードの帯と 1px ずれていた）、色面のカードと同じ。
  await expect(canvas.locator(".layout-content .card.card-accent")).toHaveCount(1, { timeout: 20_000 });
  const [both] = await look();
  expect(both.border).toBe("0px none");
  expect(both.barTop).toBe(0);
  expect([both]).toEqual(await open(1, ".layout-content .card-accent:not(.card)", 1));
  // 色面のスライドの段組: 淡いカードの文字色が当たって、数値が色面のカードの地と同じ差し色で消え、リード・本文の色も変わっていた。
  const bothMessage = await open(2, ".layout-message .card.card-accent", 2);
  expect(bothMessage[0].width).toBeGreaterThan(300);
  expect(bothMessage[0].stat).not.toBe(bothMessage[0].bg);
  expect(bothMessage).toEqual(await open(3, ".layout-message .card-accent:not(.card)", 2));
});

test("赤のアクセントのテーマでは、淡い地の数値を見出しの紺で描き（増えた売上や改善した率を赤字の警告に見せない）、色面の上の数値は色面の文字色にする", async ({ page }) => {
  await openDeck(page, "stat-color", [
    `<section class="layout-content"><h2>第3四半期の実績</h2><div class="cols">` +
      `<div class="card"><p class="stat-value">48.6<span class="unit">億円</span></p><p class="stat-label">売上</p></div>` +
      `<div class="card"><p class="stat-value">2.4<span class="unit">%</span></p><p class="stat-label">解約率</p></div>` +
      `<div class="card-accent"><p class="stat-value">214<span class="unit">社</span></p><p class="stat-label">新規顧客</p></div></div></section>`,
    `<section class="layout-split"><div class="panel"><h2>解約率が下がった</h2><p class="stat-value">2.4<span class="unit">%</span></p>` +
      `<div class="card"><p class="stat-value">214<span class="unit">社</span></p><p class="stat-label">新規顧客</p></div></div>` +
      `<div><h3>要因</h3><ul><li>導入支援の専任化</li></ul></div></section>`,
    `<section class="layout-section"><p class="section-num">02</p><h1>成長の実績</h1><p class="stat-value">48.6<span class="unit">億円</span></p>` +
      `<div class="card"><p class="stat-value">214<span class="unit">社</span></p><p class="stat-label">新規顧客</p></div></section>`,
    `<section class="layout-center"><h2>第3四半期の成果</h2><div class="cols"><div class="card"><p class="stat-value">112<span class="unit">%</span></p>` +
      `<p class="stat-label">前年同期比</p></div></div></section>`,
    `<section class="layout-cover"><div class="image-slot"></div><div class="cover-text"><h1>新工場が稼働した</h1>` +
      `<p class="stat-value">3<span class="unit">拠点</span></p>` +
      `<div class="card"><p class="stat-value">96<span class="unit">%</span></p><p class="stat-label">稼働率</p></div></div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// いま開いているスライドの数値（と単位）の色。
  const colors = () =>
    canvas.locator(".stat-value").evaluateAll((els) =>
      els.map((el) => [getComputedStyle(el).color, getComputedStyle(el.querySelector(".unit")!).color]),
    );
  const color = (selector: string) => canvas.locator(selector).evaluate((el) => getComputedStyle(el).color);
  /// n 番目のスライドを開き、そのスライドだけにある要素が現れるのを待つ。
  const open = async (n: number, only: string) => {
    await filmstrip.nth(n).click();
    await expect(canvas.locator(only)).toHaveCount(1, { timeout: 20_000 });
  };
  const blue = "rgb(37, 99, 235)";
  const white = "rgb(255, 255, 255)";
  const navy = "rgb(11, 37, 69)";
  const red = "rgb(200, 16, 46)";
  await expect(canvas.locator(".card .stat-value")).toHaveCount(2, { timeout: 20_000 });
  // 既定のテーマ（青のアクセント）: 淡い地の数値は従来どおりアクセント色、色面のカードは白。
  expect(await colors()).toEqual([[blue, blue], [blue, blue], [white, white]]);
  // 色面（アクセントと同じ青）に直に置いた数値は白（従来はアクセント色で、地に溶けて見えなかった）。
  await open(1, ".layout-split");
  expect((await colors())[0]).toEqual([white, white]);
  // 章扉に直に置いた数値も白。章扉に挿入した淡いカードの数値は、淡い地の色（アクセント）のまま。
  await open(2, ".layout-section");
  expect(await colors()).toEqual([[white, white], [blue, blue]]);

  await page.getByTestId("slide-theme").click();
  await page.getByTestId("slide-theme-navy").click();
  await page.keyboard.press("Escape");
  // 赤のアクセントのテーマ: 章扉に直に置いた数値は白のまま（紺の地に溶けない）。淡いカードの数値は紺（白で淡い地に溶けない）。
  await expect.poll(colors, { timeout: 20_000 }).toEqual([[white, white], [navy, navy]]);
  expect(await color(".layout-section .card .stat-label")).not.toBe(white);
  // 淡いカードの数値と単位は見出しの紺。色面のカードは白のまま。
  await open(0, ".layout-content");
  await expect.poll(colors, { timeout: 20_000 }).toEqual([[navy, navy], [navy, navy], [white, white]]);
  // 左右分割: 色面に直に置いた数値は白。色面の中の淡いカードは、数値もラベルも淡い地の色（従来は白い文字が淡い地に溶けていた）。
  // 数値以外の差し色（本文の小見出し）は赤のまま。
  await open(1, ".layout-split");
  expect(await colors()).toEqual([[white, white], [navy, navy]]);
  expect(await color(".panel .card .stat-label")).not.toBe(white);
  expect(await color(".layout-split > div:not(.panel) h3")).toBe(red);
  // 締めの中の淡いカードの数値も紺。
  await open(3, ".layout-center");
  expect(await colors()).toEqual([[navy, navy]]);
  // 全面写真の文の段: 写真に直に重ねた数値は白。そこに置いた淡いカードは、数値もラベルも淡い地の色（白で淡い地に溶けない）。
  await open(4, ".layout-cover");
  expect(await colors()).toEqual([[white, white], [navy, navy]]);
  expect(await color(".cover-text .card .stat-label")).not.toBe(white);
  // pptx: 数値の文字の色も同じ（淡いカードは紺、色面は白）。淡いカードのスライドには赤の文字が無い。
  const [cards, split] = await exportSlideXmls(page);
  /// その文字を持つランの文字色。
  const runColor = (xml: string, text: string) =>
    xml
      .split("<a:r>")
      .find((r) => r.includes(`<a:t>${text}</a:t>`))
      ?.match(/<a:solidFill><a:srgbClr val="(\w{6})"/)?.[1];
  expect([runColor(cards, "48.6"), runColor(cards, "2.4"), runColor(cards, "214")]).toEqual(["0B2545", "0B2545", "FFFFFF"]);
  expect(cards).not.toContain('val="C8102E"');
  expect([runColor(split, "2.4"), runColor(split, "214")]).toEqual(["FFFFFF", "0B2545"]);
});

test("折れ線グラフは線と点だけを画像にし、値・項目名は編集できる文字のまま pptx に入る", async ({ page }) => {
  const col = (value: string, h: number, label: string, dim = true) =>
    `<div class="line-col${dim ? " dim" : ""}"><p class="line-value">${value}<span class="unit">万人</span></p>` +
    `<div class="line-dot h-${h}"></div><p class="line-label">${label}</p></div>`;
  await openDeck(page, "pptx-line", [
    `<section class="layout-content"><h2>利用者の推移</h2><div class="line-chart">${col("120", 25, "2021年")}${col("260", 55, "2022年")}${col("470", 100, "2023年", false)}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".line-dot")).toHaveCount(3, { timeout: 20_000 });

  const zip = await exportPptx(page);
  const xml = await zip.file("ppt/slides/slide1.xml")!.async("string");
  // 値・単位・項目名は文字として 1 度ずつ入る（グラフごと画像にしない・同じ文字を二重に入れない）。
  const count = (text: string) => xml.split(`<a:t>${text}</a:t>`).length - 1;
  for (const text of ["120", "260", "470", "2021年", "2022年", "2023年"]) expect(count(text)).toBe(1);
  expect(count("万人")).toBe(3);
  // 線と点は 1 枚の画像になり、そこには値の文字を焼き込まない（文字が二重に出ない）。
  const pics = xml.match(/<p:pic>/g) ?? [];
  expect(pics).toHaveLength(1);
  const media = await Promise.all(
    Object.keys(zip.files)
      .filter((f) => f.startsWith("ppt/media/") && !zip.files[f].dir)
      .map((f) => zip.files[f].async("base64")),
  );
  expect(media).toHaveLength(1);
  // 画像は横長（グラフの幅いっぱい）で、線と点がアクセント色（既定のテーマの青）で描かれている。
  const shape = await page.evaluate(async (b64) => {
    const img = new Image();
    img.src = `data:image/png;base64,${b64}`;
    await img.decode();
    const c = document.createElement("canvas");
    c.width = img.naturalWidth;
    c.height = img.naturalHeight;
    const g = c.getContext("2d")!;
    g.drawImage(img, 0, 0);
    const d = g.getImageData(0, 0, c.width, c.height).data;
    let colored = 0;
    for (let i = 0; i < d.length; i += 4) if (d[i + 3] > 200 && d[i + 2] > 150 && d[i] < 120) colored++;
    return { ratio: c.width / c.height, colored };
  }, media[0]);
  expect(shape.ratio).toBeGreaterThan(2);
  expect(shape.colored).toBeGreaterThan(200);
});

test("zoom を付けた折れ線は点の最小から縦軸の下端を上げ、横線に省略の印を入れる（付けない・低い点・高さの無い点は 0 から）", async ({ page }) => {
  const chart = (hs: (number | null)[], zoom = true) =>
    `<section class="layout-content"><h2>推移 ${hs.join("・")}${zoom ? " zoom" : ""}</h2><div class="line-chart${zoom ? " zoom" : ""}">${hs
      .map(
        (h, i) =>
          `<div class="line-col"><p class="line-value">${i + 1}</p><div class="line-dot${h === null ? "" : ` h-${h}`}"></div><p class="line-label">${i + 1}月</p></div>`,
      )
      .join("")}</div></section>`;
  // [点の高さ, zoom, 縦軸の下端]。下端は、最小の点が [下端, 100] の 1/3 より上に来る一番高い候補。
  const cases: [(number | null)[], boolean, number][] = [
    [[93, 95, 98, 100], true, 85],
    [[81, 90, 100], true, 70],
    [[100, 89], true, 80],
    [[90, 100], true, 85],
    [[93, 95, 98, 100], false, 0],
    [[25, 55, 100], true, 0],
    [[96, null, 100], true, 0],
  ];
  // 点の無い列（既定の高さ 50）が混ざった折れ線（最後のスライド）。
  const dotless =
    `<section class="layout-content"><h2>点の無い列</h2><div class="line-chart zoom">` +
    `<div class="line-col"><p class="line-value">1</p><div class="line-dot h-93"></div><p class="line-label">1月</p></div>` +
    `<div class="line-col"><p class="line-value">2</p><p class="line-label">2月</p></div>` +
    `<div class="line-col"><p class="line-value">3</p><div class="line-dot h-100"></div><p class="line-label">3月</p></div></div></section>`;
  await openDeck(page, "line-zoom", [...cases.map(([hs, zoom]) => chart(hs, zoom)), dotless]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  for (const [i, [hs, , lo]] of cases.entries()) {
    await page.getByTestId("slide-filmstrip").getByRole("option").nth(i).click();
    await expect(canvas.locator("h2")).toHaveText(`推移 ${hs.join("・")}${cases[i][1] ? " zoom" : ""}`, { timeout: 20_000 });
    const got = await canvas.locator(".line-chart").evaluate((chart) => {
      const label = chart.querySelector<HTMLElement>(".line-label")!;
      // 編集画面は縮めて描くので、画面上の長さをスライドの座標（幅 1280）に直す。
      const scale = chart.closest("section")!.getBoundingClientRect().width / 1280;
      const axis = label.getBoundingClientRect().top / scale;
      const max = parseFloat(getComputedStyle(chart).getPropertyValue("--chart-max"));
      const dots = [...chart.querySelectorAll(".line-dot")].map((d) => {
        const seg = getComputedStyle(d, "::before");
        const m = seg.transform === "none" ? [1, 0] : seg.transform.match(/matrix\(([^,]+), ([^,]+)/)!.slice(1).map(Number);
        return { y: d.getBoundingClientRect().top / scale, sin: m[1], len: parseFloat(seg.width), on: seg.content !== "none" };
      });
      const mark = getComputedStyle(label, "::before");
      const rest = getComputedStyle(label, "::after");
      // pptx では文字と罫を隠して線と点を画像にするので、項目名を隠しても印と引き直した横線は残る。
      label.style.visibility = "hidden";
      const kept = [mark.visibility, rest.visibility];
      label.style.visibility = "";
      return {
        axis,
        max,
        dots,
        rule: getComputedStyle(label).borderTopColor,
        next: getComputedStyle(chart.querySelectorAll(".line-label")[1]).borderTopColor,
        mark: mark.content !== "none" ? mark.transform : null,
        rest: rest.content !== "none" ? { color: rest.backgroundColor, left: parseFloat(rest.left), height: parseFloat(rest.height) } : null,
        kept,
      };
    });
    // 点の高さは (h - 下端) / (100 - 下端) の割合。高さの無い点は既定の 50。
    for (const [j, h] of hs.entries()) {
      expect(got.axis - got.dots[j].y, `slide ${i} dot ${j}`).toBeCloseTo((got.max * ((h ?? 50) - lo)) / (100 - lo), 0);
    }
    // 線分は次の点の中心へ向かい、その円の縁で止まる（線の長さ＋点の径が中心どうしの距離）。
    for (const [j, d] of got.dots.slice(0, -1).entries()) {
      expect(d.on).toBe(true);
      expect(Math.abs(d.sin * (d.len + 18) - (got.dots[j + 1].y - d.y)), `slide ${i} seg ${j}`).toBeLessThan(1.5);
    }
    // 下端を上げたときだけ、最初の列の横線を印の右から引き直し、左端に斜めの省略の印を入れる（横線を 0 と
    // 読まれないように。地で塗り隠さないので、色面の地でも線が切れる）。上げないときは横線をそのまま引く。
    expect(got.next, `slide ${i} next rule`).not.toBe("rgba(0, 0, 0, 0)");
    expect(got.mark !== null, `slide ${i} mark`).toBe(lo > 0);
    if (got.mark) {
      expect(got.mark).toMatch(/^matrix\(1, 0, -0\.5\d*, 1/);
      expect(got.rule).toBe("rgba(0, 0, 0, 0)");
      expect(got.rest).toEqual({ color: got.next, left: 18, height: 2 });
      expect(got.kept).toEqual(["visible", "visible"]);
    } else {
      expect(got.rule).toBe(got.next);
      expect(got.rest).toBeNull();
    }
  }

  // 点の無い列があっても、値と線は下端より下（図の外）へ出ない（値は横線より上に収まる）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(cases.length).click();
  await expect(canvas.locator("h2")).toHaveText("点の無い列", { timeout: 20_000 });
  const inside = await canvas.locator(".line-chart").evaluate((chart) => {
    const axis = chart.querySelector(".line-label")!.getBoundingClientRect().top;
    const top = chart.closest("section")!.getBoundingClientRect().top;
    return [...chart.querySelectorAll(".line-value")].map((v) => {
      const r = v.getBoundingClientRect();
      return r.top >= top && r.bottom <= axis + 1;
    });
  });
  expect(inside).toEqual([true, true, true]);

  // pptx: 線と点の画像に、下端を上げた図だけ左下に印と引き直した横線が入る（項目名と罫は隠して画像にするので、
  // 印を項目名の疑似要素のまま隠すと、pptx では横線が 0 に見える）。下端を上げない図の同じ所は空いている。
  const zip = await exportPptx(page);
  const leftBottomInk = async (slide: number) => {
    const rels = await zip.file(`ppt/slides/_rels/slide${slide}.xml.rels`)!.async("string");
    const target = rels.match(/Target="\.\.\/media\/([^"]+)"/)![1];
    const b64 = await zip.file(`ppt/media/${target}`)!.async("base64");
    return page.evaluate(async (data) => {
      const img = new Image();
      img.src = `data:image/png;base64,${data}`;
      await img.decode();
      const c = document.createElement("canvas");
      c.width = img.naturalWidth;
      c.height = img.naturalHeight;
      const g = c.getContext("2d")!;
      g.drawImage(img, 0, 0);
      // 図の左端から 3% ・下から 25% の範囲（最初の点は列の中央にあるので、点と線は入らない）。
      const w = Math.ceil(c.width * 0.03);
      const h = Math.ceil(c.height * 0.25);
      const d = g.getImageData(0, c.height - h, w, h).data;
      let ink = 0;
      for (let i = 0; i < d.length; i += 4) if (d[i + 3] > 128) ink++;
      return ink;
    }, b64);
  };
  expect(await leftBottomInk(1)).toBeGreaterThan(20);
  expect(await leftBottomInk(5)).toBe(0);
});

test("すべての片を強調した構成比は 2 つ目から順に差し色を淡くし、灰色の片がある輪は変えない", async ({ page }) => {
  const item = (label: string, p: number, at: number, dim = false) =>
    `<div class="donut-item${dim ? " dim" : ""}"><div class="donut-slice${at ? ` at-${at}` : ""} p-${p}"></div>` +
    `<p class="donut-label">${label}</p><p class="donut-value">${p}<span class="unit">%</span></p></div>`;
  await openDeck(page, "donut-accent-tones", [
    `<section class="layout-content"><h2>原因の内訳</h2><div class="cols">` +
      `<div><div class="donut">${item("取り違え", 46, 0)}${item("数量違い", 22, 46)}${item("入れ忘れ", 14, 68)}${item("貼り違い", 11, 82)}${item("その他", 7, 93)}</div></div>` +
      `<div><div class="donut">${item("法人", 45, 0)}${item("個人", 30, 45)}${item("保守", 15, 75, true)}${item("物販", 10, 90, true)}</div></div>` +
      `</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".donut-slice")).toHaveCount(9, { timeout: 20_000 });
  // 色見本（::before）の色を [r, g, b] で読む。片は同じ --slice で塗るので、色見本の色が片の色。
  const swatches = (n: number) =>
    canvas
      .locator(".donut")
      .nth(n)
      .locator(".donut-item")
      .evaluateAll((els) =>
        els.map((el) => {
          // color-mix の結果は oklab(...) の文字で返ることがあるので、1 画素に塗って sRGB で読む。
          const g = document.createElement("canvas").getContext("2d", { willReadFrequently: true })!;
          g.fillStyle = getComputedStyle(el, "::before").backgroundColor;
          g.fillRect(0, 0, 1, 1);
          return Array.from(g.getImageData(0, 0, 1, 1).data.slice(0, 3));
        }),
      );
  const accent = await canvas.locator("section").evaluate((el) => {
    const probe = document.createElement("i");
    probe.style.color = "var(--slide-accent)";
    el.appendChild(probe);
    const g = document.createElement("canvas").getContext("2d", { willReadFrequently: true })!;
    g.fillStyle = getComputedStyle(probe).color;
    probe.remove();
    g.fillRect(0, 0, 1, 1);
    return Array.from(g.getImageData(0, 0, 1, 1).data.slice(0, 3));
  });
  const near = (a: number[], b: number[]) => a.every((v, i) => Math.abs(v - b[i]) <= 2);
  const sum = (c: number[]) => c[0] + c[1] + c[2];

  // すべて強調した輪: 1 つ目は差し色のまま、2 つ目から順に明るくなる（隣どうしが同じ色にならない。差は混ぜる割合の
  // 刻みが最も小さい所でも RGB の和で 10 を超える）。
  const all = await swatches(0);
  expect(near(all[0], accent)).toBe(true);
  for (let i = 1; i < all.length; i++) expect(sum(all[i])).toBeGreaterThan(sum(all[i - 1]) + 10);
  // 淡くしても差し色の色味が残る（灰色にしない）。
  for (const c of all) expect(Math.max(...c) - Math.min(...c)).toBeGreaterThan(40);

  // 灰色の片がある輪: 強調した片はどれも差し色のまま（淡くすると、地の透明な色面で灰色の片より薄く見える）、
  // 灰色の片は灰色の濃淡のまま。
  const mixed = await swatches(1);
  expect(near(mixed[0], accent)).toBe(true);
  expect(near(mixed[1], accent)).toBe(true);
  const spread = (c: number[]) => Math.max(...c) - Math.min(...c);
  for (const c of mixed.slice(2)) expect(spread(c)).toBeLessThan(spread(accent) / 2);
  expect(sum(mixed[3])).toBeGreaterThan(sum(mixed[2]));
});

test("構成比は輪と色見本だけを画像にし、項目名・値は編集できる文字のまま pptx に入る", async ({ page }) => {
  const item = (label: string, p: number, at: number, dim = true) =>
    `<div class="donut-item${dim ? " dim" : ""}"><div class="donut-slice${at ? ` at-${at}` : ""} p-${p}"></div>` +
    `<p class="donut-label">${label}</p><p class="donut-value">${p}<span class="unit">%</span></p></div>`;
  await openDeck(page, "pptx-donut", [
    `<section class="layout-content"><h2>売上の内訳</h2><div class="donut">${item("法人", 55, 0, false)}${item("個人", 30, 55)}${item("保守", 15, 85)}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".donut-slice")).toHaveCount(3, { timeout: 20_000 });
  // 輪の中心と右端の、グラフ（画像にする範囲）の中での位置（幅・高さに対する比）。
  const ring = await canvas.locator(".donut").evaluate((el) => {
    const d = el.getBoundingClientRect();
    const r = el.querySelector(".donut-slice")!.getBoundingClientRect();
    return {
      x: (r.left + r.width / 2 - d.left) / d.width,
      y: (r.top + r.height / 2 - d.top) / d.height,
      right: (r.right - d.left) / d.width,
    };
  });

  const zip = await exportPptx(page);
  const xml = await zip.file("ppt/slides/slide1.xml")!.async("string");
  // 項目名・値・単位は文字として 1 度ずつ入る（グラフごと画像にしない・同じ文字を二重に入れない）。
  const count = (text: string) => xml.split(`<a:t>${text}</a:t>`).length - 1;
  for (const text of ["法人", "個人", "保守", "55", "30", "15"]) expect(count(text)).toBe(1);
  expect(count("%")).toBe(3);
  // 輪と色見本は 1 枚の画像になる（片ごとに画像にしない）。
  expect(xml.match(/<p:pic>/g) ?? []).toHaveLength(1);
  const media = await Promise.all(
    Object.keys(zip.files)
      .filter((f) => f.startsWith("ppt/media/") && !zip.files[f].dir)
      .map((f) => zip.files[f].async("base64")),
  );
  expect(media).toHaveLength(1);
  // 画像には輪と色見本がアクセント色（既定のテーマの青）で描かれ、輪の中心は抜けている。凡例の文字は焼き込まない
  // （輪より右には色見本しか無いので、濃い色の画素がほぼ無い）。
  const shape = await page.evaluate(
    async ({ b64, ring }) => {
      const img = new Image();
      img.src = `data:image/png;base64,${b64}`;
      await img.decode();
      const c = document.createElement("canvas");
      c.width = img.naturalWidth;
      c.height = img.naturalHeight;
      const g = c.getContext("2d")!;
      g.drawImage(img, 0, 0);
      const d = g.getImageData(0, 0, c.width, c.height).data;
      const at = (x: number, y: number) => d.slice((y * c.width + x) * 4, (y * c.width + x) * 4 + 4);
      let blue = 0;
      let blueRight = 0;
      let darkRight = 0;
      for (let y = 0; y < c.height; y++) {
        for (let x = 0; x < c.width; x++) {
          const [r, gr, b, a] = at(x, y);
          if (a > 200 && b > 150 && r < 120) blue++;
          if (x > c.width * (ring.right + 0.05) && a > 200 && b > 150 && r < 120) blueRight++;
          if (x > c.width * (ring.right + 0.05) && a > 200 && r + gr + b < 200) darkRight++;
        }
      }
      const center = at(Math.round(c.width * ring.x), Math.round(c.height * ring.y));
      return { blue, blueRight, darkRight, centerAlpha: center[3] };
    },
    { b64: media[0], ring },
  );
  expect(shape.blue).toBeGreaterThan(500);
  expect(shape.darkRight).toBeLessThan(20);
  // 凡例の色見本（強調する項目はアクセント色）は画像に入る。
  expect(shape.blueRight).toBeGreaterThan(50);
  expect(shape.centerAlpha).toBeLessThan(30);
});

test("タイムラインは点と線だけを画像にし、時期・見出し・説明は編集できる文字のまま pptx に入る", async ({ page }) => {
  const milestone = (date: string, title: string, text: string, cls = "") =>
    `<div class="milestone${cls ? ` ${cls}` : ""}"><p class="milestone-date">${date}</p><h3>${title}</h3><p>${text}</p></div>`;
  await openDeck(page, "pptx-timeline", [
    `<section class="layout-content"><h2>沿革</h2><div class="timeline">${milestone("2023年", "創業", "3 名で始める", "dim")}${milestone("2024年", "製品公開", "最初の 12 社")}${milestone("2025年", "海外へ", "2 拠点で提供", "plan")}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".milestone")).toHaveCount(3, { timeout: 20_000 });

  const zip = await exportPptx(page);
  const xml = await zip.file("ppt/slides/slide1.xml")!.async("string");
  // 時期・見出し・説明は文字として 1 度ずつ入る（図ごと画像にしない・同じ文字を二重に入れない）。
  const count = (text: string) => xml.split(`<a:t>${text}</a:t>`).length - 1;
  for (const text of ["2023年", "2024年", "2025年", "創業", "製品公開", "海外へ", "3 名で始める", "最初の 12 社", "2 拠点で提供"]) {
    expect(count(text)).toBe(1);
  }
  // 点と線は 1 枚の画像になり、そこには文字を焼き込まない。
  expect(xml.match(/<p:pic>/g) ?? []).toHaveLength(1);
  const media = await Promise.all(
    Object.keys(zip.files)
      .filter((f) => f.startsWith("ppt/media/") && !zip.files[f].dir)
      .map((f) => zip.files[f].async("base64")),
  );
  expect(media).toHaveLength(1);
  // 画像は横長で、いまの節目の点がアクセント色（既定のテーマの青）で描かれ、濃い文字の画素はほぼ無い。
  const shape = await page.evaluate(async (b64) => {
    const img = new Image();
    img.src = `data:image/png;base64,${b64}`;
    await img.decode();
    const c = document.createElement("canvas");
    c.width = img.naturalWidth;
    c.height = img.naturalHeight;
    const g = c.getContext("2d")!;
    g.drawImage(img, 0, 0);
    const d = g.getImageData(0, 0, c.width, c.height).data;
    let blue = 0;
    let dark = 0;
    for (let i = 0; i < d.length; i += 4) {
      if (d[i + 3] > 200 && d[i + 2] > 150 && d[i] < 120) blue++;
      if (d[i + 3] > 200 && d[i] + d[i + 1] + d[i + 2] < 200) dark++;
    }
    return { ratio: c.width / c.height, blue, dark };
  }, media[0]);
  expect(shape.ratio).toBeGreaterThan(2);
  expect(shape.blue).toBeGreaterThan(200);
  expect(shape.dark).toBeLessThan(20);
});

test("上に余白のあるタイムライン（結論の帯の前）も、pptx の点と線の画像を時期と見出しの間に置く", async ({ page }) => {
  const milestone = (date: string, title: string, cls = "") =>
    `<div class="milestone${cls ? ` ${cls}` : ""}"><p class="milestone-date">${date}</p><h3>${title}</h3><p>説明</p></div>`;
  await openDeck(page, "pptx-timeline-margin", [
    `<section class="layout-content"><h2>沿革</h2><p class="lead">3 年の歩み。</p><div class="timeline">${milestone("2023年", "創業", "dim")}${milestone("2024年", "製品公開", "dim")}${milestone("2025年", "海外へ")}</div><p class="takeaway">結論の帯</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".milestone")).toHaveCount(3, { timeout: 20_000 });
  await canvas.locator(".timeline").evaluate((el) => el.ownerDocument.fonts.ready.then(() => true));
  // 描画面の、いまの節目の点の中心（時期の下端と見出しの上端の中ほど）の高さ（スライドの 720px に対する px）と、年表の上の余白。
  const html = await canvas.locator(".timeline").evaluate((tl) => {
    const s = tl.closest("section")!.getBoundingClientRect();
    const now = tl.querySelector(".milestone:not(.dim)")!;
    const date = now.querySelector(".milestone-date")!.getBoundingClientRect();
    const h3 = now.querySelector("h3")!.getBoundingClientRect();
    const scale = 720 / s.height;
    return { dot: ((date.bottom + h3.top) / 2 - s.top) * scale, margin: parseFloat(getComputedStyle(tl).marginTop) };
  });
  // 前提: この年表は上に余白を持つ（余白の無い年表では、画像の中身がずれない）。
  expect(html.margin).toBeGreaterThan(24);

  const zip = await exportPptx(page);
  const xml = await zip.file("ppt/slides/slide1.xml")!.async("string");
  const pics = xml.match(/<p:pic>[\s\S]*?<\/p:pic>/g) ?? [];
  expect(pics).toHaveLength(1);
  const xfrm = /<a:off x="(\d+)" y="(\d+)"\/>\s*<a:ext cx="(\d+)" cy="(\d+)"\/>/.exec(pics[0]!)!;
  const [top, height] = [Number(xfrm[2]) / 9525, Number(xfrm[4]) / 9525];
  const media = Object.keys(zip.files).filter((f) => f.startsWith("ppt/media/") && !zip.files[f].dir);
  expect(media).toHaveLength(1);
  // 画像の中の、いまの節目の点（アクセント色（既定のテーマの青）の画素）の中心の高さ（画像の高さに対する比）。
  const dotAt = await page.evaluate(async (b64) => {
    const img = new Image();
    img.src = `data:image/png;base64,${b64}`;
    await img.decode();
    const c = document.createElement("canvas");
    c.width = img.naturalWidth;
    c.height = img.naturalHeight;
    const g = c.getContext("2d")!;
    g.drawImage(img, 0, 0);
    const d = g.getImageData(0, 0, c.width, c.height).data;
    let sum = 0;
    let n = 0;
    for (let i = 0; i < d.length; i += 4) {
      if (d[i + 3] > 200 && d[i + 2] > 150 && d[i] < 120) {
        sum += Math.floor(i / 4 / c.width);
        n++;
      }
    }
    return n ? sum / n / c.height : -1;
  }, await zip.file(media[0])!.async("base64"));
  expect(dotAt).toBeGreaterThan(0);
  // pptx の点は描画面の点と同じ高さにある（年表の上の余白の分、下にずれない）。
  expect(Math.abs(top + dotAt * height - html.dot)).toBeLessThan(6);
});

test("pptx の 1 行の短いラベルは折り返さず、長い 1 行は横の空き（節目の列・カードの地）まで枠を広げる", async ({ page }) => {
  const milestone = (date: string, title: string) =>
    `<div class="milestone"><p class="milestone-date">${date}</p><h3>${title}</h3><p>説明</p></div>`;
  await openDeck(page, "pptx-oneline-room", [
    `<section class="layout-content"><h2>当日の経過</h2><div class="timeline">${milestone("9:40", "検知")}${milestone("2027年10月上旬", "公開")}${milestone("13:47", "復旧")}</div></section>`,
    '<section class="layout-content"><h2>初年度の予算</h2><div class="cols">' +
      '<div class="card"><p class="stat-value">2,250<span class="unit">万円</span></p><p class="stat-label">初年度予算</p><p>初期費用と年額の合計</p></div>' +
      '<div class="card"><p class="stat-value">55<span class="unit">%</span></p><p class="stat-label">自動回答</p><p>定型の問い合わせ</p></div>' +
      '<div class="card"><p class="stat-value">3<span class="unit">カ月</span></p><p class="stat-label">開始まで</p><p>契約から利用開始まで</p></div></div></section>',
    '<section class="layout-content"><h2>地域別の売上</h2><div class="hbars">' +
      '<div class="hbar"><p class="hbar-label">首都圏の直営店舗合計</p><div class="hbar-fill w-100"></div><p class="hbar-value">21.4<span class="unit">億円</span></p></div>' +
      '<div class="hbar"><p class="hbar-label">関西</p><div class="hbar-fill w-62"></div><p class="hbar-value">13.3<span class="unit">億円</span></p></div></div></section>',
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".milestone")).toHaveCount(3, { timeout: 20_000 });
  await canvas.locator(".timeline").evaluate((el) => el.ownerDocument.fonts.ready.then(() => true));
  // 描画面の、長い時期の字の箱と、その節目の列（スライドの幅 1280px に対する px）。
  const html = await canvas.locator(".milestone").nth(1).evaluate((m) => {
    const s = m.closest("section")!.getBoundingClientRect();
    const k = 1280 / s.width;
    const col = m.getBoundingClientRect();
    const date = m.querySelector(".milestone-date")!.getBoundingClientRect();
    return { colLeft: (col.left - s.left) * k, colRight: (col.right - s.left) * k, dateW: date.width * k };
  });
  // 前提: 時期の字の箱は列より十分に狭い（広げる余地がある）。
  expect(html.dateW).toBeLessThan(html.colRight - html.colLeft - 40);

  // 2 枚目: カードの添え書き（1 行）と、カードの枠線の内側（内側の余白を含む）の左右の端。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".card")).toHaveCount(3, { timeout: 20_000 });
  const card = await canvas.locator(".card").first().evaluate((c) => {
    const s = c.closest("section")!.getBoundingClientRect();
    const k = 1280 / s.width;
    const box = c.getBoundingClientRect();
    const cs = getComputedStyle(c);
    const note = c.querySelector("p:last-child")!;
    const range = note.ownerDocument.createRange();
    range.selectNodeContents(note);
    return {
      left: (box.left - s.left + parseFloat(cs.borderLeftWidth)) * k,
      right: (box.right - s.left - parseFloat(cs.borderRightWidth)) * k,
      padding: parseFloat(cs.paddingLeft),
      lines: new Set(Array.from(range.getClientRects()).map((q) => Math.round(q.top))).size,
      tall: note.getBoundingClientRect().height > parseFloat(getComputedStyle(note).lineHeight) * 1.3,
    };
  });
  // 前提: 添え書きの字は 1 行で、箱は段の間でそろえた高さ（字より高い）を持ち、カードに内側の余白がある。
  expect(card.lines).toBe(1);
  expect(card.tall).toBe(true);
  expect(card.padding).toBeGreaterThan(8);

  // 3 枚目: 横棒の名前（1 行・8 字超）と、すぐ右の棒の左端。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(2).click();
  await expect(canvas.locator(".hbar")).toHaveCount(2, { timeout: 20_000 });
  const bar = await canvas.locator(".hbar").first().evaluate((row) => {
    const s = row.closest("section")!.getBoundingClientRect();
    const k = 1280 / s.width;
    return {
      labelRight: (row.querySelector(".hbar-label")!.getBoundingClientRect().right - s.left) * k,
      fillLeft: (row.querySelector(".hbar-fill")!.getBoundingClientRect().left - s.left) * k,
    };
  });
  // 前提: 名前と棒の間に空きがある。
  expect(bar.fillLeft - bar.labelRight).toBeGreaterThan(8);

  const xmls = await exportSlideXmls(page);
  const emu = 12192000 / 1280;
  const shape = (text: string, xml = xmls[0]) => {
    const sp = (xml.match(/<p:sp>[\s\S]*?<\/p:sp>/g) ?? []).find(
      (s) => [...s.matchAll(/<a:t>([^<]*)<\/a:t>/g)].map((m) => m[1]).join("") === text,
    );
    expect(sp, text).toBeTruthy();
    const off = /<a:off x="(\d+)" y="\d+"\/>\s*<a:ext cx="(\d+)"/.exec(sp!)!;
    return { x: Number(off[1]) / emu, w: Number(off[2]) / emu, nowrap: /<a:bodyPr[^>]*\bwrap="none"/.test(sp!) };
  };
  // 短い時期（8 字以下）は折り返さない（Yu Gothic の無い環境で「9:4｜0」と割れていた）。
  expect(shape("9:40").nowrap).toBe(true);
  expect(shape("13:47").nowrap).toBe(true);
  // 長い時期は折り返す枠のまま、節目の列の幅まで広げる（隣の列へは広げない）。
  const long = shape("2027年10月上旬");
  expect(long.nowrap).toBe(false);
  expect(long.x).toBeGreaterThan(html.colLeft - 2);
  expect(long.x + long.w).toBeLessThan(html.colRight + 2);
  expect(long.w).toBeGreaterThan(html.colRight - html.colLeft - 2);
  // カードの添え書きは、カードの地の上（内側の余白まで）に広げる（内容領域の幅だけでは書体差の分が足りず、
  // 「…1,050万｜円」のように最後の字が次の行へ落ちた）。カードの外へは広げない。
  const note = shape("初期費用と年額の合計", xmls[1]);
  expect(note.nowrap).toBe(false);
  expect(Math.abs(note.x - card.left)).toBeLessThan(2);
  expect(Math.abs(note.x + note.w - card.right)).toBeLessThan(2);
  // 横棒の名前は、横に並ぶ棒の手前まで広げる（棒の上へは広げない）。
  const label = shape("首都圏の直営店舗合計", xmls[2]);
  expect(Math.abs(label.x + label.w - bar.fillLeft)).toBeLessThan(2);
});

test("結論の帯が続くタイムラインは、残りの高さの中ほどに置いて帯を下へ送る（帯の後ろに本文があれば従来どおり）", async ({ page }) => {
  const milestone = (date: string, title: string) =>
    `<div class="milestone plan"><p class="milestone-date">${date}</p><h3>${title}</h3><p>説明</p></div>`;
  const timeline = `<div class="timeline">${["2027年4月", "2027年10月", "2028年1月"].map((d) => milestone(d, `段階${d}`)).join("")}</div>`;
  await openDeck(page, "timeline-takeaway", [
    `<section class="layout-content"><h2>日程</h2><p class="lead">発注から本稼働まで。</p>${timeline}<p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>日程と補足</h2>${timeline}<p class="takeaway">結論の帯</p><p>帯の後ろの段落</p></section>`,
    `<section class="layout-content"><h2>日程と注記</h2><p class="lead">発注から本稼働まで。</p>${timeline}<p class="takeaway">結論の帯</p><p class="footnote">出典</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  /// スライドの座標（px・高さ 720）での、年表の箱と中身（最初の時期の上端〜最後の説明の下端）、結論の帯の位置。
  const measure = () =>
    canvas.locator(".timeline").evaluate((tl) => {
      const section = tl.closest("section")!.getBoundingClientRect();
      const k = section.height / 720;
      const y = (v: number) => (v - section.top) / k;
      const box = tl.getBoundingClientRect();
      const dates = Array.from(tl.querySelectorAll(".milestone-date")).map((el) => el.getBoundingClientRect().top);
      const texts = Array.from(tl.querySelectorAll(".milestone > p:last-child")).map((el) => el.getBoundingClientRect().bottom);
      const band = tl.nextElementSibling!.getBoundingClientRect();
      return {
        boxTop: y(box.top),
        boxBottom: y(box.bottom),
        contentTop: y(Math.min(...dates)),
        contentBottom: y(Math.max(...texts)),
        bandTop: y(band.top),
        bandBottom: y(band.bottom),
      };
    });
  await expect(canvas.locator(".lead")).toHaveCount(1, { timeout: 20_000 });
  const filled = await measure();
  // 帯は下へ送られ、帯の下に大きな空きが残らない（中身の高さで止めると帯の下端は 562px で、下に 158px が空いた）。
  expect(filled.bandBottom).toBeGreaterThan(600);
  // 年表の中身は箱の中ほどにある（上下の空きの差が 2px 以内）。帯との間は 48px のまま。
  expect(Math.abs(filled.contentTop - filled.boxTop - (filled.boxBottom - filled.contentBottom))).toBeLessThanOrEqual(2);
  expect(filled.contentTop - filled.boxTop).toBeGreaterThan(20);
  expect(Math.abs(filled.bandTop - filled.boxBottom - 48)).toBeLessThanOrEqual(1);
  // 帯の後ろに本文が続くなら、年表は中身の高さのまま（帯の後ろの本文の場所を奪わない）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".takeaway + p")).toHaveCount(1, { timeout: 20_000 });
  const plain = await measure();
  expect(plain.boxBottom - plain.contentBottom).toBeLessThanOrEqual(2);
  expect(Math.abs(plain.bandTop - plain.boxBottom - 48)).toBeLessThanOrEqual(1);
  // 帯の後ろが注記だけなら広げる。帯は注記に重ならない（注記のあるスライドは下の余白が広い）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(2).click();
  await expect(canvas.locator(".footnote")).toHaveCount(1, { timeout: 20_000 });
  const noted = await measure();
  const footnoteTop = await canvas.locator(".footnote").evaluate((el) => {
    const section = el.closest("section")!.getBoundingClientRect();
    return (el.getBoundingClientRect().top - section.top) / (section.height / 720);
  });
  expect(noted.bandBottom).toBeGreaterThan(560);
  expect(noted.bandBottom).toBeLessThan(footnoteTop);
  expect(Math.abs(noted.contentTop - noted.boxTop - (noted.boxBottom - noted.contentBottom))).toBeLessThanOrEqual(2);
});

test("本文が下の余白に届くときは結論の帯との間を詰めて帯を余白の内側に収め、余裕があれば 48px あける", async ({ page }) => {
  const card = (cls: string, value: string, label: string, extra: string) =>
    `<div class="${cls}"><p class="stat-value">${value}<span class="unit">億円</span></p><p class="stat-label">${label}</p>${extra}</div>`;
  const lead = `<p class="lead">来月の発注と発売時の広告は、上市計画の実行に必要な投資です。投資額と販売目標の試算を踏まえ、今回の会議で可否をご判断ください。</p>`;
  const tall = `<div class="cols">${card("card", "3.2", "設備の更新", "<p>来月発注・春に稼働</p><ul><li>設備の発注の承認</li></ul>")}${card("card card-accent", "1.6", "発売時の広告", "<p>全国発売に向けた広告</p><ul><li>広告費の承認</li></ul>")}</div>`;
  const short = `<div class="cols">${card("card", "3.2", "設備の更新", "")}${card("card card-accent", "1.6", "発売時の広告", "")}</div>`;
  await openDeck(page, "band-gap", [
    `<section class="layout-content"><h2>設備と広告の承認</h2>${lead}${tall}<p class="takeaway">設備の発注と発売時の広告費の承認をお願いします。</p></section>`,
    `<section class="layout-content"><h2>設備と広告の金額</h2>${short}<p class="takeaway">設備の発注と発売時の広告費の承認をお願いします。</p></section>`,
    `<section class="layout-content"><h2>二つの結論</h2><ul><li>設備の更新</li></ul><p class="takeaway">一つ目の結論</p><ul><li>発売時の広告</li></ul><p class="takeaway">二つ目の結論</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  /// スライドの座標（px・高さ 720）での、段組の下端と結論の帯の上端・下端。
  const measure = () =>
    canvas.locator(".takeaway").evaluate((band) => {
      const section = band.closest("section")!.getBoundingClientRect();
      const y = (v: number) => (v - section.top) / (section.height / 720);
      const cols = band.parentElement!.querySelector(".cols")!.getBoundingClientRect();
      const b = band.getBoundingClientRect();
      return { colsBottom: y(cols.bottom), bandTop: y(b.top), bandBottom: y(b.bottom) };
    });
  await expect(canvas.locator(".lead")).toHaveCount(1, { timeout: 20_000 });
  const full = await measure();
  // 帯は下の余白（下端から 72px）の内側に収まる（帯との間を 48px のままにすると、帯の下端は 674px でページ番号に接した）。
  expect(full.bandBottom).toBeLessThanOrEqual(720 - 72 + 1);
  // 詰めても帯との間は 16px 以上残り、段組は押し潰されない（説明と箇条が帯に接しない）。
  expect(full.bandTop - full.colsBottom).toBeGreaterThanOrEqual(16 - 1);
  expect(full.bandTop - full.colsBottom).toBeLessThan(48);
  // 余裕があれば帯との間は 48px のまま。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".lead")).toHaveCount(0, { timeout: 20_000 });
  const roomy = await measure();
  expect(Math.abs(roomy.bandTop - roomy.colsBottom - 48)).toBeLessThanOrEqual(1);
  // 帯が 2 本あっても、どちらの帯の前も 48px あける。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(2).click();
  await expect(canvas.locator(".takeaway")).toHaveCount(2, { timeout: 20_000 });
  const gaps = await canvas.locator(".takeaway").evaluateAll((bands) =>
    bands.map((band) => {
      const k = band.closest("section")!.getBoundingClientRect().height / 720;
      return (band.getBoundingClientRect().top - band.previousElementSibling!.getBoundingClientRect().bottom) / k;
    }),
  );
  expect(gaps.map((g) => Math.round(g))).toEqual([48, 48]);
});

test("2 段組の段の構成比は輪の横に凡例を並べ、導入文と結論の帯があっても帯を下の余白の内側に収める", async ({ page }) => {
  const donut = (labels: string[]) => {
    let at = 0;
    const items = labels.map((label, i) => {
      const p = [43, 21, 26, 10][i];
      const slice = `<div class="donut-slice${at ? ` at-${at}` : ""} p-${p}"></div>`;
      at += p;
      return `<div class="donut-item${i ? " dim" : ""}">${slice}<p class="donut-label">${label}</p><p class="donut-value">${p}<span class="unit">%</span></p></div>`;
    });
    return `<div class="donut">${items.join("")}</div>`;
  };
  const ring = donut(["メール誤送信", "PC・スマホ紛失", "フィッシングでの入力", "その他"]);
  const lead = `<p class="lead">誤送信・紛失・フィッシングが主な事例です。報告が遅れると被害が広がるため、気づいた時点で動きます。</p>`;
  const card = `<div class="card"><p class="stat-label">翌日以降の報告</p><p class="stat-value">7<span class="unit">件</span></p><p>42件中</p></div>`;
  await openDeck(page, "donut-cols", [
    `<section class="layout-content"><p class="eyebrow">昨年度</p><h2>42件のうち7件は報告が翌日以降</h2>${lead}<div class="cols"><div>${ring}</div>${card}</div><p class="takeaway">早い報告が、被害を小さくする最初の行動。</p></section>`,
    `<section class="layout-content"><h2>3 段の構成比</h2><div class="cols"><div>${ring}</div><div>${ring}</div><div>${ring}</div></div></section>`,
    `<section class="layout-content"><h2>広げる段の構成比</h2><div class="cols"><div class="grow">${ring}</div>${card}</div></section>`,
    `<section class="layout-split"><div class="panel"><h2>誤送信が最多</h2></div><div>${ring}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  /// スライドの座標（px・高さ 720）での、1 つ目の構成比の輪と凡例の先頭の行、結論の帯の下端。
  const measure = () =>
    canvas.locator(".donut").first().evaluate((el) => {
      const section = el.closest("section")!.getBoundingClientRect();
      const k = section.height / 720;
      const slice = el.querySelector(".donut-slice")!.getBoundingClientRect();
      const item = el.querySelector(".donut-item")!.getBoundingClientRect();
      const band = el.closest("section")!.querySelector(".takeaway")?.getBoundingClientRect();
      const box = el.getBoundingClientRect();
      return {
        width: box.width / k,
        height: box.height / k,
        legend: (el.querySelector(".donut-item:last-child")!.getBoundingClientRect().bottom - item.top) / k,
        ring: slice.width / k,
        ringRight: (slice.right - section.left) / k,
        ringBottom: (slice.bottom - section.top) / k,
        itemLeft: (item.left - section.left) / k,
        itemTop: (item.top - section.top) / k,
        bandBottom: band ? (band.bottom - section.top) / k : null,
      };
    });
  await expect(canvas.locator(".lead")).toHaveCount(1, { timeout: 20_000 });
  const side = await measure();
  // 輪の下に凡例を積むと、帯の下端は 730px でスライドの下端を越えて切れた。
  expect(side.bandBottom!).toBeLessThanOrEqual(720 - 72 + 1);
  // 凡例は輪の右に 32px あけて並べ、輪は段の幅の 38%（200px まで）。
  expect(Math.abs(side.itemLeft - side.ringRight - 32)).toBeLessThanOrEqual(1);
  expect(Math.abs(side.ring - Math.min(200, side.width * 0.38))).toBeLessThanOrEqual(1);
  // 3 段の狭い段では、従来どおり輪の下に凡例を積む（横に並べると凡例が 1 字ずつ折り返す）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".donut")).toHaveCount(3, { timeout: 20_000 });
  const stacked = await measure();
  expect(stacked.itemTop).toBeGreaterThanOrEqual(stacked.ringBottom);
  expect(stacked.itemLeft).toBeLessThan(stacked.ringRight);
  // 640px より広い段組の広げる段では、従来どおり 300px の輪と凡例を横に並べる（小さい輪にしない）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(2).click();
  await expect(canvas.locator(".grow")).toHaveCount(1, { timeout: 20_000 });
  const wide = await measure();
  expect(wide.width).toBeGreaterThan(640);
  expect(Math.abs(wide.ring - 300)).toBeLessThanOrEqual(1);
  // 左右分割の片側でも輪を小さくして横に並べ、図の高さは輪と凡例の高いほうに合わせる（300px の下限で間延びさせない）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(3).click();
  await expect(canvas.locator(".panel")).toHaveCount(1, { timeout: 20_000 });
  const split = await measure();
  expect(split.itemLeft).toBeGreaterThan(split.ringRight);
  expect(split.height).toBeLessThanOrEqual(Math.max(split.ring, split.legend) + 1);
});

test("6 行の工程表・段組のグラフに導入文と結論の帯を置いても、行・棒を低くして帯を下の余白の内側に収め（pptx も同じ）、余裕があれば従来の高さのまま", async ({
  page,
}) => {
  const months = ["4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月"];
  const scale = `<div class="gantt-row gantt-scale"><p class="gantt-label"></p>${months.map((m, i) => `<p class="from-${i + 1} span-1">${m}</p>`).join("")}</div>`;
  const tasks = ["現状の調査", "要件の確定", "画面の設計", "開発と試験", "部署での試行", "全社への展開"];
  const rows = tasks.map((t, i) => `<div class="gantt-row"><p class="gantt-label">${t}</p><p class="gantt-bar from-${i + 1} span-2">${t.slice(-2)}</p></div>`).join("");
  const gantt = `<div class="gantt">${scale}${rows}</div>`;
  const ganttLead = `<p class="lead">調査から全社への展開までを順につなぎ、部署での試行の結果を見て展開の範囲を決めます。各工程の完了の判定を先に決め、遅れは翌月の会議で報告します。</p>`;
  const col = (v: string, h: number, label: string) =>
    `<div class="chart-col"><p class="chart-value">${v}<span class="unit">件</span></p><div class="chart-bar h-${h}"></div><p class="chart-label">${label}</p></div>`;
  const chart = `<div class="chart">${col("410", 64, "前々期")}${col("520", 81, "前期")}${col("640", 100, "今期")}</div>`;
  const bars = `<div class="hbars">${[["東日本", 100], ["西日本", 70], ["海外", 40]].map(([n, w]) => `<div class="hbar"><p class="hbar-label">${n}</p><div class="hbar-fill w-${w}"></div><p class="hbar-value">${w}%</p></div>`).join("")}</div>`;
  const cols = `<div class="cols"><div><h3>受注の件数</h3>${chart}</div><div><h3>地域ごとの伸び</h3>${bars}</div></div>`;
  const chartLead = `<p class="lead">受注の件数は今期に大きく伸び、地域ごとの差も縮まりました。来期は西日本の営業体制を見直し、海外の受注を新たな柱に育てることで、全体の伸びを保ちます。</p>`;
  await openDeck(page, "fit-min-height", [
    `<section class="layout-content"><p class="eyebrow">日程</p><h2>調査から全社展開までを 8 か月で進める</h2>${ganttLead}${gantt}<p class="takeaway">部署での試行の結果を、展開の範囲を決める判断に使う。</p></section>`,
    `<section class="layout-content"><p class="eyebrow">日程</p><h2>調査から全社展開までを 8 か月で進める</h2>${ganttLead}${gantt}</section>`,
    `<section class="layout-content"><p class="eyebrow">受注</p><h2>受注は今期に大きく伸びた</h2>${chartLead}${cols}<p class="takeaway">来期は西日本と海外の受注を伸ばす体制に切り替える。</p></section>`,
    `<section class="layout-content"><p class="eyebrow">受注</p><h2>受注は今期に大きく伸びた</h2>${cols}</section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const thumb = (n: number) => page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  /// スライドの座標（px・高さ 720）での、帯の下端・工程表の行（目盛りを除く）の高さ・100% の棒の高さ。
  const measure = (frame: ReturnType<typeof thumb>) =>
    frame.locator("section").evaluate((section) => {
      const box = section.getBoundingClientRect();
      const k = box.height / 720;
      const band = section.querySelector(".takeaway")?.getBoundingClientRect();
      const rows = Array.from(section.querySelectorAll(".gantt-row:not(.gantt-scale)"), (r) => r.getBoundingClientRect().height / k);
      const full = section.querySelector(".chart-bar.h-100")?.getBoundingClientRect();
      return { bandBottom: band ? (band.bottom - box.top) / k : null, rows, bar: full ? full.height / k : null };
    });
  const pick = async (n: number, text: string) => {
    await page.getByTestId("slide-filmstrip").getByRole("option").nth(n).click();
    await expect(canvas.locator("section")).toContainText(text, { timeout: 20_000 });
  };
  // 工程表の行が 56px のままだと帯の下端は 696px で、下の余白に 48px 食い込んだ。行は同じ高さのまま低くする。
  // 描画面の属性は本文の後に付け直すので、測り直しながら待つ。
  await pick(0, "部署での試行の結果を");
  await expect(async () => {
    for (const m of [await measure(canvas), await measure(thumb(0))]) {
      expect(m.bandBottom!).toBeLessThanOrEqual(720 - 72 + 1);
      expect(Math.max(...m.rows) - Math.min(...m.rows)).toBeLessThanOrEqual(1);
      expect(m.rows[0]).toBeLessThan(56);
      expect(m.rows[0]).toBeGreaterThanOrEqual(42 - 1);
    }
  }).toPass({ timeout: 10_000 });
  // 帯が無く余裕があれば、行は従来の 56px。
  await pick(1, "各工程の完了の判定");
  await expect(canvas.locator(".takeaway")).toHaveCount(0);
  await expect(async () => {
    for (const m of [await measure(canvas), await measure(thumb(1))]) {
      for (const h of m.rows) expect(Math.abs(h - 56)).toBeLessThanOrEqual(1);
    }
  }).toPass({ timeout: 10_000 });
  // 段組の縦棒は 240px のままだと帯の下端が 716px で、下の余白に 68px 食い込んだ。棒を低くして収める。
  await pick(2, "来期は西日本と海外");
  await expect(async () => {
    for (const m of [await measure(canvas), await measure(thumb(2))]) {
      expect(m.bandBottom!).toBeLessThanOrEqual(720 - 72 + 1);
      expect(m.bar!).toBeLessThan(240);
      expect(m.bar!).toBeGreaterThanOrEqual(120 - 1);
    }
  }).toPass({ timeout: 10_000 });
  // 導入文も帯も無ければ、棒は従来の 240px。
  await pick(3, "地域ごとの伸び");
  await expect(canvas.locator(".lead")).toHaveCount(0);
  await expect(async () => {
    for (const m of [await measure(canvas), await measure(thumb(3))]) expect(Math.abs(m.bar! - 240)).toBeLessThanOrEqual(1);
  }).toPass({ timeout: 10_000 });
  // pptx でも帯の文字の箱は下の余白の内側（720px = 6858000 EMU）。
  const xmls = await exportSlideXmls(page);
  for (const [i, text] of [[0, "部署での試行の結果を"], [2, "来期は西日本と海外"]] as const) {
    const sp = spWithText(xmls[i], text);
    const [, y, cy] = /<a:off x="\d+" y="(\d+)"\/><a:ext cx="\d+" cy="(\d+)"/.exec(sp)!;
    expect(((Number(y) + Number(cy)) / 6858000) * 720).toBeLessThanOrEqual(720 - 72 + 2);
  }
});

test("段組のグラフは、1 行に収まる導入文・結論の帯を 2 行と数えて棒を低くせず、帯は下の余白の内側に収まる", async ({ page }) => {
  const col = (v: string, h: number, label: string, dim = true) =>
    `<div class="chart-col${dim ? " dim" : ""}"><p class="chart-value">${v}<span class="unit">件</span></p><div class="chart-bar h-${h}"></div><p class="chart-label">${label}</p></div>`;
  const chart = `<div class="chart">${col("48", 60, "上期")}${col("62", 78, "下期")}${col("80", 100, "今期", false)}</div>`;
  const bars = `<div class="hbars">${[["東日本", 100], ["西日本", 72], ["海外", 40]].map(([n, w]) => `<div class="hbar"><p class="hbar-label">${n}</p><div class="hbar-fill w-${w}"></div><p class="hbar-value">${w}%</p></div>`).join("")}</div>`;
  const slide = (lead: string, band: string) =>
    `<section class="layout-content"><p class="eyebrow">受注</p><h2>受注は今期に大きく伸びた</h2><p class="lead">${lead}</p><div class="cols"><div>${chart}</div><div>${bars}</div></div><p class="takeaway">${band}</p></section>`;
  // 1 枚目は帯（54 字）、2 枚目は導入文（59 字）が、多めの見積もりでは 2 行・実際は 1 行（2〜3 字の余り）に収まる長さ。
  await openDeck(page, "cols-chart-lines", [
    slide("受注の件数は今期に大きく伸び、地域ごとの差も縮まりました。", "来期は西日本と海外の受注を伸ばす体制に切り替え、営業の人員を地域ごとに配り直して、鈍い地域の受注を立て直す。"),
    slide("受注の件数は今期に大きく伸び、地域ごとの差も縮まりました。来期は西日本の体制を見直し、海外の受注を新たな柱に育てます。", "来期は西日本と海外の受注を伸ばす体制に切り替え、営業の人員を地域ごとに配り直す。"),
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const thumb = (n: number) => page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  /// スライドの座標（px・高さ 720）での、導入文と帯の行数・帯の下端・100% の棒の高さ。
  const measure = (frame: ReturnType<typeof thumb>) =>
    frame.locator("section").evaluate((section) => {
      const box = section.getBoundingClientRect();
      const k = box.height / 720;
      const lines = (el: Element) => {
        const cs = getComputedStyle(el);
        const pad = parseFloat(cs.paddingTop) + parseFloat(cs.paddingBottom);
        return Math.round((el.getBoundingClientRect().height / k - pad) / parseFloat(cs.lineHeight));
      };
      const band = section.querySelector(".takeaway")!;
      return {
        lead: lines(section.querySelector(".lead")!),
        band: lines(band),
        bandBottom: (band.getBoundingClientRect().bottom - box.top) / k,
        bar: section.querySelector(".chart-bar.h-100")!.getBoundingClientRect().height / k,
      };
    });
  // 1 行の導入文・帯を 2 行と数えると、棒は 240px から 208px に下げられ、帯の下に 32px の余りが出た。
  for (const [n, text] of [[0, "鈍い地域の受注を立て直す"], [1, "新たな柱に育てます"]] as const) {
    await page.getByTestId("slide-filmstrip").getByRole("option").nth(n).click();
    await expect(canvas.locator("section")).toContainText(text, { timeout: 20_000 });
    await expect(async () => {
      for (const m of [await measure(canvas), await measure(thumb(n))]) {
        expect([m.lead, m.band]).toEqual([1, 1]);
        expect(Math.abs(m.bar - 240)).toBeLessThanOrEqual(1);
        expect(m.bandBottom).toBeLessThanOrEqual(720 - 72 + 1);
      }
    }).toPass({ timeout: 10_000 });
  }
});

test("予定だけのタイムラインは時期と点を差し色にして線を実線で引き、結論の帯とは 48px 離す", async ({ page }) => {
  const milestone = (date: string, title: string, cls = "") =>
    `<div class="milestone${cls ? ` ${cls}` : ""}"><p class="milestone-date">${date}</p><h3>${title}</h3><p>説明</p></div>`;
  await openDeck(page, "timeline-plan", [
    `<section class="layout-content"><h2>予定</h2><div class="timeline">${["2027年4月", "2027年5月", "2027年6月"].map((d) => milestone(d, `段階${d}`, "plan")).join("")}</div><p class="takeaway">結論の帯</p></section>`,
    `<section class="layout-content"><h2>沿革</h2><div class="timeline">${milestone("2023年", "創業", "dim")}${milestone("2024年", "製品公開")}${milestone("2025年", "海外へ", "plan")}</div></section>`,
    `<section class="layout-split"><div class="panel"><h2>色面</h2><div class="timeline">${["2027年", "2028年", "2029年"].map((d) => milestone(d, `段階${d}`, "plan")).join("")}</div></div><div><p>本文</p></div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".milestone")).toHaveCount(3, { timeout: 20_000 });
  const style = () =>
    canvas.locator(".timeline").evaluate((tl) => {
      const ms = Array.from(tl.querySelectorAll(".milestone"));
      return ms.map((m) => ({
        date: getComputedStyle(m.querySelector(".milestone-date")!).color,
        ring: getComputedStyle(m, "::after").borderTopColor,
        line: getComputedStyle(m, "::before").backgroundImage,
      }));
    });
  const plans = await style();
  const gap = await canvas.locator(".timeline").evaluate((tl) => {
    const s = tl.closest("section")!.getBoundingClientRect();
    const k = s.height / 720;
    return (tl.nextElementSibling!.getBoundingClientRect().top - tl.getBoundingClientRect().bottom) / k;
  });
  // いまの節目のある沿革の、いまの節目の時期の色（差し色）と比べる。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".milestone.dim")).toHaveCount(1, { timeout: 20_000 });
  const mixed = await style();
  const accent = mixed[1].date;
  // 予定だけなら、時期も点の輪も差し色で、線は破線にしない（混ざっていれば、予定の時期は従来どおり淡く、線は破線）。
  for (const m of plans) {
    expect(m.date).toBe(accent);
    expect(m.ring).toBe(accent);
    expect(m.line).toBe("none");
  }
  expect(mixed[2].date).not.toBe(accent);
  expect(mixed[1].line).toContain("repeating-linear-gradient");
  // 結論の帯との間は、ほかの本文と同じく 48px。
  expect(gap).toBeGreaterThanOrEqual(47);

  // 左右分割の色面に置いても、差し色の地に時期と点が沈まない（色面の文字の色で描く）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(2).click();
  await expect(canvas.locator(".panel .milestone")).toHaveCount(3, { timeout: 20_000 });
  const onPanel = await canvas.locator(".panel").evaluate((panel) => {
    const m = panel.querySelector(".milestone")!;
    return {
      ground: getComputedStyle(panel).backgroundColor,
      fg: getComputedStyle(panel).color,
      date: getComputedStyle(m.querySelector(".milestone-date")!).color,
      ring: getComputedStyle(m, "::after").borderTopColor,
    };
  });
  expect(onPanel.date).not.toBe(onPanel.ground);
  expect(onPanel.date).toBe(onPanel.fg);
  expect(onPanel.ring).toBe(onPanel.fg);
});

test("体制図は上の箱から行の各箱の中心へ線を引き、導入文と結論の帯があっても下の余白に収める（行の箱が 1 つなら上の箱と同じ幅）", async ({ page }) => {
  const node = (title: string, text: string) => `<div class="org-node"><h3>${title}</h3><p>${text}</p></div>`;
  const row = (n: number) =>
    `<div class="org-row">${["業務", "データ移行", "インフラ", "教育"].slice(0, n).map((t) => node(t, `${t}の担当`)).join("")}</div>`;
  const tops = node("プロジェクトオーナー", "営業本部長") + node("PM", "情報システム部 課長");
  const row4 = `<div class="org-row">${["業務", "データ移行", "インフラ", "教育"].map((t) => `<div class="org-node"><h3>${t}</h3><p>${t}の担当</p><p>各部署と調整する</p></div>`).join("")}</div>`;
  await openDeck(page, "org-chart", [
    `<section class="layout-content"><p class="eyebrow">体制</p><h2>オーナーと PM の下に 4 チームを置く</h2><div class="org">${tops}${row4}</div></section>`,
    `<section class="layout-content"><p class="eyebrow">体制</p><h2>オーナーと PM の下に 4 チームを置く</h2><p class="lead">判断はオーナー、日々の進行は PM が担います。各チームは担当する領域の検討と準備を進め、週 1 回 PM へ進み具合を報告します。営業本部長が全体の方向を決めます。</p><div class="org">${tops}${row4}</div></section>`,
    `<section class="layout-content"><p class="eyebrow">体制</p><h2>PM の下で 3 チームが並行して進める</h2><p class="lead">判断はオーナー、日々の進行は PM が担います。各チームは週 1 回、PM へ進み具合を報告します。</p><div class="org">${tops}${row(3)}</div><p class="takeaway">各部署は業務チームへ担当者を 1 名ずつ出す。</p></section>`,
    `<section class="layout-content"><h2>1 チームで始める</h2><div class="org">${node("オーナー", "社長")}${row(1)}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  /// スライドの座標（px・高さ 720）での箱・線・帯の位置。線は疑似要素なので、計算値から位置を出す。
  const measure = () =>
    canvas.locator(".org").evaluate((org) => {
      const section = org.closest("section")!.getBoundingClientRect();
      const k = section.height / 720;
      const rect = (el: Element) => {
        const r = el.getBoundingClientRect();
        return { left: (r.left - section.left) / k, right: (r.right - section.left) / k, top: (r.top - section.top) / k, bottom: (r.bottom - section.top) / k };
      };
      const px = (el: Element, pseudo: string, prop: string) => parseFloat(getComputedStyle(el, pseudo).getPropertyValue(prop));
      const tops = Array.from(org.querySelectorAll(":scope > .org-node")).map(rect);
      const rowEl = org.querySelector(".org-row")!;
      const items = Array.from(rowEl.querySelectorAll(":scope > .org-node"));
      const row = rect(rowEl);
      const bus = getComputedStyle(rowEl, "::after").content === "none" ? null : {
        left: row.left + px(rowEl, "::after", "left"),
        right: row.right - px(rowEl, "::after", "right"),
        top: row.top + px(rowEl, "::after", "top"),
      };
      const drop = { top: row.top + px(rowEl, "::before", "top"), height: px(rowEl, "::before", "height") };
      const stubs = items.map((el) => ({ content: getComputedStyle(el, "::before").content, top: rect(el).top + px(el, "::before", "top") + 3, height: px(el, "::before", "height") }));
      const titles = Array.from(org.querySelectorAll(":scope > .org-node > h3")).map(rect);
      const roles = Array.from(org.querySelectorAll(":scope > .org-node > p")).map(rect);
      const band = org.closest("section")!.querySelector(".takeaway");
      return { tops, items: items.map(rect), bus, drop, stubs, titles, roles, band: band ? rect(band) : null, bottom: Math.max(...[...tops, ...items.map(rect)].map((r) => r.bottom)) };
    });
  await expect(canvas.locator(".org-row > .org-node")).toHaveCount(4, { timeout: 20_000 });
  const big = await measure();
  // 上の箱どうしは 56px あけて縦の線でつなぎ（帯もリード文も無く上の箱が 2 つなので大きく描く）、行は下の余白の内側に収める。
  expect(Math.abs(big.tops[1].top - big.tops[0].bottom - 56)).toBeLessThanOrEqual(1);
  expect(big.bottom).toBeLessThanOrEqual(720 - 72 + 1);
  // 横の線は 1 本で、端は両端の箱の中心（線の太さの半分だけ外）に合わせる。各箱へは横の線から線を下ろす。
  const center = (r: { left: number; right: number }) => (r.left + r.right) / 2;
  expect(Math.abs(big.bus!.left + 1 - center(big.items[0]))).toBeLessThanOrEqual(1);
  expect(Math.abs(big.bus!.right - 1 - center(big.items[3]))).toBeLessThanOrEqual(1);
  // 上の箱から下ろす線は横の線に届き、各箱の線は横の線から箱の上端まで届く。
  expect(Math.abs(big.drop.top - big.tops[1].bottom)).toBeLessThanOrEqual(1);
  expect(Math.abs(big.drop.top + big.drop.height - big.bus!.top - 2)).toBeLessThanOrEqual(2);
  for (const [i, stub] of big.stubs.entries()) {
    expect(Math.abs(stub.top - big.bus!.top)).toBeLessThanOrEqual(1);
    expect(Math.abs(stub.top + stub.height - big.items[i].top)).toBeLessThanOrEqual(1);
  }
  // 大きく描くときは、上の箱の役職を名前の下に積む。
  expect(big.roles[0].top).toBeGreaterThanOrEqual(big.titles[0].bottom - 1);

  // 2 行のリード文があるときは一段小さく（箱の間 36px）描き、行を下の余白の内側に収める（同じ大きさでは 35px 越えた）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".lead")).toHaveCount(1, { timeout: 20_000 });
  const medium = await measure();
  expect(Math.abs(medium.tops[1].top - medium.tops[0].bottom - 36)).toBeLessThanOrEqual(1);
  expect(medium.bottom).toBeLessThanOrEqual(720 - 72 + 1);
  expect(medium.roles[0].top).toBeGreaterThanOrEqual(medium.titles[0].bottom - 1);

  // 結論の帯が続くときは、箱の間を詰め、上の箱の名前と役職を 1 行に並べて、帯を下の余白の内側に収める。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(2).click();
  await expect(canvas.locator(".org-row > .org-node")).toHaveCount(3, { timeout: 20_000 });
  const compact = await measure();
  expect(compact.band!.bottom).toBeLessThanOrEqual(720 - 72 + 1);
  expect(Math.abs(compact.tops[1].top - compact.tops[0].bottom - 32)).toBeLessThanOrEqual(1);
  expect(compact.roles[0].left).toBeGreaterThan(compact.titles[0].right);
  expect(compact.roles[0].top).toBeLessThan(compact.titles[0].bottom);
  expect(Math.abs(compact.bus!.left + 1 - center(compact.items[0]))).toBeLessThanOrEqual(1);
  expect(Math.abs(compact.bus!.right - 1 - center(compact.items[2]))).toBeLessThanOrEqual(1);

  // 行の箱が 1 つなら、横の線を引かず、上の箱と同じ幅で真下に置いて縦の線でつなぐ（行いっぱいに広げない）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(3).click();
  await expect(canvas.locator(".org-row > .org-node")).toHaveCount(1, { timeout: 20_000 });
  const single = await measure();
  expect(single.bus).toBeNull();
  expect(single.stubs[0].content).toBe("none");
  expect(Math.abs(single.items[0].left - single.tops[0].left)).toBeLessThanOrEqual(1);
  expect(Math.abs(single.items[0].right - single.tops[0].right)).toBeLessThanOrEqual(1);
  expect(Math.abs(single.drop.top - single.tops[0].bottom)).toBeLessThanOrEqual(1);
  expect(Math.abs(single.drop.top + single.drop.height - single.items[0].top)).toBeLessThanOrEqual(2);
});

test("体制図は色面の上では箱の地を抜いて先頭の箱を色面の字の色で塗り、結論の帯の前では帯との間を詰めて下の余白に収める", async ({ page }) => {
  const node = (title: string, text: string) => `<div class="org-node"><h3>${title}</h3><p>${text}</p></div>`;
  const org = (tops: string[]) =>
    `<div class="org">${tops.map((t) => node(t, "役員 <strong>8</strong> 名")).join("")}<div class="org-row">${["営業", "生産", "物流", "品質", "人事"].map((t) => node(t, "各部の課長")).join("")}</div></div>`;
  await openDeck(page, "org-panel", [
    `<section class="layout-split"><div class="panel"><h2>体制</h2>${org(["経営会議"])}</div><div><ul><li>月 1 回諮る</li></ul></div></section>`,
    `<section class="layout-content"><p class="eyebrow">推進体制</p><h2>推進室が 5 つの部会を束ね、月 1 回経営会議に諮る体制で全社の改革を進める</h2>${org(["取締役会", "経営会議", "推進室"])}<p class="takeaway">部会の課題は推進室が集め、経営会議で月に 1 度まとめて判断する。各部会は翌月までに打ち手を決める。</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  await expect(canvas.locator(".panel .org-node")).toHaveCount(6, { timeout: 20_000 });
  // 色面の上: 先頭の箱は色面の字の色（見出しの色）で塗り、その字と太字は色面の色。行の箱は地を抜く。
  const colors = await canvas.locator(".panel").evaluate((panel) => {
    const cs = (sel: string, pseudo?: string) => getComputedStyle(panel.querySelector(sel)!, pseudo);
    return {
      panel: getComputedStyle(panel).backgroundColor,
      panelFg: cs("h2").color,
      first: cs(".org > .org-node").backgroundColor,
      firstText: cs(".org > .org-node > h3").color,
      firstStrong: cs(".org > .org-node strong").color,
      row: cs(".org-row > .org-node").backgroundColor,
      rowText: cs(".org-row > .org-node > h3").color,
    };
  });
  expect(colors.first).toBe(colors.panelFg);
  expect(colors.firstText).toBe(colors.panel);
  expect(colors.firstStrong).toBe(colors.panel);
  expect(colors.row).toBe("rgba(0, 0, 0, 0)");
  expect(colors.rowText).toBe(colors.panelFg);

  // 上の箱が 3 つと 2 行の見出し・2 行の結論の帯: 帯との間は 48px 以内に詰め、帯は下の余白（648px）の内側に収まる。
  await filmstrip.nth(1).click();
  await expect(canvas.locator(".layout-content .org > .org-node")).toHaveCount(3, { timeout: 20_000 });
  const m = await canvas.locator("section").first().evaluate((sec) => {
    const k = sec.getBoundingClientRect().height / 720;
    const top = sec.getBoundingClientRect().top;
    const y = (sel: string, edge: "top" | "bottom") => (sec.querySelector(sel)!.getBoundingClientRect()[edge] - top) / k;
    return { org: y(".org", "bottom"), bandTop: y(".takeaway", "top"), bandBottom: y(".takeaway", "bottom") };
  });
  expect(m.bandBottom).toBeLessThanOrEqual(649);
  expect(m.bandTop - m.org).toBeLessThanOrEqual(49);
  expect(m.bandTop - m.org).toBeGreaterThanOrEqual(15);
});

test("工程表は色面（左右分割の色面・色面のカード・色面のスライド）の上では棒・期限の印・字を色面の字の色で描き、淡い棒は枠だけにし、pptx にも写る", async ({ page }) => {
  const row = (label: string, bars: string) => `<div class="gantt-row"><p class="gantt-label">${label}</p>${bars}</div>`;
  const gantt =
    '<div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-2">4〜5月</p><p class="from-3 span-2">6〜7月</p></div>' +
    `${row("要件定義", '<p class="gantt-bar from-1 span-2">要件</p>')}${row("試行", '<p class="gantt-bar dim from-1 span-2">準備</p><p class="gantt-bar from-3 span-2">試行</p>')}` +
    `${row("展開", '<p class="gantt-bar from-1 span-2">設計</p><p class="gantt-bar dim from-3 span-1">10月末</p>')}${row("期限", '<p class="gantt-mark from-1 span-3">6月末 判定</p>')}</div>`;
  await openDeck(page, "gantt-panel", [
    `<section class="layout-split"><div class="panel"><h2>工程</h2>${gantt}</div><div><ul><li>右の説明</li></ul></div></section>`,
    `<section class="layout-content"><h2>工程</h2><div class="cols"><div class="card-accent"><h3>計画</h3>${gantt}</div><div class="card"><h3>補足</h3><p>半年で広げる。</p></div></div></section>`,
    `<section class="layout-center"><h2>工程</h2>${gantt}</section>`,
    `<section class="layout-content"><h2>工程</h2>${gantt}</section>`,
    `<section class="layout-split"><div class="panel"><h2>工程</h2><div class="card"><h3>計画</h3>${gantt}</div></div><div><ul><li>右の説明</li></ul></div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  // 前のスライドにも同じ工程表があるので、スライドごとに置き場所の違う工程表を待ってから測る。
  const where = [
    ".layout-split > .panel > .gantt",
    ".card-accent > .gantt",
    ".layout-center > .gantt",
    ".layout-content > .gantt",
    ".layout-split > .panel > .card > .gantt",
  ];
  /// 工程表の各部の色と、工程表を置いた面の地（色面のスライドはグラデーションの各色）と面の見出しの色（色面の字の色）。
  const measure = async (i: number) => {
    await filmstrip.nth(i).click();
    const g = canvas.locator(where[i]);
    await expect(g).toHaveCount(1, { timeout: 20_000 });
    return g.evaluate((el) => {
      const cs = (sel: string, pseudo?: string) => getComputedStyle(el.querySelector(sel)!, pseudo);
      const ground = el.closest(".card-accent, .panel, section")!;
      const gs = getComputedStyle(ground);
      const solid = el.querySelector(".gantt-bar:not(.dim)")!;
      const dim = el.querySelector(".gantt-bar.dim")!;
      return {
        ground: [gs.backgroundColor, ...(gs.backgroundImage.match(/rgba?\([^)]*\)/g) ?? [])].filter((c) => c !== "rgba(0, 0, 0, 0)"),
        heading: getComputedStyle(ground.querySelector("h2, h3")!).color,
        label: cs(".gantt-row:not(.gantt-scale) > .gantt-label").color,
        scale: cs(".gantt-scale > .from-1").color,
        bar: cs(".gantt-bar:not(.dim)").backgroundColor,
        barText: cs(".gantt-bar:not(.dim)").color,
        dim: cs(".gantt-bar.dim").backgroundColor,
        dimText: cs(".gantt-bar.dim").color,
        dimBorder: cs(".gantt-bar.dim").borderTopColor,
        dimBorderWidth: cs(".gantt-bar.dim").borderTopWidth,
        heights: [solid, dim].map((b) => b.getBoundingClientRect().height),
        mark: cs(".gantt-mark", "::after").backgroundColor,
        markText: cs(".gantt-mark").color,
        // 前の棒に続く棒の字の始まり（左の空き・枠・余白の和）。塗った棒と淡い棒で同じにする。
        insets: [".gantt-bar.from-3:not(.dim)", ".gantt-bar.dim.from-3"].map((sel) => {
          const b = cs(sel);
          return parseFloat(b.marginLeft) + parseFloat(b.borderLeftWidth) + parseFloat(b.paddingLeft);
        }),
      };
    });
  };
  const got = [];
  for (const i of [0, 1, 2, 3, 4]) got.push(await measure(i));
  const lum = (rgb: string) => {
    const [r, g, b] = rgb.match(/\d+/g)!.slice(0, 3).map((n) => {
      const v = Number(n) / 255;
      return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (a: string, b: string) => {
    const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
    return (x + 0.05) / (y + 0.05);
  };
  const [split, card, hero, plain, lightCard] = got;
  // 既定のテーマは色面が差し色と同じ色で、棒と期限の印が地に溶け、色面のスライドでは工程名が暗い地に暗い字で乗っていた。
  for (const c of [split, card, hero]) {
    expect(c.ground.length).toBeGreaterThanOrEqual(1);
    for (const color of [c.bar, c.mark, c.label, c.markText]) expect(color).toBe(c.heading);
    for (const ground of c.ground) {
      expect(contrast(c.bar, ground)).toBeGreaterThanOrEqual(3);
      expect(contrast(c.label, ground)).toBeGreaterThanOrEqual(4.5);
      expect(contrast(c.scale, ground)).toBeGreaterThanOrEqual(4.5);
      expect(contrast(c.dimBorder, ground)).toBeGreaterThanOrEqual(3);
      expect(contrast(c.dimText, ground)).toBeGreaterThanOrEqual(4.5);
    }
    // 棒の字は棒の上で読める色（色面の色）。淡い棒は地を抜いた枠だけにし、高さは塗った棒と同じ。
    expect(contrast(c.barText, c.bar)).toBeGreaterThanOrEqual(4.5);
    expect(c.dim).toBe("rgba(0, 0, 0, 0)");
    expect(c.dimBorderWidth).toBe("2px");
    expect(c.dimText).toBe(c.heading);
    expect(Math.abs(c.heights[0] - c.heights[1])).toBeLessThan(0.5);
    expect(c.insets).toEqual(plain.insets);
  }
  expect(plain.insets).toEqual([12, 12]);
  // 色面の外の工程表は、差し色の棒と淡い地の棒のまま（枠を付けない）。
  expect(plain.bar).not.toBe(split.bar);
  expect(plain.dim).not.toBe("rgba(0, 0, 0, 0)");
  expect(plain.dimBorderWidth).toBe("0px");
  expect(plain.mark).toBe(plain.bar);
  // 色面の中の淡いカードに置いた工程表は、淡い地の上なので色面の外と同じ色で描く（白い棒・字が淡い地に溶けない）。
  for (const key of ["bar", "barText", "dim", "dimText", "dimBorderWidth", "label", "scale", "mark"] as const) {
    expect(lightCard[key]).toBe(plain[key]);
  }

  // pptx: 色面の上の棒の塗り・棒の字の色・淡い棒の枠の色が、画面の色のとおりに写る。
  const xmls = await exportSlideXmls(page);
  const hex = (rgb: string) =>
    rgb.match(/\d+/g)!.slice(0, 3).map((n) => Number(n).toString(16).padStart(2, "0")).join("").toUpperCase();
  /// 棒の図形（塗りと枠）と、その上に重ねた棒の字のテキスト。棒は図形、字はその直後のテキストの図形として写る。
  const before = (xml: string, text: string) => {
    const at = xml.indexOf(`<a:t>${text}</a:t>`);
    expect(at).toBeGreaterThan(0);
    const textStart = xml.lastIndexOf("<p:sp>", at);
    return { box: xml.slice(xml.lastIndexOf("<p:sp>", textStart - 1), textStart), run: xml.slice(xml.lastIndexOf("<a:rPr", at), at) };
  };
  for (const [k, c] of [split, card, hero].entries()) {
    const solid = before(xmls[k], "要件");
    expect(solid.box).toContain(`<a:solidFill><a:srgbClr val="${hex(c.bar)}"/></a:solidFill><a:ln></a:ln>`);
    expect(solid.run).toContain(`<a:solidFill><a:srgbClr val="${hex(c.barText)}"/></a:solidFill>`);
    const dim = before(xmls[k], "準備");
    expect(dim.box).toContain(`<a:alpha val="0"/>`);
    expect(dim.box).toContain(`<a:ln w="19050"><a:solidFill><a:srgbClr val="${hex(c.dimBorder)}"/>`);
    expect(dim.run).toContain(`<a:solidFill><a:srgbClr val="${hex(c.dimText)}"/></a:solidFill>`);
  }
});

test("体制図は線だけを画像にし、箱は図形・名前と役職は編集できる文字のまま pptx に入る", async ({ page }) => {
  const node = (title: string, text: string) => `<div class="org-node"><h3>${title}</h3><p>${text}</p></div>`;
  await openDeck(page, "pptx-org", [
    `<section class="layout-content"><h2>体制</h2><div class="org">${node("オーナー", "営業本部長")}${node("PM", "情報システム部 課長")}<div class="org-row">${node("業務", "フローの整理")}${node("データ移行", "移行と確認")}<div class="org-node" style="background-color: #ffcc00"><h3>教育</h3><p>利用者の教育</p></div></div></div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".org-node")).toHaveCount(5, { timeout: 20_000 });

  const zip = await exportPptx(page);
  const xml = await zip.file("ppt/slides/slide1.xml")!.async("string");
  const count = (text: string) => xml.split(`<a:t>${text}</a:t>`).length - 1;
  for (const text of ["オーナー", "営業本部長", "PM", "情報システム部 課長", "業務", "フローの整理", "データ移行", "移行と確認", "教育", "利用者の教育"]) {
    expect(count(text)).toBe(1);
  }
  // 線は 1 枚の画像になる。箱の地は画像に焼き込まず、図形として写す（先頭の箱は色面の色）。
  expect(xml.match(/<p:pic>/g) ?? []).toHaveLength(1);
  expect(xml.match(/<p:sp>/g)!.length).toBeGreaterThanOrEqual(5 + 10);
  // 利用者が箱に付けた地の色は、線を画像にした後も箱の図形の色として残る。
  expect(xml).toContain('<a:srgbClr val="FFCC00"');
  const media = await Promise.all(
    Object.keys(zip.files)
      .filter((f) => f.startsWith("ppt/media/") && !zip.files[f].dir)
      .map((f) => zip.files[f].async("base64")),
  );
  expect(media).toHaveLength(1);
  // 画像には灰色の線があり、箱の色面（既定のテーマの青）や文字の濃い画素はほぼ無い。
  const shape = await page.evaluate(async (b64) => {
    const img = new Image();
    img.src = `data:image/png;base64,${b64}`;
    await img.decode();
    const c = document.createElement("canvas");
    c.width = img.naturalWidth;
    c.height = img.naturalHeight;
    const g = c.getContext("2d")!;
    g.drawImage(img, 0, 0);
    const d = g.getImageData(0, 0, c.width, c.height).data;
    let gray = 0;
    let blue = 0;
    let dark = 0;
    for (let i = 0; i < d.length; i += 4) {
      if (d[i + 3] < 200) continue;
      const [r, gr, b] = [d[i], d[i + 1], d[i + 2]];
      if (Math.abs(r - gr) < 24 && Math.abs(gr - b) < 32 && r > 120 && r < 235) gray++;
      if (b > 150 && r < 120) blue++;
      if (r + gr + b < 200) dark++;
    }
    return { gray, blue, dark };
  }, media[0]);
  // 線をすべて消しても箱の縁の名残で数百の画素が灰色になるので、線のある画像（数千）と見分けられる値にする。
  expect(shape.gray).toBeGreaterThan(3000);
  expect(shape.blue).toBeLessThan(50);
  expect(shape.dark).toBeLessThan(20);
});

test("和文の本文は文節の途中で折らず、見出しの下のリード文は行いっぱいに折って最後の行に文節が 1 つだけ残らない", async ({ page }) => {
  const word = "問い合わせ";
  const body = `個別判断が必要な相談や回答できない${word}を受け持ちます。`;
  // 行いっぱいに折るだけなら、最後の行に「進めます。」だけが残る長さ（はみ出しは 5 字ほど。字幅の違うフォントでは
  // 残り方が変わるので、pretty が効いているかは 1 行目の長さで確かめる）。
  const lead = "2027年4月に測定を始め、7月に一部部署で試行します。10月に結果を評価して拡大を判断し、条件が整えば2028年1月に全社へ広げて進めます。";
  await openDeck(page, "wrap-phrase", [
    `<section class="layout-content"><h2>方針</h2><p class="lead">${lead}</p><div class="cols"><div><h3>AI応答</h3><p>${body}</p></div><div><h3>担当者</h3><p>${body}</p></div></div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".cols p").first()).toBeVisible({ timeout: 20_000 });
  const lines = (el: Element) => {
    // 1 字ずつの位置から行に分ける。
    const text = el.firstChild as Text;
    const range = el.ownerDocument.createRange();
    const out: { text: string; width: number }[] = [];
    let top: number | null = null;
    for (let i = 0; i < text.length; i++) {
      range.setStart(text, i);
      range.setEnd(text, i + 1);
      const r = range.getClientRects()[0];
      if (top === null || Math.abs(r.top - top) > 2) out.push({ text: "", width: 0 });
      top = r.top;
      const line = out[out.length - 1];
      line.text += text.data[i];
      line.width += r.width;
    }
    return out;
  };
  const bodyLines = await canvas.locator(".cols p").first().evaluate(lines);
  const leadLines = await canvas.locator(".lead").evaluate(lines);
  // 本文は 2 行に折れ、「問い合わせ」は 1 つの行に収まる（文節の途中で折らない）。
  expect(bodyLines.length).toBe(2);
  expect(bodyLines.some((l) => l.text.includes(word))).toBe(true);
  // リード文は 2 行で、1 行目は本文の幅（1088px）の 85% より長く（行の長さをそろえると 5〜6 割で折れる）、
  // 最後の行は「進めます。」の文節 1 つだけにならず、文節の頭から始まる（pretty が文節の途中で折らない）。
  expect(leadLines.length).toBe(2);
  const scale = await canvas.locator("section").evaluate((el) => 1280 / el.getBoundingClientRect().width);
  expect(leadLines[0].width * scale).toBeGreaterThan(1088 * 0.85);
  expect(leadLines[0].width * scale).toBeLessThanOrEqual(1088 + 1);
  expect(["広げて進めます。", "全社へ広げて進めます。", "1月に全社へ広げて進めます。"]).toContain(leadLines[1].text);

  // pptx では、リード文も画面の行で改行し、文節の区切りを保つ（PowerPoint は文節を知らず語の途中で折る）。
  // リード文の右には余白があり、書体の違いで行が延びても枠に収まるので、画面の行のまま固定する。
  const xml = await exportSlide1Xml(page);
  const leadPptx = pptxLines(spWithText(xml, "測定を始め"));
  expect(leadPptx).toHaveLength(1);
  expect(leadPptx[0].map((l) => l.trim())).toEqual(leadLines.map((l) => l.text.trim()));
});

test("pptx の改行は画面の行で入れ、書体の違いで枠に収まらない行は改行せず PowerPoint に折り返させ、単位の小さい数値は 1 行のまま", async ({ page }) => {
  const notes = [
    "窓口の担当者が受け付けた内容を確かめてから、回答の候補を選んで送り返す流れに改めます。",
    "よくある質問への回答を先に整え、担当者が確かめる手間を少しずつ減らしていきます。",
  ];
  // 和文と英数字の境目の多い文（境目ごとに字の間が空く書体では行が延び、枠に収まらない）。
  const mixed = "A案は1日に3回、B案は1日に5回、C案は1日に8回、D案は1日に12回、E案は1日に20回の確認を行い、F案は2回、G案は4回、H案は6回、I案は9回、J案は15回とした。";
  await openDeck(page, "pptx-phrase-lines", [
    '<section class="layout-content"><h2>導入の進め方</h2><div class="cols">' +
      notes.map((n, i) => `<div class="card"><p class="stat-value">${i ? "55" : "2,250"}<span class="unit">${i ? "%" : "万円"}</span></p><p class="stat-label">指標${i + 1}</p><p>${n}</p></div>`).join("") +
      "</div></section>",
    `<section class="layout-split"><div><h2>比較の結果</h2></div><div><p>${mixed}</p></div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  // 1 字ずつの下端で行に分ける（単位の小さい字も同じ行に数える）。
  const lines = (el: Element) => {
    const text = el.firstChild as Text;
    const range = el.ownerDocument.createRange();
    const out: string[] = [];
    let bottom: number | null = null;
    for (let i = 0; i < text.length; i++) {
      range.setStart(text, i);
      range.setEnd(text, i + 1);
      const r = range.getClientRects()[0];
      if (bottom === null || Math.abs(r.bottom - bottom) > 4) out.push("");
      bottom = r.bottom;
      out[out.length - 1] += text.data[i];
    }
    return out;
  };
  await expect(canvas.locator(".card")).toHaveCount(2, { timeout: 20_000 });
  await canvas.locator(".cols").evaluate((el) => el.ownerDocument.fonts.ready.then(() => true));
  const cardLines: string[][] = [];
  for (let i = 0; i < notes.length; i++) cardLines.push(await canvas.locator(".card > p:last-child").nth(i).evaluate(lines));
  // 前提: カードの文は画面で 2 行以上に折れる。
  for (const ls of cardLines) expect(ls.length).toBeGreaterThan(1);

  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".layout-split p")).toBeVisible({ timeout: 20_000 });
  const mixedLines = await canvas.locator(".layout-split p").evaluate(lines);
  // 前提: 左右分割の文は画面で 2 行以上に折れる。
  expect(mixedLines.length).toBeGreaterThan(1);

  const xmls = await exportSlideXmls(page);
  const shape = (xml: string, needle: string) => pptxLines(spWithText(xml, needle));
  // カードの文は画面の行とまったく同じ所で改行する（カードの地まで枠を広げれば書体の違いでも収まる）。
  notes.forEach((n, i) => {
    const ps = shape(xmls[0], n.slice(0, 8));
    expect(ps, n).toHaveLength(1);
    expect(ps[0].map((l) => l.trim()), n).toEqual(cardLines[i].map((l) => l.trim()));
  });
  // 数値と小さい単位は 1 行のまま（単位の字の上端が低くても次の行に数えない）。
  for (const v of ["2,250万円", "55%"]) expect(shape(xmls[0], v)).toEqual([[v]]);
  // 境目の多い文は改行を入れず、字を落とさず 1 行の段落にする（PowerPoint が枠の幅で折り返す）。
  const ps = shape(xmls[1], "A案は");
  expect(ps).toHaveLength(1);
  expect(ps[0]).toHaveLength(1);
  expect(ps[0][0].replace(/\s/g, "")).toBe(mixed);
});

test("左右分割の外側の端はほかのスライドと同じ 96px の余白で、本文と注記がページ番号の右端（1184px）を越えない（pptx も同じ位置）", async ({ page }) => {
  // 実 LLM の稟議デッキで、右の段の箇条が 1207px まで来てページ番号の右端より外に出ていた。
  const text = "新入社員60名を対象に、メンター制度を2027年4月に開始し、配属後3カ月の定着を人事部が月次で確認する";
  // 注記は 2 行に折れる長さにする（1 行の文字の箱は、PowerPoint で折れないよう右へ余裕を足して書き出すため）。
  const note = "注: 費用は2026年度の実績と2027年度の見積もりによる。講師費・会場費・教材費を含み、社内の人件費と受講者の移動費は含まない。メンターの手当は人事部の予算で別に持つ。";
  await openDeck(page, "split-edge", [
    `<section class="layout-split"><div class="panel"><h2>色面が左</h2></div><div><p class="edge">${text}</p><p class="footnote">${note}</p></div></section>`,
    `<section class="layout-split"><div><p class="edge">${text}</p><p class="footnote">${note}</p></div><div class="panel"><p class="edge">${text}</p></div></section>`,
    // 注記をスライドの直下に置く（最後の子が注記でも、右の段の右は 96px）。
    `<section class="layout-split"><div class="panel"><h2>注記が最後</h2></div><div><p class="edge">${text}</p></div><p class="footnote">${note}</p></section>`,
    // 段に置いたカードは、外側の端でもカードの内側の余白のまま（左右で食い違わない）。
    `<section class="layout-split"><div class="card"><h3>カードの段</h3><p>${text}</p></div><div class="panel"><h2>色面</h2></div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const box = async (sel: string, i = 0) => (await canvas.locator(sel).nth(i).boundingBox())!;
  const near = (a: number, b: number) => Math.abs(a - b) < 1.5;
  await expect(canvas.locator("p.edge")).toHaveCount(1, { timeout: 20_000 });
  // 枠の大きさで割り戻す（編集画面のキャンバスは 1280 より小さく描かれる）。
  const section = await box("section");
  const x = (px: number) => ((px - section.x) * 1280) / section.width;
  const right = (b: { x: number; width: number }) => x(b.x + b.width);
  // 色面が左: 色面の字は左 96px から、本文と注記の右端は 1184px。
  expect(near(x((await box(".panel h2")).x), 96)).toBe(true);
  expect(right(await box("p.edge"))).toBeCloseTo(1184, 0);
  expect(right(await box(".footnote"))).toBeCloseTo(1184, 0);

  // 色面が右: 本文と注記は左 96px から、色面の字の右端は 1184px。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator("p.edge")).toHaveCount(2, { timeout: 20_000 });
  expect(near(x((await box("p.edge", 0)).x), 96)).toBe(true);
  expect(near(x((await box(".footnote")).x), 96)).toBe(true);
  expect(right(await box("p.edge", 1))).toBeCloseTo(1184, 0);

  await page.getByTestId("slide-filmstrip").getByRole("option").nth(2).click();
  await expect(canvas.getByText("注記が最後")).toBeVisible({ timeout: 20_000 });
  expect(right(await box("p.edge"))).toBeCloseTo(1184, 0);
  // スライド直下の注記は段の余白を受けず、ほかのスライドと同じ 96px から 1184px まで。
  expect(near(x((await box(".footnote")).x), 96)).toBe(true);
  expect(right(await box(".footnote"))).toBeCloseTo(1184, 0);

  await page.getByTestId("slide-filmstrip").getByRole("option").nth(3).click();
  await expect(canvas.getByText("カードの段")).toBeVisible({ timeout: 20_000 });
  const pad = await canvas.locator(".card").evaluate((el) => [getComputedStyle(el).paddingLeft, getComputedStyle(el).paddingRight]);
  expect(pad).toEqual(["28px", "28px"]);

  // pptx の文字の箱も同じ位置（1280px = 12192000 EMU。文字の箱は PowerPoint で折れ直さないよう幅を 2px 足して書き出す）。
  const emu = 12192000 / 1280;
  // 字はタグを除いて探す（画面の行で改行した文は行ごとのランに分かれる）。
  const shapes = (xml: string, s: string) =>
    [...xml.matchAll(/<p:sp>[\s\S]*?<\/p:sp>/g)]
      .filter((m) => m[0].replace(/<[^>]+>/g, "").includes(s))
      .map((m) => {
        const [, ox, cx] = /<a:off x="(\d+)" y="\d+"\/><a:ext cx="(\d+)"/.exec(m[0])!;
        return { left: Number(ox) / emu, right: (Number(ox) + Number(cx)) / emu, fixed: /<a:br\b/.test(m[0]) };
      });
  // 文字の箱の右端の上限。改行を画面の行で固定した文は、書体の違いで延びる分だけ右の余白へ枠を広げてよい
  // （字の行は画面と同じ所で終わる。広げるのはスライドの端から 24px まで）。固定しない文は 1184px で折り返させる。
  const rightLimit = (s: { fixed: boolean }) => (s.fixed ? 1280 - 24 : 1187);
  const xmls = await exportSlideXmls(page);
  // 色面が左: 本文と注記は色面の右（1280 × 0.42 + 72）から始まり、1184px で終わる。
  const first = [...shapes(xmls[0], "メンター制度を"), ...shapes(xmls[0], "講師費")];
  expect(first).toHaveLength(2);
  for (const s of first) {
    expect(Math.abs(s.left - (1280 * 0.42 + 72))).toBeLessThan(1.5);
    expect(s.right).toBeLessThanOrEqual(rightLimit(s));
  }
  const second = [...shapes(xmls[1], "メンター制度を"), ...shapes(xmls[1], "講師費")];
  expect(second).toHaveLength(3);
  for (const s of second) {
    expect(s.left).toBeGreaterThanOrEqual(95);
    expect(s.right).toBeLessThanOrEqual(rightLimit(s));
  }
});

test("箇条は 2 行に折れても最後の行に文節が 1 つだけ残らず、pptx では項目ごとに 1 つの段落のまま PowerPoint に折り返させる", async ({ page }) => {
  // 実 LLM の稟議デッキの決めてほしいこと（左右分割で字を上げた箇条）。「〜すること」の「こと」だけが次の行に残っていた。
  const items = [
    "年間費用を1,800万円から2,100万円へ増額すること",
    "新入社員60名を対象に、メンター制度を2027年4月に開始すること",
    "刷新した研修を2027年4月入社から実施すること",
  ];
  // 半角空白の所で折れる英語の箇条と、2 行に折れる目次の章名も書き出す（2・3 枚目）。
  const english = [
    "Migrate customer onboarding to the new Salesforce workflow by April",
    "Retire the legacy ticket queue after the pilot",
    "Train every regional team lead in May",
  ];
  const split = (list: string[]) =>
    `<section class="layout-split"><div class="panel"><p class="eyebrow">ご承認事項</p><h2>増額300万円とメンター制度の開始</h2></div><div><h3>今回決めていただきたいこと</h3><ul>${list.map((x) => `<li>${x}</li>`).join("")}</ul></div></section>`;
  const chapter = "既存システムの課題と段階的な移行方針の整理";
  await openDeck(page, "wrap-list", [
    split(items),
    split(english),
    `<section class="layout-content"><h2>論点</h2><div class="cols"><div><h3>章立て</h3><ol class="agenda"><li><span class="agenda-num">01</span>${chapter}</li></ol></div><div><h3>要点</h3><p>説明</p></div></div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("li")).toHaveCount(3, { timeout: 20_000 });
  const lines = (el: Element) => {
    // 1 字ずつの位置から行に分ける。
    const text = el.firstChild as Text;
    const range = el.ownerDocument.createRange();
    const out: { text: string; width: number }[] = [];
    let top: number | null = null;
    for (let i = 0; i < text.length; i++) {
      range.setStart(text, i);
      range.setEnd(text, i + 1);
      const r = range.getClientRects()[0];
      // 行末で折った欧文の空白は字の箱を持たない。
      if (!r) continue;
      if (top === null || Math.abs(r.top - top) > 2) out.push({ text: "", width: 0 });
      top = r.top;
      const line = out[out.length - 1];
      line.text += text.data[i];
      line.width += r.width;
    }
    return out;
  };
  // 字を上げた箇条が 2 行に折れる大きさで描かれている（1 行に収まると折り返しを確かめられない）。
  expect(await canvas.locator("li").first().evaluate((el) => getComputedStyle(el).fontSize)).toBe("26px");
  for (const i of [0, 1, 2]) {
    const ls = await canvas.locator("li").nth(i).evaluate(lines);
    expect(ls.length, items[i]).toBe(2);
    // 最後の行が最初の行の半分より短くならない（行の長さをそろえ、「こと」だけを残さない）。
    expect(ls[1].width, `${items[i]}: ${ls.map((l) => l.text).join(" / ")}`).toBeGreaterThan(ls[0].width * 0.5);
  }

  // pptx では、箇条は項目ごとに 1 つの段落で、改行は画面の行の切れ目にだけ入る（書体の違いで行が延びても枠に収まるときだけ
  // 画面の行で固定し、収まらないときは 1 行の段落のまま PowerPoint に折り返させる。行が割れ直して箱からあふれない）。
  const screen = async (slide: number, count: number, marker: string) => {
    await page.getByTestId("slide-filmstrip").getByRole("option").nth(slide).click();
    // 1・2 枚目はどちらも 3 項目なので、項目の数ではなくその枚の字で切り替わりを待つ。
    await expect(canvas.locator("li").filter({ hasText: marker })).toHaveCount(1, { timeout: 20_000 });
    await expect(canvas.locator("li")).toHaveCount(count);
    const out: string[][] = [];
    for (let i = 0; i < count; i++) out.push((await canvas.locator("li").nth(i).evaluate(lines)).map((l) => l.text));
    return out;
  };
  const [jaLines, enLines] = [await screen(0, 3, "メンター制度を"), await screen(1, 3, "Salesforce")];
  // 目次の章名の画面の行（番号の後ろの字のノード）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(2).click();
  await expect(canvas.locator(".agenda li")).toHaveCount(1, { timeout: 20_000 });
  const chapterLines = await canvas.locator(".agenda li").evaluate((li) => {
    const text = li.lastChild as Text;
    const range = li.ownerDocument.createRange();
    const out: string[] = [];
    let top: number | null = null;
    for (let i = 0; i < text.length; i++) {
      range.setStart(text, i);
      range.setEnd(text, i + 1);
      const r = range.getClientRects()[0];
      if (!r) continue;
      if (top === null || Math.abs(r.top - top) > 2) out.push("");
      top = r.top;
      out[out.length - 1] += text.data[i];
    }
    return out;
  });
  const xmls = await exportSlideXmls(page);
  const shape = (xml: string, text: string) => pptxLines(spWithText(xml, text));
  const ja = shape(xmls[0], "メンター制度を");
  expect(ja).toHaveLength(3);
  ja.forEach((ls, i) => expectScreenLinesOrOne(ls, jaLines[i], items[i]));
  // 1 行の段落に戻すときは、折れ目の空白を落とさない（「the new」が「thenew」にならない）。
  const en = shape(xmls[1], "Salesforce");
  expect(en).toHaveLength(3);
  en.forEach((ls, i) => {
    if (ls.length === 1) expect(ls[0]).toBe(english[i]);
    else expect(ls.map((l) => l.trim())).toEqual(enLines[i].map((l) => l.trim()));
  });
  // 目次の章名も同じ（改行は画面の行の切れ目にだけ入る）。章名の中の改行の位置（字数）が、画面の行の切れ目の位置に含まれる。
  const at = (ls: string[]) => ls.slice(0, -1).map((_, i) => ls.slice(0, i + 1).join("").replace(/\s/g, "").length);
  const toc = shape(xmls[2], chapter).find((ls) => ls.join("").replace(/\s/g, "").includes(chapter));
  expect(toc, chapter).toBeDefined();
  const start = (toc ?? []).join("").replace(/\s/g, "").indexOf(chapter);
  const tocBreaks = at(toc ?? []).map((n) => n - start).filter((n) => n > 0 && n < chapter.length);
  expect(chapterLines.join("").replace(/\s/g, "")).toBe(chapter);
  for (const n of tocBreaks) expect(at(chapterLines), `${chapter}: ${(toc ?? []).join(" / ")}`).toContain(n);
});

test("段組の段の本文は 2〜3 行に折れても行の長さをそろえ、最後の行に文の終わりだけを残さない（行の数は変えず、幅の広い段は従来どおり・pptx は画面の行で改行する）", async ({ page }) => {
  // 実 LLM の障害報告のデッキ。2 段の段では「18分後の発覚です。」、4 段の箱では「検知します。」だけが次の行に残っていた。
  const two = ["顧客からの電話で障害を把握しました。発生から18分後の発覚です。", "復旧手順書が古く、実作業を担える担当者は1名でした。"];
  const four = [
    "全証明書を監視対象に追加し、期限切れ前に検知します。",
    "証明書更新を自動化し、手作業の設定漏れを防ぎます。",
    "手順書を改訂し、作業できる担当者を1名から3名にします。",
    "年2回の訓練で、手順と役割分担を実践確認します。",
  ];
  const wide = "発生から18分後に顧客からの電話で障害を把握し、担当者が手順書に沿って復旧作業を始めました。";
  await openDeck(page, "wrap-cols", [
    `<section class="layout-content"><h2>原因</h2><div class="cols"><div><h3>発見の遅れ</h3><p>${two[0]}</p></div><div><h3>復旧の長期化</h3><p>${two[1]}</p></div></div></section>`,
    `<section class="layout-content"><h2>再発防止</h2><div class="cols">${four.map((t, i) => `<div><p class="heading-bar">施策${i + 1}</p><p>${t}</p></div>`).join("")}</div></section>`,
    // 幅の広い段（grow）の本文は均さない（2 行が幅の半ばで終わって不自然に見える）。
    `<section class="layout-content"><h2>経緯</h2><div class="cols"><div class="grow"><h3>経過</h3><p>${wide}</p></div><div><h3>補足</h3><p>説明</p></div></div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const boxes = canvas.locator(".cols > div > p:not([class])");
  await expect(boxes).toHaveCount(2, { timeout: 20_000 });
  // 行ごとの幅（1 字ずつの位置から行に分ける）と、折り返しを既定（wrap）に戻したときの行の数を返す。
  const measure = (el: Element) => {
    const lines = () => {
      const out: { text: string; width: number }[] = [];
      const range = el.ownerDocument.createRange();
      const walker = el.ownerDocument.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      let top: number | null = null;
      for (let n = walker.nextNode() as Text | null; n; n = walker.nextNode() as Text | null) {
        for (let i = 0; i < n.length; i++) {
          range.setStart(n, i);
          range.setEnd(n, i + 1);
          const r = range.getClientRects()[0];
          if (!r) continue;
          if (top === null || Math.abs(r.top - top) > 2) out.push({ text: "", width: 0 });
          top = r.top;
          out[out.length - 1].text += n.data[i];
          out[out.length - 1].width += r.width;
        }
      }
      return out;
    };
    const p = el as HTMLElement;
    const wrap = getComputedStyle(p).getPropertyValue("text-wrap-style");
    const now = lines();
    p.style.setProperty("text-wrap", "wrap");
    const plain = lines().length;
    p.style.removeProperty("text-wrap");
    return { wrap, now, plain };
  };
  const screenLines: string[][] = [];
  const check = async (i: number, label: string) => {
    const m = await boxes.nth(i).evaluate(measure);
    screenLines.push(m.now.map((l) => l.text));
    expect(m.wrap, label).toBe("balance");
    const shown = m.now.map((l) => l.text).join(" / ");
    expect(m.now.length, `${label}: ${shown}`).toBeGreaterThanOrEqual(2);
    // 行の数は既定の折り返しと同じ（箱の高さ・fit.ts の見積もりを変えない）。
    expect(m.now.length, `${label}: ${shown}`).toBe(m.plain);
    // 最後の行が最初の行の半分より短くならない。
    expect(m.now[m.now.length - 1].width, `${label}: ${shown}`).toBeGreaterThan(m.now[0].width * 0.5);
  };
  await check(0, two[0]);
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(boxes).toHaveCount(4, { timeout: 20_000 });
  for (const [i, t] of four.entries()) await check(i, t);
  // 札（heading-bar）など class の付いた段の文は対象にしない。
  const wrapStyle = (el: Element) => getComputedStyle(el).getPropertyValue("text-wrap-style");
  expect(await canvas.locator(".cols p.heading-bar").first().evaluate(wrapStyle)).not.toBe("balance");
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(2).click();
  await expect(canvas.locator(".cols > .grow > p")).toHaveCount(1, { timeout: 20_000 });
  expect(await canvas.locator(".cols > .grow > p").evaluate(wrapStyle)).not.toBe("balance");

  // pptx では段の本文の改行は画面の行の切れ目にだけ入る（行の長さをそろえた画面の行のまま。書体の違いで行が延びて
  // 枠に収まらないときは、1 つの段落のまま PowerPoint に折り返させ、行が割れ直して箱からあふれない）。
  const xmls = await exportSlideXmls(page);
  for (const [s, text, k] of [[0, two[0], 0], [1, four[0], 1]] as const) {
    const ls = pptxLines(spWithText(xmls[s], text.slice(0, 8)));
    expect(ls, text).toHaveLength(1);
    expectScreenLinesOrOne(ls[0], screenLines[k], text);
  }
});

test("段組の箱で 1 つの段だけ見出しが 2 行に折れても、どの段も文を同じ高さから始め、pptx も同じ位置に置く（3 つ以上の組を持つ段・箱にしない段組は従来どおり）", async ({ page }) => {
  // 実 LLM の営業研修のデッキ。3 段の箱の右の段だけ見出しが 2 行に折れ、その段の文だけが 1 行下がって始まっていた。
  const cols = [
    ["「導入費が高い」", "「初期費用だけでなく、紙の申請を回す手間も含めて比べませんか。削れる作業を一緒に洗い出します。」"],
    ["「移行が大変そう」", "「今の申請の流れと承認の順を伺い、どこを変える必要があるか画面で確かめましょう。」"],
    ["「今の会計システムとつながる？」", "「お使いの会計システム名を伺えますか。連携先に含まれるか確かめ、含まれれば受け渡しの流れをご案内します。」"],
  ];
  const row = (items: string[][]) => `<div class="cols">${items.map(([h, t]) => `<div><h3>${h}</h3><p>${t}</p></div>`).join("")}</div>`;
  await openDeck(page, "cols-head-row", [
    `<section class="layout-content"><h2>断られたら、懸念を聞いてから具体策で返す</h2><p class="lead">費用・移行・連携の懸念を切り分け、相手の条件を確かめてから案内します。</p>${row(cols)}<p class="takeaway">切り返しの後は、相手の懸念を確かめる質問につなげる。</p></section>`,
    // 1 つの段が見出しと文 2 つを持つ段組（組の高さが段で違うので、格子にしない）。
    `<section class="layout-content"><h2>補足のある懸念</h2><div class="cols"><div><h3>${cols[0][0]}</h3><p>${cols[0][1]}</p><p>月額の内訳を添えます。</p></div><div><h3>${cols[1][0]}</h3><p>${cols[1][1]}</p></div><div><h3>${cols[2][0]}</h3><p>${cols[2][1]}</p></div></div></section>`,
    // 後ろに段落が続く段組は箱にしない（data-fit が付かない）ので、格子にもしない。
    `<section class="layout-content"><h2>手引きのある懸念</h2>${row(cols)}<p>詳しくは手引きを参照してください。</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const thumb = (n: number) => page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  // 段組の display と、段ごとの見出し・文の上端（スライドの座標）。
  const measure = async (frame: FrameLocator) =>
    frame.locator(".cols").evaluate((el) => ({
      display: getComputedStyle(el).display,
      // 見出しの要素は格子の段の高さに伸びるので、字の範囲を測る。
      heads: Array.from(el.querySelectorAll(":scope > div > h3"), (h) => {
        const range = h.ownerDocument.createRange();
        range.selectNodeContents(h);
        const r = range.getBoundingClientRect();
        return { top: r.top, height: r.height };
      }),
      // 見出しの要素の高さ（格子の段の高さに伸びると、pptx で 1 行の見出しを複数行として置く）。
      headBoxes: Array.from(el.querySelectorAll(":scope > div > h3"), (h) => h.getBoundingClientRect().height),
      texts: Array.from(el.querySelectorAll(":scope > div > h3 + p"), (p) => p.getBoundingClientRect().top),
      boxes: Array.from(el.children, (d) => d.getBoundingClientRect().height),
    }));
  await expect(canvas.locator(".cols > div")).toHaveCount(3, { timeout: 20_000 });
  for (const frame of [canvas, thumb(0)]) {
    await expect(async () => {
      const m = await measure(frame);
      expect(m.display).toBe("grid");
      // 前提: 右の段の見出しだけが 2 行に折れている。
      expect(m.heads[2].height).toBeGreaterThan(m.heads[0].height * 1.6);
      expect(Math.abs(m.heads[0].height - m.heads[1].height)).toBeLessThanOrEqual(1);
      // 見出しの頭も文の頭も段どうしでそろい、箱の高さも同じ。
      for (const h of m.heads) expect(Math.abs(h.top - m.heads[0].top)).toBeLessThanOrEqual(1);
      // 1 行の見出しの要素は 1 行の高さのまま（2 行の見出しの段の高さに伸びない）。
      expect(m.headBoxes[0]).toBeLessThan(m.headBoxes[2] * 0.7);
      for (const t of m.texts) expect(Math.abs(t - m.texts[0])).toBeLessThanOrEqual(1);
      for (const b of m.boxes) expect(Math.abs(b - m.boxes[0])).toBeLessThanOrEqual(1);
    }).toPass({ timeout: 10_000 });
  }
  // 結論の帯は下の余白の内側に収まる（見出しの段をそろえて箱が高くなっても、はみ出さない）。
  const bandBottom = await canvas.locator(".takeaway").evaluate((el) => {
    const slide = el.closest("section")!.getBoundingClientRect();
    return ((el.getBoundingClientRect().bottom - slide.top) / slide.height) * 720;
  });
  expect(bandBottom).toBeLessThanOrEqual(720 - 72 + 1);

  // 組の数が段で違う段組・箱にしない段組は、従来どおり段ごとに上から詰める（格子にしない）。
  for (const [i, title] of [[1, "補足のある懸念"], [2, "手引きのある懸念"]] as const) {
    await page.getByTestId("slide-filmstrip").getByRole("option").nth(i).click();
    await expect(canvas.locator("h2")).toHaveText(title, { timeout: 20_000 });
    await expect(async () => {
      const m = await measure(canvas);
      expect(m.display).toBe("flex");
      expect(m.texts[2] - m.texts[0]).toBeGreaterThan(m.heads[0].height * 0.6);
    }).toPass({ timeout: 10_000 });
  }

  // pptx でも 3 つの段の文は同じ高さから始まる。
  const xmls = await exportSlideXmls(page);
  const topOf = (xml: string, text: string) => {
    const sp = Array.from(xml.matchAll(/<p:sp>.*?<\/p:sp>/gs), (m) => m[0]).find((s) => s.replace(/<[^>]+>/g, "").includes(text));
    expect(sp, text).toBeDefined();
    return Number(/<a:off x="\d+" y="(\d+)"/.exec(sp!)![1]);
  };
  const tops = cols.map(([, t]) => topOf(xmls[0], t.slice(0, 8)));
  // 1px = 9525 EMU。
  for (const y of tops) expect(Math.abs(y - tops[0])).toBeLessThanOrEqual(9525 * 2);
  // 1 行の見出しは 1 行の高さの枠で置く（2 行の見出しの枠より低い）。
  const heightOf = (xml: string, text: string) => {
    const sp = Array.from(xml.matchAll(/<p:sp>.*?<\/p:sp>/gs), (m) => m[0]).find((s) => s.replace(/<[^>]+>/g, "") === text);
    expect(sp, text).toBeDefined();
    return Number(/<a:ext cx="\d+" cy="(\d+)"/.exec(sp!)![1]);
  };
  expect(heightOf(xmls[0], cols[0][0])).toBeLessThan(heightOf(xmls[0], cols[2][0]) * 0.7);
});

test("横に並べた手順の本文は 2〜3 行に折れても行の長さをそろえ、最後の行に文の終わりだけを残さない（縦に並べた手順は従来どおり・pptx は画面の行で改行する）", async ({ page }) => {
  // 実 LLM の PC 更新の計画のデッキ。3 段の手順で「展開。」「実施。」だけが次の行に残っていた。
  // 1 段目は和字だけにする（数字・英字の幅は書体で違い、CI の書体では折れる所が変わって前提が崩れた。和字は
  // どの書体でも 1 字分の幅なので、既定の折り返しでは「展開。」だけが次の行に残る）。
  const three = [
    "利用者と端末の準備を整えて展開。",
    "900台。購入費1.62億円相当。拠点単位で順次入れ替え。",
    "900台。購入費1.62億円相当。生産ラインの停止日に合わせて実施。",
  ];
  const step = (i: number, h: string, t: string) => `<div class="step"><p class="step-num">${i}</p><div><h3>${h}</h3><p>${t}</p></div></div>`;
  await openDeck(page, "wrap-steps", [
    `<section class="layout-content"><h2>3期に分けて更新</h2><p class="lead">各期の対象と進め方です。</p><div class="steps row">${three.map((t, i) => step(i + 1, `第${i + 1}期`, t)).join("")}</div><p class="takeaway">期限の前に更新を終えます。</p></section>`,
    // 縦に並べた手順は 1 段が広く、1 行に収まる文が多いので均さない。
    `<section class="layout-content"><h2>進め方</h2><div class="steps">${three.map((t, i) => step(i + 1, `第${i + 1}期`, t)).join("")}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const texts = canvas.locator(".steps.row .step p:not(.step-num)");
  await expect(texts).toHaveCount(3, { timeout: 20_000 });
  // 字の置き換わりで行が変わらないよう、フォントの読み込みを待ってから測る。
  await texts.first().evaluate((el) => el.ownerDocument.fonts.ready.then(() => true));
  // 行ごとの幅（1 字ずつの位置から行に分ける）と、折り返しを既定（wrap）に戻したときの行の数・最後の行の幅を返す。
  const measure = (el: Element) => {
    const lines = () => {
      const out: { text: string; width: number }[] = [];
      const range = el.ownerDocument.createRange();
      const walker = el.ownerDocument.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      let top: number | null = null;
      for (let n = walker.nextNode() as Text | null; n; n = walker.nextNode() as Text | null) {
        for (let i = 0; i < n.length; i++) {
          range.setStart(n, i);
          range.setEnd(n, i + 1);
          const r = range.getClientRects()[0];
          if (!r) continue;
          if (top === null || Math.abs(r.top - top) > 2) out.push({ text: "", width: 0 });
          top = r.top;
          out[out.length - 1].text += n.data[i];
          out[out.length - 1].width += r.width;
        }
      }
      return out;
    };
    const p = el as HTMLElement;
    const wrap = getComputedStyle(p).getPropertyValue("text-wrap-style");
    const now = lines();
    p.style.setProperty("text-wrap", "wrap");
    const plain = lines();
    p.style.removeProperty("text-wrap");
    return { wrap, now, plain, box: p.getBoundingClientRect().width };
  };
  let shortBefore = 0;
  const screenLines: string[][] = [];
  for (const [i, t] of three.entries()) {
    const m = await texts.nth(i).evaluate(measure);
    screenLines.push(m.now.map((l) => l.text));
    const shown = m.now.map((l) => l.text).join(" / ");
    expect(m.wrap, t).toBe("balance");
    expect(m.now.length, `${t}: ${shown}`).toBeGreaterThanOrEqual(2);
    // 行の数は既定の折り返しと同じ（箱の高さ・fit.ts の見積もりを変えない）。
    expect(m.now.length, `${t}: ${shown}`).toBe(m.plain.length);
    // 最後の行が段の幅の 3 割より短くならない。
    expect(m.now[m.now.length - 1].width, `${t}: ${shown}`).toBeGreaterThan(m.box * 0.3);
    if (m.plain[m.plain.length - 1].width < m.box * 0.3) shortBefore++;
  }
  // 前提: 既定の折り返しでは、最後の行に文の終わりだけが残る段がある。
  expect(shortBefore).toBeGreaterThan(0);
  // 番号の円は対象にしない。
  const wrapStyle = (el: Element) => getComputedStyle(el).getPropertyValue("text-wrap-style");
  expect(await canvas.locator(".steps.row .step-num").first().evaluate(wrapStyle)).not.toBe("balance");
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator(".steps:not(.row) .step p:not(.step-num)")).toHaveCount(3, { timeout: 20_000 });
  expect(await canvas.locator(".steps:not(.row) .step p:not(.step-num)").first().evaluate(wrapStyle)).not.toBe("balance");

  // pptx の手順の本文は、改行を入れるなら画面の行とまったく同じ所で入れ、入れないなら 1 つの段落のまま字を落とさない
  // （書体の違いで行が延びて枠に収まらないときは改行を外し、行が割れ直して箱からあふれないようにする）。
  const xmls = await exportSlideXmls(page);
  for (const [i, text] of three.entries()) {
    // 2 段目と 3 段目は書き出しが同じなので、文の終わりで箱を探す。
    const ls = pptxLines(spWithText(xmls[0], text.slice(-8)));
    expect(ls, text).toHaveLength(1);
    expectScreenLinesOrOne(ls[0], screenLines[i], text);
  }
});

test("工程表は最も右で終わるセルまでを幅いっぱいに描き、半年を 6 列で書いても左半分に詰まらない（続く帯は区切りを見せる）", async ({ page }) => {
  const row = (label: string, bar: string) => `<div class="gantt-row"><p class="gantt-label">${label}</p>${bar}</div>`;
  await openDeck(page, "gantt-cols", [
    // 1カ月 = 1 列の 6 列。最後の帯は span を書かない（span-1 と同じ）。
    `<section class="layout-content"><h2>半年</h2><div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-3">4〜6月</p><p class="from-4 span-3">7〜9月</p></div>${row("設計", '<p class="gantt-bar from-1 span-2">4〜5月</p>')}${row("展開", '<p class="gantt-bar from-6">9月</p>')}</div><div class="gantt">${row("準備", '<p class="gantt-bar from-1 span-2">2週</p>')}${row("公開", '<p class="gantt-bar from-3">1週</p>')}</div>` +
      `<div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-2">Q1</p><p class="from-3 span-2">Q2</p><p class="from-5 span-2">Q3</p></div>` +
      `${row("応答", '<p class="gantt-bar from-1 span-2">設計</p><p class="gantt-bar from-3 span-2">試行</p><p class="gantt-bar from-5 span-2">展開</p>')}` +
      // 列を空けた帯と、左の帯を後ろに書いた行。
      `${row("間", '<p class="gantt-bar from-1 span-2">準備</p><p class="gantt-bar from-5 span-2">公開</p>')}${row("逆", '<p class="gantt-bar from-3 span-2">後</p><p class="gantt-bar from-1 span-2">先</p>')}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const scale = canvas.locator(".gantt-scale").first();
  await expect(scale).toBeVisible({ timeout: 20_000 });
  const box = async (sel: string) => (await canvas.locator(sel).first().boundingBox())!;
  const rowBox = await box(".gantt-scale");
  const [h1, h2, last] = await Promise.all([box(".gantt-scale > .from-1"), box(".gantt-scale > .from-4"), box(".gantt-bar.from-6")]);
  // 目盛りの 2 つの区切りは同じ幅で、2 つ目と最後の帯は行の右端まで届く。
  expect(Math.abs(h1.width - h2.width)).toBeLessThan(2);
  expect(Math.abs(h2.x + h2.width - (rowBox.x + rowBox.width))).toBeLessThan(2);
  expect(Math.abs(last.x + last.width - (rowBox.x + rowBox.width))).toBeLessThan(2);
  // 帯の長さは列の数に比例する（2 列の帯は 1 列の帯の 2 倍）。
  const first = await box(".gantt-bar.from-1");
  expect(Math.abs(first.width / last.width - 2)).toBeLessThan(0.05);

  // 目盛りの無い工程表で、span を書かない帯がいちばん右で終わる → その帯が 3 列目として右端に届く。
  const second = canvas.locator(".gantt").nth(1);
  const [row2, a, b] = await Promise.all(
    [second.locator(".gantt-row").first(), second.locator(".gantt-bar.from-1"), second.locator(".gantt-bar.from-3")].map(
      async (l) => (await l.boundingBox())!,
    ),
  );
  expect(Math.abs(b.x + b.width - (row2.x + row2.width))).toBeLessThan(2);
  expect(Math.abs(a.width / b.width - 2)).toBeLessThan(0.05);

  // 同じ行で続く帯（設計→試行→展開）は、後ろの帯の頭を空けて区切りを見せる（続く帯が 1 本の帯に溶けていた）。
  // 行の最初の帯は目盛りの区切りとそろえたまま、最後の帯は右端まで届く。
  const third = canvas.locator(".gantt").nth(2);
  const [scale3, ...phases] = await Promise.all(
    [third.locator(".gantt-scale > .from-1"), ...[1, 3, 5].map((n) => third.locator(".gantt-row").nth(1).locator(`.gantt-bar.from-${n}`))].map(
      async (l) => (await l.boundingBox())!,
    ),
  );
  // 編集面はスライドを縮めて描くので、1280px の幅に直して測る。
  const k = (await box("section")).width / 1280;
  expect(Math.abs(phases[0].x - scale3.x) / k).toBeLessThan(1);
  for (const [prev, next] of [
    [phases[0], phases[1]],
    [phases[1], phases[2]],
  ])
    expect((next.x - (prev.x + prev.width)) / k).toBeGreaterThan(3);
  const row3 = (await third.locator(".gantt-row").nth(1).boundingBox())!;
  expect(Math.abs(phases[2].x + phases[2].width - (row3.x + row3.width))).toBeLessThan(2);
  // 空けた帯も字の入る幅は変えない（幅が減ると、1 列の帯の短い字が「…」で切れた）。
  const inner = await third
    .locator(".gantt-row")
    .nth(1)
    .locator(".gantt-bar")
    .evaluateAll((els) =>
      els.map((el) => {
        const style = getComputedStyle(el);
        return el.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
      }),
    );
  expect(Math.abs(inner[1] - inner[0])).toBeLessThan(1);
  // 列を空けた帯と、後ろに書いた左の帯は空けず、目盛りの区切りにそろえる（HTML の並びでは選ばない）。
  const [scale5, gapped, before] = await Promise.all(
    [third.locator(".gantt-scale > .from-5"), third.locator(".gantt-row").nth(2).locator(".from-5"), third.locator(".gantt-row").nth(3).locator(".from-1")].map(
      async (l) => (await l.boundingBox())!,
    ),
  );
  expect(Math.abs(gapped.x - scale5.x) / k).toBeLessThan(1);
  expect(Math.abs(before.x - scale3.x) / k).toBeLessThan(1);
});

test("行の少ない工程表は、本文の最後か結論の帯の前なら残りの高さへ行を広げ、行の多い工程表は従来の高さのまま", async ({ page }) => {
  const row = (label: string, from: number) =>
    `<div class="gantt-row"><p class="gantt-label">${label}</p><p class="gantt-bar from-${from} span-3">${label}</p></div>`;
  const scale =
    '<div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-3">Q1</p><p class="from-4 span-3">Q2</p><p class="from-7 span-3">Q3</p><p class="from-10 span-3">Q4</p></div>';
  const gantt = (labels: string[], withScale = true) =>
    `<div class="gantt">${withScale ? scale : ""}${labels.map((l, i) => row(l, (i % 4) * 3 + 1)).join("")}</div>`;
  const long = "現行のファイルサーバー ACL の棚卸しと権限メタデータの付与と移行計画の策定と関係部署との調整";
  await openDeck(page, "gantt-fill", [
    `<section class="layout-content"><h2>3 か国の順序</h2><p class="lead">国ごとに着手をずらす。</p>${gantt(["シンガポール", "タイ", "ベトナム"])}<p class="takeaway">次の国は採算を確かめてから。</p></section>`,
    `<section class="layout-content"><h2>2 つの工程</h2>${gantt(["開発", "展開"])}</section>`,
    `<section class="layout-content"><h2>目盛りなしの 3 つ</h2>${gantt(["調査", "試行", "展開"], false)}</section>`,
    `<section class="layout-content"><h2>5 つの工程</h2>${gantt(["要件", "設計", "開発", "試験", "移行"])}</section>`,
    `<section class="layout-content"><h2>長い工程名</h2>${gantt([long, long, long], false)}<p class="takeaway">棚卸しを先に済ませる。</p></section>`,
    `<section class="layout-content"><h2>6 つの工程</h2>${gantt(["要件", "設計", "開発", "試験", "移行", "定着"])}<p class="takeaway">移行は年度末に寄せる。</p></section>`,
    `<section class="layout-content"><h2>目盛りなしの 6 つ</h2>${gantt(["要件", "設計", "開発", "試験", "移行", "定着"], false)}</section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  const rows = canvas.locator(".gantt-row:not(.gantt-scale)");
  /// 行ごとの、スライドの座標（px。編集画面は縮めて描くので、スライドの高さ 720 に直す）での高さと、
  /// 行の中身（工程名・帯）の下端が行の下端からはみ出す量。
  const measure = () =>
    rows.evaluateAll((els) =>
      els.map((el) => {
        const k = el.closest("section")!.getBoundingClientRect().height / 720;
        const r = el.getBoundingClientRect();
        const bottom = Math.max(...[...el.children].map((c) => c.getBoundingClientRect().bottom));
        return { height: r.height / k, over: (bottom - r.bottom) / k };
      }),
    );
  const box = (selector: string) =>
    canvas
      .locator(selector)
      .first()
      .evaluate((el) => {
        const s = el.closest("section")!.getBoundingClientRect();
        const r = el.getBoundingClientRect();
        const k = s.height / 720;
        return { top: (r.top - s.top) / k, bottom: (r.bottom - s.top) / k };
      });
  /// n 番目のスライドを開き、見出しが変わって行が count 個そろってから測る（行の数が同じスライドが続くと、
  /// 行の数だけを待っては切り替わる前のスライドを測る）。
  const open = async (n: number, count: number, title: string) => {
    await filmstrip.nth(n).click();
    await expect(canvas.locator("h2")).toHaveText(title, { timeout: 20_000 });
    await expect(rows).toHaveCount(count, { timeout: 20_000 });
    return measure();
  };
  const widened = (list: { height: number; over: number }[]) => {
    for (const { height, over } of list) {
      expect(height).toBeGreaterThan(75);
      expect(height).toBeLessThanOrEqual(100);
      expect(over).toBeLessThanOrEqual(1);
    }
  };
  // 3 行と帯: 行は従来の 56px より高く、90px ほどまでに留め、帯は下の方まで下りる。帯との間は 48px。
  await expect(rows).toHaveCount(3, { timeout: 20_000 });
  widened(await measure());
  const [chart, band] = await Promise.all([box(".gantt"), box(".takeaway")]);
  expect(band.top - chart.bottom).toBeGreaterThan(44);
  expect(band.bottom).toBeGreaterThan(560);
  expect(band.bottom).toBeLessThanOrEqual(720 - 72);
  // 2 行だけ・目盛りの無い 3 行・目盛りと 5 行でも、行は同じ 90px ほどまでに広げる（目盛りの行は数えない）。
  widened(await open(1, 2, "2 つの工程"));
  widened(await open(2, 3, "目盛りなしの 3 つ"));
  widened(await open(3, 5, "5 つの工程"));
  // 工程名が折り返して残りが足りないときは、行を中身より低くしない（隣の行に字が重ならない）。
  for (const { height, over } of await open(4, 3, "長い工程名")) {
    expect(height).toBeGreaterThan(100);
    expect(over).toBeLessThanOrEqual(1);
  }
  // 6 行の工程表は、目盛りの有無に関わらず従来の高さ（56px）のまま。
  for (const { height } of await open(5, 6, "6 つの工程")) expect(height).toBeLessThan(60);
  for (const { height } of await open(6, 6, "目盛りなしの 6 つ")) expect(height).toBeLessThan(60);
});

test("年をまたぐ工程表は年の目盛りを月の目盛りの上に重ね、期限の菱形を期限の月の終わりの区切りに置いて、帯があっても下の余白に収める", async ({ page }) => {
  const row = (label: string, cells: string) => `<div class="gantt-row"><p class="gantt-label">${label}</p>${cells}</div>`;
  const years = row("", '<p class="from-1 span-9">2030年</p><p class="from-10 span-3">2031年</p>').replace("gantt-row", "gantt-row gantt-scale");
  const quarters = row("", ["4〜6月", "7〜9月", "10〜12月", "1〜3月"].map((q, i) => `<p class="from-${i * 3 + 1} span-3">${q}</p>`).join("")).replace(
    "gantt-row",
    "gantt-row gantt-scale",
  );
  const bars =
    row("調査", '<p class="gantt-bar from-1 span-3">3カ月</p>') +
    row("構築", '<p class="gantt-bar from-4 span-4">4カ月</p>') +
    row("試験", '<p class="gantt-bar from-8 span-3">3カ月</p>') +
    row("切替", '<p class="gantt-bar from-11 span-2">2カ月</p>');
  const marks = row("期限", '<p class="gantt-mark from-1 span-3">方式の決定 6月末</p><p class="gantt-mark from-4 span-9">新環境へ切替 3月末</p>');
  const gantt = (body: string) => `<div class="gantt">${years}${quarters}${body}${marks}</div>`;
  // 指針の上限（年の目盛りがあれば期限を含めて 4 行）に、2 行の導入文と 2 行の結論の帯を足した 1 枚目。
  const threeBars = bars.split("</div>").slice(0, 3).join("</div>") + "</div>";
  await openDeck(page, "gantt-mark", [
    `<section class="layout-content"><h2>1 年で切り替える</h2><p class="lead">2030年4月に現行の環境の調査を始め、構築と試験を経て翌年3月末に新しい環境へ切り替えます。方式は6月末までに決め、10月からの構築の前提にします。切り替えの前の2カ月は、旧環境と並行して動かします。</p>${gantt(threeBars)}<p class="takeaway">方式の決定が構築・試験・切替のすべての工程の前提になるため、6月末の判断を1週でも遅らせないことが、翌年3月末の切り替えと旧環境の保守契約の終了に間に合わせる条件になる。</p></section>`,
    `<section class="layout-content"><h2>広げる工程表</h2>${gantt(bars)}</section>`,
    `<section class="layout-content"><h2>2 行の工程表</h2>${gantt(row("構築", '<p class="gantt-bar from-1 span-8">8カ月</p>'))}</section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  await expect(canvas.locator(".gantt-mark")).toHaveCount(2, { timeout: 20_000 });
  /// スライドの座標（px）での要素の矩形と、下罫の太さ（px）。
  const box = (selector: string) =>
    canvas
      .locator(selector)
      .first()
      .evaluate((el) => {
        const s = el.closest("section")!.getBoundingClientRect();
        const r = el.getBoundingClientRect();
        const k = s.height / 720;
        const border = parseFloat(getComputedStyle(el).borderBottomWidth);
        return { left: (r.left - s.left) / k, right: (r.right - s.left) / k, top: (r.top - s.top) / k, bottom: (r.bottom - s.top) / k, border };
      });
  /// 菱形（疑似要素）の幅（px）。
  const diamond = () =>
    canvas
      .locator(".gantt-mark")
      .first()
      .evaluate((el) => parseFloat(getComputedStyle(el, "::after").width));

  // 年の行は細い罫、差し色の太い罫は月の行の下にだけ引く。
  const [yearRow, monthRow] = await Promise.all([box(".gantt-scale"), box(".gantt-scale + .gantt-scale")]);
  expect(yearRow.border).toBe(1);
  expect(monthRow.border).toBe(3);
  expect(monthRow.top).toBeGreaterThanOrEqual(yearRow.bottom - 0.5);
  // 菱形の中心は、期限の月の終わりの区切り（6月の列の右端）に乗る。最後の列で終わる印は、菱形の右端を図の右端（本文の右の
  // 余白 1184px）にそろえ、余白へはみ出さない。字は菱形の左に収まる。
  const size = await diamond();
  expect(size).toBeGreaterThan(12);
  const [june, lastCell, first, second] = await Promise.all([
    box(".gantt-scale + .gantt-scale > .from-1"),
    box(".gantt-scale + .gantt-scale > .from-10"),
    box(".gantt-mark.from-1"),
    box(".gantt-mark.from-4"),
  ]);
  const k = await canvas.locator("section").first().evaluate((el) => el.getBoundingClientRect().height / 720);
  expect(Math.abs(first.right - size / 2 - june.right)).toBeLessThan(1.5);
  expect(Math.abs(second.right - lastCell.right)).toBeLessThan(1.5);
  expect(second.right).toBeLessThanOrEqual(1184.5);
  const textRight = await canvas
    .locator(".gantt-mark.from-1")
    .evaluate((el) => {
      const range = document.createRange();
      range.selectNodeContents(el);
      return range.getBoundingClientRect().right - el.closest("section")!.getBoundingClientRect().left;
    });
  expect(textRight / k).toBeLessThanOrEqual(first.right - size);
  // 菱形は実際にその区切りの上に描かれる（区切りの中心の小さな正方形が差し色で埋まる）。
  const accent = await canvas
    .locator(".gantt-mark")
    .first()
    .evaluate((el) => getComputedStyle(el, "::after").backgroundColor.match(/\d+/g)!.slice(0, 3).map(Number));
  const [juneBox, markBox, slideBox] = await Promise.all([
    canvas.locator(".gantt-scale + .gantt-scale > .from-1").boundingBox(),
    canvas.locator(".gantt-mark.from-1").boundingBox(),
    canvas.locator("section").first().boundingBox(),
  ]);
  const half = (4 * slideBox!.height) / 720;
  const png = await page.screenshot({
    clip: { x: juneBox!.x + juneBox!.width - half, y: markBox!.y + markBox!.height / 2 - half, width: half * 2, height: half * 2 },
  });
  const filled = await page.evaluate(
    async ({ data, rgb }) => {
      const img = new Image();
      img.src = `data:image/png;base64,${data}`;
      await img.decode();
      const c = document.createElement("canvas");
      c.width = img.naturalWidth;
      c.height = img.naturalHeight;
      const g = c.getContext("2d")!;
      g.drawImage(img, 0, 0);
      const d = g.getImageData(0, 0, c.width, c.height).data;
      let hit = 0;
      for (let i = 0; i < d.length; i += 4) {
        if (Math.abs(d[i] - rgb[0]) + Math.abs(d[i + 1] - rgb[1]) + Math.abs(d[i + 2] - rgb[2]) < 40) hit++;
      }
      return hit / (d.length / 4);
    },
    { data: png.toString("base64"), rgb: accent },
  );
  expect(filled).toBeGreaterThan(0.8);
  // 2 行の導入文と 2 行の結論の帯があっても、帯は下の余白（648px）の内側に収まる。
  const lines = (selector: string) =>
    canvas.locator(selector).evaluate((el) => {
      const cs = getComputedStyle(el);
      const inner = el.getBoundingClientRect().height - parseFloat(cs.paddingTop) - parseFloat(cs.paddingBottom);
      return Math.round(inner / parseFloat(cs.lineHeight));
    });
  expect(await lines(".lead")).toBe(2);
  expect(await lines(".takeaway")).toBe(2);
  expect((await box(".takeaway")).bottom).toBeLessThanOrEqual(649);

  // 本文の最後の工程表は、目盛りの 2 行を除いた 5 行を残りの高さへ広げ、下の余白に収める。
  await filmstrip.nth(1).click();
  await expect(canvas.locator("h2")).toHaveText("広げる工程表", { timeout: 20_000 });
  const heights = await canvas.locator(".gantt-row:not(.gantt-scale)").evaluateAll((els) =>
    els.map((el) => el.getBoundingClientRect().height / (el.closest("section")!.getBoundingClientRect().height / 720)),
  );
  expect(heights).toHaveLength(5);
  for (const h of heights) {
    expect(h).toBeGreaterThan(74);
    expect(h).toBeLessThanOrEqual(88.5);
  }
  expect((await box(".gantt")).bottom).toBeLessThanOrEqual(649);

  // 行の少ない工程表は、年と月の目盛りの 2 行の分だけを足した高さまでにし、行を 88px より高くしない。
  await filmstrip.nth(2).click();
  await expect(canvas.locator("h2")).toHaveText("2 行の工程表", { timeout: 20_000 });
  const few = await canvas.locator(".gantt-row:not(.gantt-scale)").evaluateAll((els) =>
    els.map((el) => el.getBoundingClientRect().height / (el.closest("section")!.getBoundingClientRect().height / 720)),
  );
  expect(few).toHaveLength(2);
  for (const h of few) {
    expect(h).toBeGreaterThan(80);
    expect(h).toBeLessThanOrEqual(88.5);
  }
});

test("工程表の期限は菱形を差し色の図形にし、何の期限かと時期は編集できる文字のまま pptx に入る（画像にしない）", async ({ page }) => {
  const row = (label: string, cells: string) => `<div class="gantt-row"><p class="gantt-label">${label}</p>${cells}</div>`;
  await openDeck(page, "pptx-gantt-mark", [
    `<section class="layout-content"><h2>日程</h2><div class="gantt">${row("構築", '<p class="gantt-bar from-1 span-4">4カ月</p>')}${row("期限", '<p class="gantt-mark from-1 span-2">方式の決定 5月末</p><p class="gantt-mark from-3 span-4">本番切替 7月末</p>')}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".gantt-mark")).toHaveCount(2, { timeout: 20_000 });

  const zip = await exportPptx(page);
  const xml = await zip.file("ppt/slides/slide1.xml")!.async("string");
  const count = (text: string) => xml.split(`<a:t>${text}</a:t>`).length - 1;
  for (const text of ["方式の決定 5月末", "本番切替 7月末", "4カ月"]) expect(count(text)).toBe(1);
  // 菱形は期限ごとに差し色の菱形の図形になり、画像にはしない。図形は期限の字の右に置かれる。
  expect(xml).not.toContain("<p:pic>");
  const accent = await canvas
    .locator(".gantt-mark")
    .first()
    .evaluate((el) => getComputedStyle(el, "::after").backgroundColor);
  const hex = accent
    .match(/\d+/g)!
    .slice(0, 3)
    .map((n) => Number(n).toString(16).padStart(2, "0"))
    .join("")
    .toUpperCase();
  const shapes = [...xml.matchAll(/<p:sp>[\s\S]*?<\/p:sp>/g)].map((m) => m[0]);
  const diamonds = shapes.filter((sp) => sp.includes('prst="diamond"'));
  expect(diamonds).toHaveLength(2);
  const offX = (sp: string) => Number(sp.match(/<a:off x="(\d+)"/)![1]);
  for (const sp of diamonds) expect(sp).toContain(`<a:srgbClr val="${hex}"`);
  for (const text of ["方式の決定 5月末", "本番切替 7月末"]) {
    const label = shapes.find((sp) => sp.includes(`<a:t>${text}</a:t>`))!;
    expect(diamonds.some((d) => offX(d) > offX(label))).toBe(true);
  }
});

test("前に見出しとリード文しか無い本文の最後の縦棒は残りの高さを使い（従来より低くしない）、棒が 2 本なら列を寄せる（結論の帯が続くもの・前に図などがあるもの・段組みの中は従来のまま）", async ({
  page,
}) => {
  const col = (value: number, h: number, label: string) =>
    `<div class="chart-col"><p class="chart-value">${value}<span class="unit">万件</span></p><div class="chart-bar h-${h}"></div><p class="chart-label">${label}</p></div>`;
  const chart = (cols: [number, number, string][]) => `<div class="chart">${cols.map((c) => col(...c)).join("")}</div>`;
  const years = (labels: string[]) => chart(labels.map((l, i) => [12 + i * 3, Math.round(((i + 1) / labels.length) * 100), l]));
  const two = chart([
    [12, 100, "導入前"],
    [5, 42, "導入後"],
  ]);
  const longLabel = "2022年度（窓口一本化前の実績・電話とメールとチャットと来訪と郵送とFAXと代表電話の合計件数・速報値）";
  const code = `<pre>${Array.from({ length: 6 }, (_, i) => `step ${i + 1}: 集計する`).join("\n")}</pre>`;
  const band = "増加に見合う体制を来期に整え、夜間・休日の一次対応を外部に委託するかを 3 月の会議で決める。";
  const lead = "窓口を一本化した 2022 年度から伸びが加速した。夜間・休日の問い合わせが全体の 3 割を超え、平日昼の体制だけでは応えきれなくなっている。";
  await openDeck(page, "chart-fill", [
    `<section class="layout-content"><h2>5 本だけ</h2>${years(["2020年度", "2021年度", "2022年度", "2023年度", "2024年度"])}</section>`,
    `<section class="layout-content"><h2>3 本と帯</h2>${years(["2022年度", "2023年度", "2024年度"])}<p class="takeaway">増加に見合う体制を来期に整える。</p></section>`,
    `<section class="layout-content"><h2>後ろに本文</h2>${two}<p>夜間の比率も上がった。</p></section>`,
    `<section class="layout-content"><h2>段組みの中</h2><div class="cols"><div><h3>処理時間</h3>${two}</div><div><h3>誤り件数</h3>${two}</div></div></section>`,
    `<section class="layout-content"><h2>リードと 2 行の帯</h2><p class="lead">${lead}</p>${years(["2022年度", "2023年度", "2024年度"])}<p class="takeaway">${band}</p><p class="footnote">出典: 問い合わせ管理システム（2025 年 3 月末時点）</p></section>`,
    `<section class="layout-content"><h2>4 行のラベル</h2><h3>年度別の件数</h3>${years([longLabel, "2023年度", "2024年度", "2025年度"])}<p class="footnote">出典: 問い合わせ管理システム</p></section>`,
    `<section class="layout-content"><h2>リードと 4 本</h2><p class="lead">${lead}</p>${years(["2021年度", "2022年度", "2023年度", "2024年度"])}</section>`,
    `<section class="layout-content"><h2>夜間・休日の問い合わせは 3 年で 2 倍に増え、平日昼の体制では応えきれない</h2><p class="lead">${lead}</p><h3>年度別の件数</h3>${years(["2022年度（窓口一本化前の実績・電話とメールの合計）", "2023年度", "2024年度"])}<p class="footnote">出典: 問い合わせ管理システム</p></section>`,
    `<section class="layout-content"><h2>前にコード</h2>${code}${years(["2022年度（窓口一本化前の実績・電話とメールの合計）", "2023年度", "2024年度"])}<p class="footnote">出典: 問い合わせ管理システム</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// 最初のグラフの棒・値・ラベルと、前の要素・結論の帯・注記の位置（スライドの座標。編集画面は縮めて描くので、
  /// スライドの高さ 720 に直す）。ラベルの折れ方で位置が変わるので、字の読み込みを待ってから測る。
  const measure = () =>
    canvas
      .locator(".chart")
      .first()
      .evaluate(async (chart) => {
        await chart.ownerDocument.fonts.ready;
        const section = chart.closest("section")!;
        const s = section.getBoundingClientRect();
        const k = s.height / 720;
        const rect = (el: Element | null) => {
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return { top: (r.top - s.top) / k, bottom: (r.bottom - s.top) / k, left: (r.left - s.left) / k, right: (r.right - s.left) / k };
        };
        const all = (sel: string) => [...chart.querySelectorAll(sel)].map((el) => rect(el)!);
        return {
          chart: rect(chart)!,
          prev: rect(chart.previousElementSibling)!,
          bars: all(".chart-bar"),
          values: all(".chart-value"),
          labels: all(".chart-label"),
          band: rect(section.querySelector(".takeaway")),
          note: rect(section.querySelector(".footnote")),
        };
      });
  const open = async (n: number, title: string) => {
    if (n > 0) await filmstrip.nth(n).click();
    await expect(canvas.locator("h2")).toHaveText(title, { timeout: 20_000 });
    await expect(canvas.locator(".chart-bar").first()).toBeVisible();
    return measure();
  };
  const height = (b: { top: number; bottom: number }) => b.bottom - b.top;
  const width = (b: { left: number; right: number }) => b.right - b.left;
  type M = Awaited<ReturnType<typeof measure>>;
  /// 値とラベルがグラフの外へはみ出さず、値は前の要素に重ならず、ラベルは下の余白（と注記）に掛からない。
  const inside = (m: M) => {
    for (const v of m.values) {
      expect(v.top).toBeGreaterThanOrEqual(m.chart.top - 1);
      expect(v.top).toBeGreaterThanOrEqual(m.prev.bottom);
    }
    for (const l of m.labels) {
      expect(l.bottom).toBeLessThanOrEqual(m.chart.bottom + 1);
      expect(l.bottom).toBeLessThanOrEqual(m.note ? m.note.top - 16 : 720 - 72);
    }
  };
  const bars = (m: M, tallest: number, thick: number) => {
    expect(Math.abs(height(m.bars[m.bars.length - 1]) - tallest)).toBeLessThan(2);
    for (const b of m.bars) expect(Math.abs(width(b) - thick)).toBeLessThan(2);
  };

  // 本文の最後の 5 本: 100% の棒は 320px で止め、グラフは下の余白の内側に収まる。列は幅いっぱいに等分のまま。
  // 図は上に寄せ、値は見出しから従来と同じ 32px の所に置く。
  const a = await open(0, "5 本だけ");
  inside(a);
  expect(Math.abs(Math.min(...a.values.map((v) => v.top)) - a.prev.bottom - 32)).toBeLessThan(2);
  bars(a, 320, 120);
  expect(a.chart.bottom).toBeLessThanOrEqual(720 - 72);
  expect(a.labels[4].right - a.labels[0].left).toBeGreaterThan(1000);
  // 結論の帯が続く: 従来の 240px のまま（帯が 2 行になると余りが無い）。
  bars(await open(1, "3 本と帯"), 240, 120);
  // 後ろに本文が続く 2 本: 高さは従来のまま、列を寄せて中央に置く（棒の太さは変えない）。
  const c = await open(2, "後ろに本文");
  expect(Math.abs(height(c.bars[0]) - 240)).toBeLessThan(2);
  for (const b of c.bars) expect(Math.abs(width(b) - 120)).toBeLessThan(2);
  expect(c.labels[1].right - c.labels[0].left).toBeLessThan(760);
  expect(Math.abs((c.labels[0].left + c.labels[1].right) / 2 - 640)).toBeLessThan(4);
  // 段組みの中の 2 本: 列は段の幅いっぱいのまま。
  const d = await open(3, "段組みの中");
  expect(Math.abs(height(d.bars[0]) - 240)).toBeLessThan(2);
  expect(d.labels[1].right - d.labels[0].left).toBeGreaterThan(480);
  // リード文と 2 行の帯と注記: 棒はリード文のときの 192px のまま、帯は注記から 24px 以上離れる。
  const e = await open(4, "リードと 2 行の帯");
  inside(e);
  bars(e, 192, 120);
  expect(e.note!.top - e.band!.bottom).toBeGreaterThanOrEqual(24);
  // 小見出しの後ろで、ラベルが 4 行に折れる 4 本: 棒は従来の 240px より低くせず、値もラベルもはみ出さない。
  const f = await open(5, "4 行のラベル");
  expect(height(f.labels[0])).toBeGreaterThan(94);
  inside(f);
  expect(height(f.bars[3])).toBeGreaterThanOrEqual(239);
  for (const b of f.bars) expect(Math.abs(width(b) - 120)).toBeLessThan(2);
  // リード文と 4 本: 従来の 192px より高く伸ばし、値はリード文から離れる。
  const g = await open(6, "リードと 4 本");
  inside(g);
  expect(height(g.bars[3])).toBeGreaterThan(240);
  expect(g.chart.bottom).toBeLessThanOrEqual(720 - 72);
  // 見出し・リード文が 2 行で残りが足りない: リード文のときの 192px で描き（伸ばさない）、ラベルは注記に掛からない。
  await filmstrip.nth(7).click();
  await expect(canvas.locator("h3")).toHaveText("年度別の件数", { timeout: 20_000 });
  const h = await measure();
  expect(Math.abs(height(h.bars[2]) - 192)).toBeLessThan(2);
  for (const v of h.values) expect(v.top).toBeGreaterThanOrEqual(h.prev.bottom);
  for (const l of h.labels) expect(l.bottom).toBeLessThanOrEqual(h.note!.top);
  // 前にコードがある: 従来の 240px のまま（伸ばすとコードが縮めず、ラベルが注記に掛かった）。
  const i = await open(8, "前にコード");
  inside(i);
  expect(Math.abs(height(i.bars[2]) - 240)).toBeLessThan(2);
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
  await page.getByTestId("slide-export-pptx").click();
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
  // 表紙のグラデーションの地は、題を画像化せずスライド背景のネイティブなグラデーションに写る。
  expect(xml).toMatch(/<p:bg><p:bgPr><a:gradFill[^>]*><a:gsLst>(<a:gs pos="\d+"><a:srgbClr val="[0-9A-F]{6}"\/><\/a:gs>){3}<\/a:gsLst><a:lin ang="\d+"/);
  expect(xml).not.toContain("<p:pic>");
});

test("フッターとページ番号は表紙を除く全描画面と pptx に出て、目次は自動番号にならない", async ({ page }) => {
  await openDeck(page, "pptx-chrome", [
    '<section class="layout-title"><h1>枠の確認</h1></section>',
    '<section class="layout-content"><h2>目次</h2><ol class="agenda">' +
      '<li><span class="agenda-num">01</span>現状と課題</li>' +
      '<li><span class="agenda-num">02</span>解決の方針</li></ol></section>',
  ]);

  // テーマのメニューでフッターを入れる（ページ番号は既定で出る）。
  await page.getByTestId("slide-theme").click();
  await expect(page.getByTestId("slide-page-numbers")).toBeChecked();
  await page.getByTestId("slide-footer-input").fill("© 2026 Example");
  await page.keyboard.press("Escape");

  // サムネイル: 表紙には枠が無く、2 枚目にはフッターとページ番号が出る。
  const thumb = (i: number) =>
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(i);
  await expect(thumb(1).locator(".slide-chrome .slide-footer")).toHaveText("© 2026 Example");
  await expect(thumb(1).locator(".slide-chrome .slide-page")).toHaveText("2");
  await expect(thumb(0).locator(".slide-chrome")).toHaveCount(0);

  // 編集キャンバス: 表紙には枠が無く、2 枚目を開くと同じ枠が出る。
  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h1")).toHaveText("枠の確認", { timeout: 20_000 });
  await expect(canvas.locator(".slide-chrome")).toHaveCount(0);
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator("h2")).toHaveText("目次", { timeout: 20_000 });
  await expect(canvas.locator(".slide-chrome .slide-footer")).toHaveText("© 2026 Example");
  await expect(canvas.locator(".slide-chrome .slide-page")).toHaveText("2");

  const [cover, agenda] = await exportSlideXmls(page);
  // 表紙には枠を出さない。
  expect(cover).not.toContain("© 2026 Example");
  expect(cover).not.toContain('type="slidenum"');
  // 本文のスライドはフッターがテキストで、ページ番号は PowerPoint のスライド番号フィールドで出る
  // （並べ替えても番号が追従する）。
  expect(agenda).toContain("© 2026 Example");
  expect(agenda).toContain('type="slidenum"');
  // 目次の番号は自前の文字で、箇条書きの自動番号（buAutoNum）は付かない。
  expect(agenda).toContain(">01</a:t>");
  expect(agenda).not.toContain("buAutoNum");

  // ページ番号を切ると、サムネイルからも消える。
  await page.keyboard.press("Escape");
  await page.getByTestId("slide-theme").click();
  await page.getByTestId("slide-page-numbers").click();
  await page.keyboard.press("Escape");
  await expect(thumb(1).locator(".slide-chrome .slide-page")).toHaveCount(0);
  await expect(thumb(1).locator(".slide-chrome .slide-footer")).toHaveText("© 2026 Example");
});

test("左右分割のフッターとページ番号は、色面が左右どちらの段にあっても乗る地で読める色にし、フッターは色面にはみ出さない", async ({ page }) => {
  // 色面が右の段だと、白いフッターが白い地に、補助色のページ番号が色面に乗って読めなかった。
  const body = "<div><h2>本文</h2><ul><li>箇条</li></ul></div>";
  const panel = '<div class="panel"><h2>色面</h2></div>';
  await openDeck(page, "split-chrome", [
    '<section class="layout-title"><h1>枠の確認</h1></section>',
    `<section class="layout-split">${panel}${body}</section>`,
    `<section class="layout-split">${body}${panel}</section>`,
    // 下端の注記を最後に置いても、色面は右の段とみなす。
    `<section class="layout-split">${body}${panel}<p class="footnote">出典: 社内調べ</p></section>`,
    // 色面の無い左右分割は、本文と同じ枠。
    `<section class="layout-split">${body}<div><h2>右</h2><p>本文</p></div></section>`,
  ]);
  await page.getByTestId("slide-theme").click();
  await page.getByTestId("slide-footer-input").fill("© 2026 Example 社外秘・無断転載を禁じます。内容は検討中のもので、今後変わることがあります。");
  await page.keyboard.press("Escape");
  const thumb = (i: number) =>
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(i);
  const lum = (rgb: string) => {
    const [r, g, b] = rgb.match(/\d+(\.\d+)?/g)!.slice(0, 3).map((n) => {
      const v = Number(n) / 255;
      return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (a: string, b: string) => {
    const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
    return (x + 0.05) / (y + 0.05);
  };
  /// フッター・ページ番号それぞれの字の色と、その中央の下にある地の色（不透明な地を持つ最も手前の要素）。
  const read = (i: number | FrameLocator) =>
    (typeof i === "number" ? thumb(i) : i)
      .locator(".slide-chrome")
      .evaluate((chrome) => {
        const doc = chrome.ownerDocument;
        const ground = (el: Element) => {
          const r = el.getBoundingClientRect();
          for (const under of doc.elementsFromPoint(r.left + r.width / 2, r.top + r.height / 2)) {
            if (chrome.contains(under)) continue;
            const bg = getComputedStyle(under).backgroundColor;
            if (!/rgba\(.*,\s*0\)$/.test(bg)) return bg;
          }
          return getComputedStyle(doc.body).backgroundColor;
        };
        const panelEl = doc.querySelector(".layout-split > .panel");
        const pr = panelEl?.getBoundingClientRect();
        return {
          variant: chrome.getAttribute("data-variant"),
          parts: [".slide-footer", ".slide-page"].map((sel) => {
            const el = chrome.querySelector(sel)!;
            const r = el.getBoundingClientRect();
            return { sel, color: getComputedStyle(el).color, ground: ground(el), left: r.left, right: r.right };
          }),
          panel: pr ? { left: pr.left, right: pr.right } : null,
        };
      });
  await expect(thumb(4).locator(".slide-chrome .slide-page")).toHaveText("5");
  const expected = ["split", "split-right", "split-right", "plain"];
  for (const [k, i] of [1, 2, 3, 4].entries()) {
    await expect(thumb(i).locator(".slide-chrome .slide-footer")).toContainText("© 2026 Example");
    const m = await read(i);
    for (const p of m.parts) expect(contrast(p.color, p.ground), `#${i} ${p.sel}`).toBeGreaterThanOrEqual(4.5);
    expect(m.variant, `#${i} variant`).toBe(expected[k]);
    const [footer, pageNum] = m.parts;
    if (m.variant === "split") expect(footer.right, `#${i} footer on panel`).toBeLessThanOrEqual(m.panel!.right);
    if (m.variant === "split-right") {
      // フッターは色面の手前で切り、ページ番号は色面の中。
      expect(footer.right, `#${i} footer before panel`).toBeLessThanOrEqual(m.panel!.left);
      expect(pageNum.left, `#${i} page on panel`).toBeGreaterThanOrEqual(m.panel!.left);
    }
  }
  // 編集キャンバスでも同じ枠（キャンバスはスライドの最上位と直下の要素だけから枠を決める）。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  for (const [k, i] of [1, 2, 4].entries()) {
    await page.getByTestId("slide-filmstrip").getByRole("option").nth(i).click();
    await expect(canvas.locator(".slide-chrome .slide-page")).toHaveText(String(i + 1), { timeout: 20_000 });
    await expect(canvas.locator(".slide-chrome")).toHaveAttribute("data-variant", ["split", "split-right", "plain"][k]);
    const m = await read(canvas);
    for (const p of m.parts) expect(contrast(p.color, p.ground), `canvas #${i} ${p.sel}`).toBeGreaterThanOrEqual(4.5);
  }
});

test("発表の進捗の線は、表紙でも章扉と同じ色面の文字色で引き、本文のスライドではアクセント色にする", async ({ page }) => {
  await openDeck(page, "present-progress", [
    "<section class=\"layout-title\"><h1>来期事業計画</h1></section>",
    "<section class=\"layout-section\"><p class=\"section-num\">01</p><h2>現状</h2></section>",
    "<section class=\"layout-content\"><h2>本文</h2><p>本文の段落</p></section>",
    { html: "<section class=\"layout-title\"><h1>地を指定した表紙</h1></section>", bg: { color: "#ffffff" } },
  ]);
  await page.getByTestId("slide-present").click();
  const bar = page.getByTestId("present-progress");
  const color = () => bar.evaluate((el) => getComputedStyle(el).backgroundColor);
  const step = async (width: RegExp) => {
    await expect(bar).toHaveAttribute("style", width);
    const c = await color();
    await page.keyboard.press("ArrowRight");
    return c;
  };
  const cover = await step(/width: 25%/);
  const section = await step(/width: 50%/);
  const body = await step(/width: 75%/);
  const plainCover = await step(/width: 100%/);
  expect(cover).toBe(section);
  expect(body).not.toBe(section);
  // 地を指定した表紙は色面にならないので、本文と同じ色。
  expect(plainCover).toBe(body);
});

test("PDF: 砂箱で発表する分だけを 1 枚 1 ページで印刷し、ページ番号はデッキの番号のまま", async ({ page }) => {
  // 2 枚目と 3 枚目は同じ id の SVG 定義を持つ（1 つの印刷文書に入ってもぶつからないこと）。
  const content = (title: string, color: string) =>
    `<section class="layout-content"><h2>${title}</h2><p>本文</p>` +
    `<svg width="80" height="20"><defs><linearGradient id="g"><stop offset="0" stop-color="${color}"/></linearGradient></defs>` +
    `<rect width="80" height="20" fill="url(#g)"/></svg></section>`;
  // 印刷を呼んだ時点の印刷文書と、その iframe の sandbox を控える（ヘッドレスでは印刷ダイアログは出ない）。
  // 印刷文書は砂箱（apps オリジン）の中にあり scripts を持たないので、砂箱の側で印刷の呼び出しを捕まえる。
  const printed: { sandbox: string | null; html: string }[] = [];
  await page.exposeBinding("__recordPrint", (_src, rec: { sandbox: string | null; html: string }) => {
    printed.push(rec);
  });
  await page.addInitScript(() => {
    if (!location.pathname.endsWith("/builtin/slide-editor")) return;
    const desc = Object.getOwnPropertyDescriptor(HTMLIFrameElement.prototype, "contentWindow")!;
    const wrap = (el: HTMLIFrameElement, win: Window) =>
      new Proxy(win, {
        get(target, key) {
          const value = Reflect.get(target, key);
          if (key !== "print") return typeof value === "function" ? value.bind(target) : value;
          return () => {
            const record = (window as unknown as { __recordPrint: (r: unknown) => Promise<void> }).__recordPrint;
            void record({ sandbox: el.getAttribute("sandbox"), html: el.contentDocument?.documentElement.outerHTML ?? "" });
            target.print();
          };
        },
      });
    Object.defineProperty(HTMLIFrameElement.prototype, "contentWindow", {
      get(this: HTMLIFrameElement) {
        const win = desc.get!.call(this) as Window | null;
        return win && this.srcdoc ? wrap(this, win) : win;
      },
    });
  });
  await openDeck(page, "pdf", [
    content("一枚目", "#ff0000"),
    { html: content("飛ばす", "#00ff00"), hidden: true },
    content("三枚目", "#0000ff"),
  ]);

  await page.getByTestId("slide-export").click();
  await page.getByTestId("slide-export-pdf").click();
  await expect.poll(() => printed.length, { timeout: 30_000 }).toBe(1);
  // 印刷を閉じれば砂箱の iframe は片付き、失敗の通知も出ない。
  await expect(page.getByTestId("slide-print-frame")).toHaveCount(0);
  await expect(page.getByText("PDF を書き出せませんでした")).toHaveCount(0);

  // 印刷文書の iframe には scripts を与えない。
  expect(printed[0].sandbox).toBe("allow-same-origin allow-modals");
  const doc = await page.evaluate((html) => {
    const d = new DOMParser().parseFromString(html, "text/html");
    return {
      title: d.title,
      csp: d.querySelector('meta[http-equiv="Content-Security-Policy"]')?.getAttribute("content") ?? "",
      scripts: d.querySelectorAll("script").length,
      pages: Array.from(d.querySelectorAll("body > .shiki-print-page"), (p) => ({
        heading: p.querySelector("h2")?.textContent,
        number: p.querySelector(".slide-page")?.textContent,
        gradient: p.querySelector("linearGradient")?.id,
        fill: p.querySelector("rect")?.getAttribute("fill"),
      })),
      css: d.querySelector("style")?.textContent ?? "",
    };
  }, printed[0].html);
  expect(doc.title).toMatch(/^pdf-\d+$/);
  expect(doc.csp).toContain("default-src 'none'");
  expect(doc.scripts).toBe(0);
  expect(doc.pages).toEqual([
    { heading: "一枚目", number: "1", gradient: "p1-g", fill: "url(#p1-g)" },
    { heading: "三枚目", number: "3", gradient: "p3-g", fill: "url(#p3-g)" },
  ]);
  expect(doc.css).toContain("@page { size: 1280px 720px; margin: 0; }");
  await expect(page.getByTestId("slide-export-pdf")).toHaveCount(0);

  // pptx では飛ばすスライドも残し、非表示スライドとして書き出す。
  const xmls = await exportSlideXmls(page);
  expect(xmls).toHaveLength(3);
  expect(xmls[1]).toMatch(/<p:sld [^>]*show="0"/);
  expect(xmls[0]).not.toContain('show="0"');
});

test("地に濃い色を選んだスライドは、見出し・本文をその地で読める色にし、色面を地から離す（pptx にも写る）", async ({ page }) => {
  await openDeck(page, "pptx-darkbg", [
    '<section class="layout-section"><p class="eyebrow">SECTION 01</p><h1>濃い地の章扉</h1></section>',
    { html: '<section class="layout-content"><h2>濃い地の本文</h2><p>説明の文</p></section>', bg: { color: "#0f172a" } },
    { html: '<section class="layout-section"><p class="eyebrow">SECTION 02</p><h1>赤い地の章扉</h1></section>', bg: { color: "#dc2626" } },
    {
      html: '<section class="layout-split"><div class="panel"><h2>色面の結論</h2></div><div><p>右の説明</p></div></section>',
      bg: { color: "#2563eb" },
    },
    '<section class="layout-split"><div class="panel"><h2>色面の<strong>強調</strong></h2></div><div><p>右</p></div></section>',
  ]);
  const xmls = await exportSlideXmls(page);
  // 文字の色（ランの塗り）= その文字列の直前にある最後の色。
  const colorOf = (xml: string, text: string) =>
    [...xml.slice(0, xml.indexOf(`<a:t>${text}`)).matchAll(/<a:srgbClr val="([0-9A-F]{6})"\/>/g)].at(-1)?.[1];
  // テーマの淡い地向けの濃紺（0F172A）のままだと、濃紺の地に溶けて読めなかった。
  expect(colorOf(xmls[1], "濃い地の本文")).toBe("FFFFFF");
  expect(colorOf(xmls[2], "赤い地の章扉")).toBe("FFFFFF");
  // 地を指定しない章扉はテーマの色面の文字（白）のまま。
  expect(colorOf(xmls[0], "濃い地の章扉")).toBe("FFFFFF");
  // 左右分割の色面がテーマの色（2563EB）と同じ地では、色面が地に溶けて境目が消えていた。地から離した色で塗る。
  expect(xmls[3]).toContain('<p:bg><p:bgPr><a:solidFill><a:srgbClr val="2563EB"/>');
  const panelFill = /<p:sp>.*?<a:srgbClr val="([0-9A-F]{6})"\/>/s.exec(xmls[3])?.[1];
  expect(panelFill).toMatch(/^[0-9A-F]{6}$/);
  expect(panelFill).not.toBe("2563EB");
  expect(colorOf(xmls[3], "色面の結論")).toBe("FFFFFF");
  // 色面の中の強調は色面の文字色（白）。本文の見出し色（濃紺）のままだと、青い色面の上で読めなかった。
  expect(colorOf(xmls[4], "強調")).toBe("FFFFFF");
});

test("ドライブの画像は閲覧者の権限で読んで pptx に入り、読めない画像は印の画像になる", async ({ page }) => {
  const missing = "0b8a4a1e-1111-4222-8333-944455556666";
  await openDeck(page, "export-image", [
    '<section class="layout-content"><h2>写真</h2><p>説明</p></section>',
    `<section class="layout-content"><h2>読めない画像</h2><img data-shiki-node="${missing}" alt="x"></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("p")).toHaveText("説明", { timeout: 20_000 });
  await canvas.locator("p").click();
  await page.getByTestId("slide-insert").click();
  await page.getByTestId("slide-insert-image").click();
  const chooser = page.waitForEvent("filechooser");
  await page.getByTestId("slide-insert-image-upload").click();
  // 160×120 の赤い PNG。
  const png = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAKAAAAB4CAIAAAD6wG44AAAAzklEQVR42u3RAQ0AAAjDsMtBBP6DLHw8TaZgze2ouFgAWIAFWIAFWIAFGLAAC7AAC7AACzBgARZgARZgARZgAQYswAIswAIswAIMWIAFWIAFWIAFGLAAC7AAC7AAC7AAAxZgARZgARZgAQYswAIswAIswAIM2AXAAizAAizAAizAgAVYgAVYgAVYgAELsAALsAALsAALMGABFmABFmABFmDAAizAAizAAizAgAVYgAVYgAVYgAUYsAALsAALsAALMGABFmABFmABFmDALjT35qnpGh2Y76UAAAAASUVORK5CYII=",
    "base64",
  );
  await (await chooser).setFiles({ name: "赤い四角.png", mimeType: "image/png", buffer: png });
  await expect(canvas.locator("img[data-shiki-node]")).toHaveAttribute("src", /^data:image\/png/, { timeout: 20_000 });
  // 代替テキストはファイル名から作らず、利用者が書いたものだけが入る（Enter で保存）。
  await expect(canvas.locator("img[data-shiki-node]")).toHaveAttribute("alt", "");
  await canvas.locator("img[data-shiki-node]").click();
  await page.getByTestId("slide-image-alt").click();
  await page.getByTestId("slide-image-alt-input").fill("赤い四角の図");
  await page.getByTestId("slide-image-alt-input").press("Enter");
  await expect(page.getByTestId("slide-image-alt-panel")).toHaveCount(0);
  await expect(canvas.locator("img[data-shiki-node]")).toHaveAttribute("alt", "赤い四角の図");
  // 代替テキストが保存されてから書き出す（書き出しは保存済みのスライドを読む）。
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').first().locator("img[data-shiki-node]"),
  ).toHaveAttribute("alt", "赤い四角の図", { timeout: 20_000 });

  const zip = await exportPptx(page);
  const slide1 = await zip.file("ppt/slides/slide1.xml")!.async("string");
  const slide2 = await zip.file("ppt/slides/slide2.xml")!.async("string");
  // 1 枚目: 上げた画像がそのまま（縦横比 4:3 のまま）ネイティブの画像として入り、代替テキストも付く。
  expect(slide1).toContain("<p:pic>");
  expect(slide1).toContain('descr="赤い四角の図"');
  const ext = /<p:pic>[\s\S]*?<a:ext cx="(\d+)" cy="(\d+)"/.exec(slide1);
  expect(ext).not.toBeNull();
  expect(Number(ext![1]) / Number(ext![2])).toBeCloseTo(4 / 3, 2);
  // 2 枚目: 読めない画像は中身ではなく印（PNG にした画像）で入る。
  expect(slide2).toContain("<p:pic>");
  const media = Object.keys(zip.files).filter((f) => f.startsWith("ppt/media/") && !zip.files[f].dir);
  expect(media.length).toBeGreaterThanOrEqual(2);
  expect(media.every((f) => /\.(png|jpe?g)$/.test(f))).toBe(true);
});

/// 目標の線のある縦棒（値・高さ・強調しない列の組）。目標は先頭の p.chart-target。
function targetChart(cols: [string, number, boolean][], target: [string, number] | null): string {
  const col = ([value, h, dim]: [string, number, boolean], i: number) =>
    `<div class="chart-col${dim ? " dim" : ""}"><p class="chart-value">${value}<span class="unit">万</span></p>` +
    `<div class="chart-bar h-${h}"></div><p class="chart-label">${i + 4}月</p></div>`;
  const line = target ? `<p class="chart-target h-${target[1]}">目標 ${target[0]}<span class="unit">万</span></p>` : "";
  return `<div class="chart">${line}${cols.map(col).join("")}</div>`;
}

test("縦棒の目標の線は棒と同じ尺度の高さに引き、字は右の余白に置いて値を隠さず、pptx にも線と字で写る（目標の無い縦棒・2 本の寄せは従来どおり）", async ({
  page,
}) => {
  const cols: [string, number, boolean][] = [
    ["3.0", 50, true],
    ["6.0", 100, true],
    ["5.5", 92, false],
  ];
  await openDeck(page, "chart-target", [
    `<section class="layout-content"><h2>目標あり</h2>${targetChart(cols, ["6.0", 100])}</section>`,
    `<section class="layout-content"><h2>目標なし</h2>${targetChart(cols, null)}</section>`,
    `<section class="layout-content"><h2>2 本と目標</h2>${targetChart(cols.slice(1), ["6.0", 100])}<p>夜間の比率も上がった。</p></section>`,
    `<section class="layout-content"><h2>2 本で本文の最後</h2>${targetChart(cols.slice(1), ["6.0", 100])}</section>`,
    `<section class="layout-content"><h2>目標を超える</h2>${targetChart(cols, ["4.0", 67])}</section>`,
    `<section class="layout-content"><h2>目標が最も高い</h2><p class="lead">どの月も目標に届かなかった。</p>${targetChart(
      [
        ["3.0", 38, true],
        ["4.0", 50, true],
        ["5.5", 69, false],
      ],
      ["8.0", 100],
    )}</section>`,
    `<section class="layout-content"><h2>カードの中</h2><div class="cols"><div class="card">${targetChart(cols, ["6.0", 100])}</div><div class="card"><p>夜間の比率も上がった。</p></div></div></section>`,
    `<section class="layout-content"><h2>見出し帯の段</h2><div class="cols"><div><p class="heading-bar">会員数</p>${targetChart(cols, ["6.0", 100])}</div><div><p class="heading-bar">所見</p><p>夜間の比率も上がった。</p></div></div></section>`,
    `<section class="layout-content"><h2>1 本と目標</h2>${targetChart([["6.0", 100, false]], ["6.0", 100])}</section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  /// グラフ・目標の線・各列の位置（スライドの座標）と、線の高さで値の中ほどにある要素が値かどうか。
  const measure = () =>
    canvas
      .locator(".chart")
      .first()
      .evaluate(async (chart) => {
        await chart.ownerDocument.fonts.ready;
        const s = chart.closest("section")!.getBoundingClientRect();
        const k = s.height / 720;
        const rect = (el: Element) => {
          const r = el.getBoundingClientRect();
          return { top: (r.top - s.top) / k, bottom: (r.bottom - s.top) / k, left: (r.left - s.left) / k, right: (r.right - s.left) / k };
        };
        const target = chart.querySelector(".chart-target");
        const line = target ? target.getBoundingClientRect() : null;
        // 線（目標の下の罫）の高さで、各列の値・棒の中ほどを指したときに一番上にある要素が、その値・棒かどうか
        // （線に掛からない列は null）。
        const onLine = line
          ? [...chart.querySelectorAll(".chart-value")].map((v) => {
              const r = v.getBoundingClientRect();
              const hit = chart.ownerDocument.elementFromPoint(r.left + r.width / 2, line.bottom - 1);
              return r.top < line.bottom - 1 && r.bottom > line.bottom - 1 ? (hit?.closest(".chart-value") === v) : null;
            })
          : [];
        const onBar = line
          ? [...chart.querySelectorAll(".chart-bar")].map((b) => {
              const r = b.getBoundingClientRect();
              const y = line.bottom - 1;
              return r.top < y - 2 ? chart.ownerDocument.elementFromPoint(r.left + r.width / 2, y) === b : null;
            })
          : [];
        const value = chart.querySelector(".chart-value")!;
        return {
          onBar,
          prev: chart.previousElementSibling ? rect(chart.previousElementSibling) : null,
          valueGround: getComputedStyle(value).backgroundColor,
          ground: getComputedStyle(chart.closest(".card, .cols > div") ?? chart.closest("section")!).backgroundColor,
          chart: rect(chart),
          padRight: parseFloat(getComputedStyle(chart).paddingRight),
          target: target ? rect(target) : null,
          targetBorder: target ? parseFloat(getComputedStyle(target).borderBottomWidth) : 0,
          bars: [...chart.querySelectorAll(".chart-bar")].map(rect),
          cols: [...chart.querySelectorAll(".chart-col")].map(rect),
          onLine,
        };
      });
  const open = async (n: number, title: string) => {
    if (n > 0) await filmstrip.nth(n).click();
    await expect(canvas.locator("h2")).toHaveText(title, { timeout: 20_000 });
    await expect(canvas.locator(".chart-bar").first()).toBeVisible();
    return measure();
  };

  // 目標 6.0 の線は、同じ 6.0 の棒（h-100）の上端の高さに引き、グラフの幅いっぱいに通す。
  const a = await open(0, "目標あり");
  expect(a.target).not.toBeNull();
  expect(a.targetBorder).toBe(2);
  expect(Math.abs(a.target!.bottom - a.bars[1].top)).toBeLessThan(2);
  expect(Math.abs(a.target!.left - a.chart.left)).toBeLessThan(2);
  expect(Math.abs(a.target!.right - a.chart.right)).toBeLessThan(2);
  // 目標の字は右の余白（最後の列より右）に収まり、棒の値と重ならない。
  const label = await canvas.locator(".chart-target").evaluate((el) => {
    const range = el.ownerDocument.createRange();
    range.selectNodeContents(el);
    const s = el.closest("section")!.getBoundingClientRect();
    const k = s.height / 720;
    const r = range.getBoundingClientRect();
    return { left: (r.left - s.left) / k, right: (r.right - s.left) / k };
  });
  expect(label.left).toBeGreaterThanOrEqual(a.cols[2].right - 1);
  expect(label.right).toBeLessThanOrEqual(a.chart.right + 1);
  // 線の高さに掛かる値（5.5 の列）は、線より手前に描かれて読める。
  expect(a.onLine.filter((v) => v !== null).length).toBeGreaterThan(0);
  for (const v of a.onLine) if (v !== null) expect(v).toBe(true);
  // 目標の無い縦棒は右の余白を取らず、棒の高さも従来のまま。
  const b = await open(1, "目標なし");
  expect(b.target).toBeNull();
  expect(b.padRight).toBe(0);
  expect(Math.abs(b.bars[1].bottom - b.bars[1].top - (a.bars[1].bottom - a.bars[1].top))).toBeLessThan(2);
  // 棒が 2 本なら、目標の線があっても列を寄せて 2 本を中央に置き（目標は列に数えない）、線は寄せた列の左端から引く
  // （中央に寄せた 2 本から離れた左端まで線を伸ばさない）。
  const c = await open(2, "2 本と目標");
  expect(c.cols).toHaveLength(2);
  expect(c.cols[1].right - c.cols[0].left).toBeLessThan(760);
  expect(Math.abs((c.cols[0].left + c.cols[1].right) / 2 - 640)).toBeLessThan(4);
  expect(Math.abs(c.target!.left - c.cols[0].left)).toBeLessThan(2);
  expect(Math.abs(c.target!.bottom - c.bars[0].top)).toBeLessThan(2);
  // 本文の最後に置いた 2 本と目標（大きさを中身から決めない囲み）も、潰れずに同じ幅・同じ位置に描く。
  const d = await open(3, "2 本で本文の最後");
  expect(d.cols[1].right - d.cols[0].left).toBeGreaterThan(700);
  expect(Math.abs((d.cols[0].left + d.cols[1].right) / 2 - 640)).toBeLessThan(4);
  expect(Math.abs(d.target!.left - d.cols[0].left)).toBeLessThan(2);
  expect(Math.abs(d.target!.right - d.chart.right)).toBeLessThan(2);
  expect(Math.abs(d.target!.bottom - d.bars[0].top)).toBeLessThan(2);
  // 目標を超えた棒（6.0・5.5）では、線は棒の奥にあって棒が手前に見える（pptx で棒が線の上に重なるのと揃える）。
  const e = await open(4, "目標を超える");
  expect(e.onBar).toEqual([null, true, true]);
  // どの棒も目標に届かなくても、線と字はグラフの中に収まり、前のリード文に重ならない（線の上に値 1 つ分を取る）。
  const g = await open(5, "目標が最も高い");
  expect(g.target!.top).toBeGreaterThanOrEqual(g.chart.top - 1);
  expect(g.target!.top).toBeGreaterThanOrEqual(g.prev!.bottom);
  // 線は 69% の棒（5.5）の上端より、その棒の高さの 31/69 だけ上（100% の高さ）にある。
  expect(Math.abs(g.bars[2].top - g.target!.bottom - (g.bars[2].bottom - g.bars[2].top) * (31 / 69))).toBeLessThan(3);
  // カードの中では、線を横切る値をカードの地の色で抜く（スライドの地の白い四角を出さない）。
  const f = await open(6, "カードの中");
  expect(f.ground).not.toBe("rgba(0, 0, 0, 0)");
  expect(f.valueGround).toBe(f.ground);
  expect(Math.abs(f.target!.bottom - f.bars[1].top)).toBeLessThan(2);
  // 見出し帯で始まる段（淡い地の箱）の中も、箱の地の色で抜く。
  const h = await open(7, "見出し帯の段");
  expect(h.ground).not.toBe("rgba(0, 0, 0, 0)");
  expect(h.valueGround).toBe(h.ground);
  // 棒が 1 本でも、線は寄せた列の幅に引き、字は列のすぐ右に置く（2 本の幅のまま左右に伸ばさない）。
  const k = await open(8, "1 本と目標");
  expect(Math.abs((k.cols[0].left + k.cols[0].right) / 2 - 640)).toBeLessThan(4);
  expect(Math.abs(k.target!.left - k.cols[0].left)).toBeLessThan(2);
  expect(k.chart.right - k.cols[0].right).toBeLessThan(110);
  expect(Math.abs(k.target!.bottom - k.bars[0].top)).toBeLessThan(2);

  // pptx: 目標の字は編集できる文字のまま 1 度だけ入り、線はグラフの幅の細い図形になる。
  await filmstrip.nth(0).click();
  await expect(canvas.locator("h2")).toHaveText("目標あり", { timeout: 20_000 });
  const xml = (await exportSlideXmls(page))[0];
  expect(xml.split("<a:t>目標 6.0</a:t>").length - 1).toBe(1);
  const emu = (px: number) => Math.round((px / 96) * 914400);
  const thin = [...xml.matchAll(/<a:ext cx="(\d+)" cy="(\d+)"\/>/g)]
    .map((m) => ({ cx: Number(m[1]), cy: Number(m[2]) }))
    .filter((e) => Math.abs(e.cy - emu(2)) <= emu(0.5));
  expect(thin.some((e) => Math.abs(e.cx - emu(a.chart.right - a.chart.left)) <= emu(4))).toBe(true);
});

test("目標の線のある縦棒は、表で値を直す・割合を数値に合わせると棒と目標のうち最大を 100 に組み直し、折れ線に組み替えると線を外して棒だけの比にする", async ({
  page,
}) => {
  const cols: [string, number, boolean][] = [
    ["3.0", 50, true],
    ["6.0", 100, true],
    ["5.5", 92, false],
  ];
  await openDeck(page, "chart-target-edit", [`<section class="layout-content"><h2>目標の線</h2>${targetChart(cols, ["6.0", 100])}</section>`]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const figure = page.getByTestId("slide-figure");
  const bars = canvas.locator(".chart-bar");
  const target = canvas.locator(".chart-target");
  await expect(bars).toHaveCount(3, { timeout: 20_000 });
  const select = async (part: string) =>
    expect(async () => {
      await canvas.locator(part).first().click();
      await expect(figure).toBeEnabled({ timeout: 1_000 });
    }).toPass({ timeout: 15_000 });

  // 表で 6.0 を 4.0 に直す → 最大は目標の 6.0 のまま。棒は 50・67・92、目標は 100。
  await select(".chart-bar");
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  const sheet = page.getByTestId("slide-chart-data");
  await expect(sheet).toBeVisible();
  await sheet.getByTestId("slide-chart-data-value").nth(1).fill("4.0万");
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  for (const [i, h] of [50, 67, 92].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
  await expect(target).toHaveClass(/\bh-100\b/);

  // 表で 4.0 を 8.0 に直す → 最大は 8.0。棒は 38・100・69、目標は 75 に下がる。
  await select(".chart-bar");
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  await expect(sheet).toBeVisible();
  await sheet.getByTestId("slide-chart-data-value").nth(1).fill("8.0万");
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  for (const [i, h] of [38, 100, 69].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
  await expect(target).toHaveClass(/\bh-75\b/);

  // 目標の字をその場で書き換える（目標 6.0万 → 10万）→ 棒と目標を数値の比に合わせ直す。最大は目標の 10 で、棒は
  // 30・80・55、目標は 100。
  const label = canvas.locator(".chart-target");
  // 目標の要素はグラフの幅いっぱいだが、列が手前にあるので、掴めるのは右の余白にある字（線の上の字）。
  const editLabel = async (text: string) => {
    await expect(async () => {
      const box = (await label.boundingBox())!;
      await label.dblclick({ position: { x: box.width - 12, y: box.height / 2 } });
      await expect(label).toHaveAttribute("contenteditable", "true", { timeout: 1_000 });
    }).toPass({ timeout: 15_000 });
    await page.keyboard.press("ControlOrMeta+a");
    await page.keyboard.type(text);
    await canvas.locator("h2").first().click();
    await expect(label).toHaveText(text);
  };
  await editLabel("目標 10万");
  await expect(target).toHaveClass(/\bh-100\b/);
  for (const [i, h] of [30, 80, 55].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));

  // 表の見本も、反映したときと同じく目標を含めた尺度で描く（8.0 は 80%）。
  await select(".chart-bar");
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  await expect(sheet).toBeVisible();
  for (const [i, w] of [30, 80, 55].entries())
    await expect(sheet.getByTestId("slide-chart-data-bar").nth(i)).toHaveAttribute("style", new RegExp(`width: ${w}%`));
  await page.keyboard.press("Escape");
  await expect(sheet).toBeHidden();

  // 棒を 1 本だけ手で伸ばしてから「割合を数値に合わせる」→ 棒も目標も数値の比に戻る。
  await select(".chart-bar");
  await figure.click();
  await page.getByTestId("slide-figure-bar-up").click();
  await expect(bars.nth(0)).toHaveClass(/\bh-35\b/);
  await page.getByTestId("slide-figure-fit").click();
  await expect(bars.nth(0)).toHaveClass(/\bh-30\b/);
  await expect(target).toHaveClass(/\bh-100\b/);
  await page.keyboard.press("Escape");

  // 目標の字に数字が無い（目標 未定）と、棒の長さを決め直さない（棒だけ組み直すと、線が古い尺度のまま残る）。
  // 表は単位が揃わないときと同じ注意を出し、反映しても棒と線は今のまま。
  await editLabel("目標 未定");
  await select(".chart-bar");
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  await expect(sheet).toBeVisible();
  await sheet.getByTestId("slide-chart-data-value").nth(0).fill("9.0万");
  await expect(sheet.getByTestId("slide-chart-data-unfit")).toBeVisible();
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  await expect(canvas.locator(".chart-value").first()).toHaveText("9.0万");
  for (const [i, h] of [30, 80, 55].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
  await expect(target).toHaveClass(/\bh-100\b/);

  // 負の目標（▲・マイナス）と、位の字を挟む数（「1万2000万」を最後の「2000万」だけで読むと上の位を落とす）も値として
  // 読まない。表は同じ注意を出し、「棒を数値の比に合わせる」も押せず、棒と線は今のまま。
  for (const unreadable of ["目標 ▲6.0万", "目標 -12万", "目標 1万2000万"]) {
    await editLabel(unreadable);
    await select(".chart-bar");
    await figure.click();
    await page.getByTestId("slide-figure-data").click();
    await expect(sheet).toBeVisible();
    await expect(sheet.getByTestId("slide-chart-data-unfit")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(sheet).toBeHidden();
    await select(".chart-bar");
    await figure.click();
    await expect(page.getByTestId("slide-figure-fit")).toBeDisabled();
    await expect(page.getByTestId("slide-figure-fit-hint")).toBeVisible();
    await page.keyboard.press("Escape");
    for (const [i, h] of [30, 80, 55].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
    await expect(target).toHaveClass(/\bh-100\b/);
  }

  // 折れ線に組み替える → 目標の線は外れ、点は棒だけの比（9・8・5.5 → 100・89・61）。
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-line-chart").click();
  const dots = canvas.locator(".line-dot");
  await expect(dots).toHaveCount(3, { timeout: 10_000 });
  await expect(canvas.locator(".chart-target")).toHaveCount(0);
  for (const [i, h] of [100, 89, 61].entries()) await expect(dots.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
});

test("目標の線の字の値は通貨の記号ごと読み、「割合を数値に合わせる」で棒と目標を同じ尺度に組み直す", async ({ page }) => {
  const col = (value: string, h: number) =>
    `<div class="chart-col"><p class="chart-value">${value}<span class="unit">万</span></p><div class="chart-bar h-${h}"></div><p class="chart-label">${h}</p></div>`;
  await openDeck(page, "chart-target-yen", [
    `<section class="layout-content"><h2>通貨の目標</h2><div class="chart"><p class="chart-target h-50">目標 ¥8.0<span class="unit">万</span></p>${col("¥3.0", 50)}${col("¥6.0", 100)}${col("¥5.5", 92)}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const figure = page.getByTestId("slide-figure");
  const bars = canvas.locator(".chart-bar");
  await expect(bars).toHaveCount(3, { timeout: 20_000 });
  await expect(async () => {
    await bars.first().click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await page.getByTestId("slide-figure-fit").click();
  // ¥3.0・¥6.0・¥5.5 と目標 ¥8.0 → 38・75・69 と 100。
  for (const [i, h] of [38, 75, 69].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
  await expect(canvas.locator(".chart-target")).toHaveClass(/\bh-100\b/);
});

test("+ を付けた値（NPS）の縦棒も、目標の線と同じ尺度で組み直す（+ の無い 0 が混ざる縦棒は組み直さない）", async ({ page }) => {
  const col = (value: string, h: number) =>
    `<div class="chart-col"><p class="chart-value">${value}</p><div class="chart-bar h-${h}"></div><p class="chart-label">${h}</p></div>`;
  await openDeck(page, "chart-target-plus", [
    `<section class="layout-content"><h2>NPS の目標</h2><div class="chart"><p class="chart-target h-50">目標 +40</p>${col("+12", 50)}${col("＋28", 100)}${col("+35", 92)}</div></section>`,
    `<section class="layout-content"><h2>0 を含む</h2><div class="chart"><p class="chart-target h-50">目標 +40</p>${col("+12", 50)}${col("0", 100)}${col("+35", 92)}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const figure = page.getByTestId("slide-figure");
  const bars = canvas.locator(".chart-bar");
  await expect(bars).toHaveCount(3, { timeout: 20_000 });
  await expect(async () => {
    await bars.first().click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await page.getByTestId("slide-figure-fit").click();
  // +12・＋28・+35 と目標 +40 → 30・70・88 と 100（+ と全角の ＋ を同じ単位として比べる）。
  for (const [i, h] of [30, 70, 88].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
  await expect(canvas.locator(".chart-target")).toHaveClass(/\bh-100\b/);

  // + の付く値と付かない 0 が混ざる縦棒は単位が揃わないので、組み直さずに今の長さのままにする。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(bars.nth(1)).toHaveClass(/\bh-100\b/, { timeout: 20_000 });
  await expect(async () => {
    await bars.first().click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await expect(page.getByTestId("slide-figure-fit")).toBeDisabled();
  for (const [i, h] of [50, 100, 92].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
});

test("値がすべて % で最大が 50〜100% の棒は「棒を数値の比に合わせる」・表の値の直しで 100% を全長にし、最大が 50% 未満や符号付きの % は従来どおり最大を全長にする", async ({
  page,
}) => {
  const row = (label: string, value: string, w: number) =>
    `<div class="hbar"><p class="hbar-label">${label}</p><div class="hbar-fill w-${w}"></div><p class="hbar-value">${value}<span class="unit">%</span></p></div>`;
  const col = (value: string, h: number) =>
    `<div class="chart-col"><p class="chart-value">${value}<span class="unit">%</span></p><div class="chart-bar h-${h}"></div><p class="chart-label">${value}</p></div>`;
  await openDeck(page, "percent-scale", [
    `<section class="layout-content"><h2>満足の割合</h2><div class="hbars">${row("品質", "88", 100)}${row("価格", "45", 51)}${row("窓口", "61", 69)}</div></section>`,
    `<section class="layout-content"><h2>目標の割合</h2><div class="chart"><p class="chart-target h-100">目標 90<span class="unit">%</span></p>${col("62", 69)}${col("75", 83)}</div></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const figure = page.getByTestId("slide-figure");
  const fills = canvas.locator(".hbar-fill");
  await expect(fills).toHaveCount(3, { timeout: 20_000 });
  const select = async (part: string) =>
    expect(async () => {
      await canvas.locator(part).first().click();
      await expect(figure).toBeEnabled({ timeout: 1_000 });
    }).toPass({ timeout: 15_000 });

  // 88%・45%・61% → 最大の 88 を全長にせず、% の値のまま 88・45・61。
  await select(".hbar-fill");
  await figure.click();
  await page.getByTestId("slide-figure-fit").click();
  for (const [i, w] of [88, 45, 61].entries()) await expect(fills.nth(i)).toHaveClass(new RegExp(`\\bw-${w}\\b`));
  await page.keyboard.press("Escape");

  // 境目: 表で 49%・25%・10% に直す → 最大が 50% 未満なので、最大の 49 を全長にする（100・51・20）。表の見本も同じ長さ。
  await select(".hbar-fill");
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  const sheet = page.getByTestId("slide-chart-data");
  const previews = sheet.getByTestId("slide-chart-data-bar");
  await expect(sheet).toBeVisible();
  for (const [i, v] of ["49%", "25%", "10%"].entries()) await sheet.getByTestId("slide-chart-data-value").nth(i).fill(v);
  for (const [i, w] of [100, 51, 20].entries()) await expect(previews.nth(i)).toHaveAttribute("style", new RegExp(`width: ${w}%`));
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  for (const [i, w] of [100, 51, 20].entries()) await expect(fills.nth(i)).toHaveClass(new RegExp(`\\bw-${w}\\b`));

  // 最大を 50% にすると 100% を全長にする（50・25・10）。
  await select(".hbar-fill");
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  await expect(sheet).toBeVisible();
  await sheet.getByTestId("slide-chart-data-value").nth(0).fill("50%");
  for (const [i, w] of [50, 25, 10].entries()) await expect(previews.nth(i)).toHaveAttribute("style", new RegExp(`width: ${w}%`));
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  for (const [i, w] of [50, 25, 10].entries()) await expect(fills.nth(i)).toHaveClass(new RegExp(`\\bw-${w}\\b`));

  // 符号の付いた % （増減）は割合の目盛りにしない: +60%・+30% → 最大の 60 を全長にする。
  await select(".hbar-fill");
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  await expect(sheet).toBeVisible();
  for (const [i, v] of ["+60%", "+30%", "+15%"].entries()) await sheet.getByTestId("slide-chart-data-value").nth(i).fill(v);
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  for (const [i, w] of [100, 50, 25].entries()) await expect(fills.nth(i)).toHaveClass(new RegExp(`\\bw-${w}\\b`));

  // 目標の線のある縦棒: 62%・75% と目標 90% → 目標を全長にせず 62・75 と 90。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  const bars = canvas.locator(".chart-bar");
  await expect(bars).toHaveCount(2, { timeout: 20_000 });
  await select(".chart-bar");
  await figure.click();
  await page.getByTestId("slide-figure-fit").click();
  for (const [i, h] of [62, 75].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
  await expect(canvas.locator(".chart-target")).toHaveClass(/\bh-90\b/);
});

test("数値の無いカードの先頭の札は見出しとして下の文より大きく、文と離す（数値・見出しのあるカードや先頭でない札は小さいまま）", async ({ page }) => {
  await openDeck(page, "card-label-heading", [
    '<section class="layout-content"><h2>移行のリスク</h2><div class="cols">' +
      '<div class="card"><p class="stat-label">履歴の引き継ぎ</p><p>過去 5 年分の履歴を、移行後に検索できるかを試行で確かめる。</p></div>' +
      '<div class="card"><p class="stat-value">1,200<span class="unit">万件</span></p><p class="stat-label">引き継ぐ履歴</p></div>' +
      '<div class="card heading"><h3>利用の定着</h3><p class="stat-label">試行の 30 名</p><p>課題を全社展開の案内に反映する。</p></div>' +
      '<div class="card tail"><p>移行後の検索を試行で確かめる。</p><p class="stat-label">情報システム部</p></div>' +
      "</div></section>",
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".stat-value")).toBeVisible({ timeout: 20_000 });
  const style = (selector: string) =>
    canvas.locator(selector).evaluate((el) => {
      const c = getComputedStyle(el);
      return { size: parseFloat(c.fontSize), gap: parseFloat(c.marginBottom) };
    });
  const label = await style(".card:not(:has(.stat-value)):not(.heading, .tail) > .stat-label");
  const body = await style(".card:not(:has(.stat-value)):not(.heading, .tail) > p:not(.stat-label)");
  // 札は下の文より大きい見出しにし、文とは罫の下で 12px 空ける。
  expect(label.size).toBe(22);
  expect(label.size).toBeGreaterThan(body.size);
  expect(label.gap).toBe(12);
  // 数値のカードの札は、数値の上の小さな札のまま（15px）。
  expect((await style(".card:has(.stat-value) > .stat-label")).size).toBe(15);
  // h3 のあるカードの札・先頭でない札も 15px のまま（見出しが 2 つ並んだり、末尾の札が見出しになったりしない）。
  expect((await style(".card.heading > .stat-label")).size).toBe(15);
  expect((await style(".card.tail > .stat-label")).size).toBe(15);
});

test("数字の前の 1 字の接頭語（第・約など）は、閲覧の面で数字と同じ行に置き、保存する HTML は変えない", async ({ page }) => {
  // 実 LLM のデッキで「〜が第｜4四半期へ」と、接頭語だけが行末に残った段組の箱と締めの文。
  await openDeck(page, "number-prefix", [
    '<section class="layout-content"><h2>案件の期ずれと値引き増加が課題</h2><div class="cols"><div><h3>受注時期のずれ</h3><p>関西・九州の大口案件3件、合計2.4億円が第4四半期へ移行しました。</p></div><div><h3>値引きの増加</h3><p>粗利率は約1.3ポイント低下し、31.2%となりました。</p></div></div></section>',
    '<section class="layout-center"><p class="statement">値引き承認を1月から見直し、第4四半期の売上計画52億円を追う。</p></section>',
    // flex の項目の直下の文字（目次）と、SVG の中の文字。
    '<section class="layout-content"><h2>目次</h2><ol class="agenda"><li><span class="agenda-num">01</span>第4四半期の振り返り</li><li><span class="agenda-num">02</span>来期の計画</li></ol></section>',
    '<section class="layout-content"><h2>図</h2><svg width="400" height="100" viewBox="0 0 400 100"><text x="0" y="20">第1四半期</text><rect x="0" y="40" width="100" height="20"></rect></svg><p>図の後の文</p></section>',
    // 期間の語と数字、括弧で囲んだ番号の並び。日付の「年」・熟語の「前年」は期間の語として包まない。
    '<section class="layout-content"><h2>費用</h2><p>移行後の運用費は年800万円下がり、点検は週2回に減ります。対策(1)(2)の予算を2026年4月に申請し、前年700万円の枠を使います。保守は月額120万円で、3か月2回の点検と(3)の手順は変えません。</p></section>',
    // 年月日の日付（狭い段組の箱）。年だけ・月だけは包まない。接頭語の付いた日付は接頭語ごと包む。
    '<section class="layout-content"><h2>日程</h2><div class="cols"><div><h3>開始</h3><p>新しい手順は2026年10月15日の受付分から使います。</p></div><div><h3>訪問</h3><p>主な取引先には2027年2月末までに訪問し、回答の締切は3月31日とします。</p></div><div><h3>工事</h3><p>工事は11月20日から12月5日まで、2027年の春に検収します。</p></div><div><h3>期限</h3><p>見直しは4月に行い、毎年6月30日に結果を共有します。</p></div></div></section>',
    // 列の多い表の狭いセルの日付。
    '<section class="layout-content"><h2>日程表</h2><table><thead><tr><th>工程</th><th>A</th><th>B</th><th>C</th><th>D</th><th>E</th><th>F</th><th>G</th></tr></thead><tbody><tr><td>開始</td><td>2026年10月15日</td><td>2026年11月20日</td><td>2027年1月末</td><td>2月</td><td>3月</td><td>4月</td><td>5月</td></tr></tbody></table></section>',
  ]);
  const id = new URL(page.url()).pathname.split("/").pop();
  const thumb = (n: number) =>
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  /// 接頭語と、続く数字の 1 字目の行の上端（スライドの px）。
  const lines = (n: number) =>
    thumb(n)
      .locator("section")
      .first()
      .evaluate((root) => {
        const k = root.getBoundingClientRect().width / 1280;
        const top = (node: Text, i: number) => {
          const range = document.createRange();
          range.setStart(node, i);
          range.setEnd(node, i + 1);
          return Math.round(range.getClientRects()[0].top / k);
        };
        const out: { text: string; prefix: number; digit: number; nobr: boolean }[] = [];
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
        for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
          for (const m of node.data.matchAll(/[第約](?=[0-9])/g)) {
            const i = m.index ?? 0;
            out.push({
              text: node.data.slice(i, i + 4),
              prefix: top(node, i),
              digit: top(node, i + 1),
              nobr: Boolean(node.parentElement?.classList.contains("slide-nobr")),
            });
          }
        }
        return out;
      });
  // 前提: span の無い編集キャンバスでは、同じ段組の箱の文が「第｜4」で割れる幅がある（閲覧の面で揃うのが包んだ効果だと分かる）。
  // どこで折れるかは書体と行の長さをそろえる組み方で変わるので、今の幅に頼らず、箱を狭めて割れる幅を探す。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("案件の期ずれと値引き増加が課題", { timeout: 20_000 });
  const splitWidth = await canvas
    .locator(".cols p")
    .first()
    .evaluate((p: HTMLElement) => {
      const node = p.firstChild as Text;
      const i = node.data.indexOf("第4");
      const top = (k: number) => {
        const range = document.createRange();
        range.setStart(node, k);
        range.setEnd(node, k + 1);
        return range.getClientRects()[0].top;
      };
      let found = 0;
      for (let w = p.offsetWidth; w > 40 && !found; w -= 2) {
        p.style.width = `${w}px`;
        if (top(i + 1) > top(i)) found = w;
      }
      p.style.width = "";
      return found;
    });
  expect(splitWidth).toBeGreaterThan(0);
  for (const n of [0, 1, 2]) {
    await expect(thumb(n).locator("section").first()).toBeVisible({ timeout: 20_000 });
    const found = await lines(n);
    expect(found.length).toBeGreaterThan(0);
    for (const f of found) {
      expect(f.nobr, f.text).toBe(true);
      expect(f.digit, f.text).toBe(f.prefix);
    }
  }
  // 閲覧の面の同じ箱を、キャンバスで割れた幅にしても「第4」は同じ行に残る。
  await thumb(0)
    .locator(".cols p")
    .first()
    .evaluate((p: HTMLElement, w) => {
      p.style.width = `${w}px`;
    }, splitWidth);
  const narrowed = await lines(0);
  expect(narrowed.length).toBeGreaterThan(0);
  for (const f of narrowed) expect(f.digit, f.text).toBe(f.prefix);
  // 熟語の後ろの字（合計の「計」）は接頭語とみなさず包まない（包むと「合｜計2.4億円」と熟語の途中で割れうる）。熟語ごと
  // 指標の名前として塊にする。
  await expect(thumb(0).locator(".slide-nobr", { hasText: "計2.4" })).toHaveCount(0);
  await expect(thumb(0).locator(".slide-date", { hasText: "計2.4" })).toHaveText(["合計2.4億円"]);
  // 期間の語（年・週）と数字、括弧で囲んだ番号の並びも包む。日付は期間の語ではなく日付として丸ごと包む。
  await expect(thumb(4).locator("section").first()).toBeVisible({ timeout: 20_000 });
  // 熟語の「前年700」は期間の語として包まず、熟語ごと指標の名前として塊にする（「前｜年700」とは割らない）。「3か月2」・
  // 1 つだけの「(3)」は包まない。
  await expect(thumb(4).locator(".slide-nobr")).toHaveText(["年800", "週2", "(1)(2)", "月額120"]);
  await expect(thumb(4).locator(".slide-date")).toHaveText(["2026年4月", "前年700万円"]);
  for (const text of ["年800", "週2", "(1)(2)"]) {
    const nowrap = await thumb(4)
      .locator(".slide-nobr", { hasText: text })
      .evaluate((el) => getComputedStyle(el).whiteSpace);
    expect(nowrap, text).toBe("nowrap");
  }
  // 年月日の日付は、年・月・日のあいだで行を分けない（Chrome の文節の区切りは「2026年10月｜15日」「2027年｜2月末」
  // 「3月｜31日」と分けた）。年だけ（2027年）・月だけ（4月）は包まない。
  await expect(thumb(5).locator("section").first()).toBeVisible({ timeout: 20_000 });
  const dates = ["2026年10月15日", "2027年2月末", "3月31日", "11月20日", "12月5日", "毎年6月30日"];
  await expect(thumb(5).locator(".slide-date")).toHaveText(dates);
  await expect(thumb(5).locator(".slide-nobr")).toHaveCount(0);
  for (const text of dates) {
    const style = await thumb(5)
      .locator(".slide-date", { hasText: text })
      .evaluate((el) => {
        const s = getComputedStyle(el);
        return `${s.wordBreak} ${s.whiteSpace}`;
      });
    expect(style, text).toBe("keep-all normal");
  }
  // 狭い表のセルでは、日付は nowrap にしないので折れてセルに収まる（隣のセルに重ならない）。
  await expect(thumb(6).locator("section").first()).toBeVisible({ timeout: 20_000 });
  await expect(thumb(6).locator("td .slide-date")).toHaveText(["2026年10月15日", "2026年11月20日", "2027年1月末"]);
  const spill = await thumb(6)
    .locator("td:has(.slide-date)")
    .evaluateAll((cells) =>
      cells.map((td) => {
        const pad = parseFloat(getComputedStyle(td).paddingRight);
        const right = td.getBoundingClientRect().right - pad;
        const span = td.querySelector(".slide-date")!;
        return Math.max(...[...span.getClientRects()].map((r) => r.right)) - right;
      }),
    );
  for (const over of spill) expect(over).toBeLessThanOrEqual(1);
  // 目次の項目（flex）の直下の文字は 1 つの項目のまま（「第4」と続きの文字のあいだに項目の gap が入らない）。
  const widest = await thumb(2)
    .locator(".agenda > li")
    .first()
    .evaluate((li) => {
      const k = li.closest("section")!.getBoundingClientRect().width / 1280;
      const rects: DOMRect[] = [];
      const walker = document.createTreeWalker(li, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
        if (node.parentElement?.closest(".agenda-num")) continue;
        for (let i = 0; i < node.length; i++) {
          const range = document.createRange();
          range.setStart(node, i);
          range.setEnd(node, i + 1);
          rects.push(range.getClientRects()[0]);
        }
      }
      let gap = 0;
      for (let i = 1; i < rects.length; i++) {
        if (Math.abs(rects[i].top - rects[i - 1].top) < 1) gap = Math.max(gap, (rects[i].left - rects[i - 1].right) / k);
      }
      return { gap, chars: rects.length };
    });
  expect(widest.chars).toBe("第4四半期の振り返り".length);
  expect(widest.gap).toBeLessThan(8);
  // SVG の中の文字は包まず、図は崩れない（文字も図形も SVG の中に残る）。
  const svg = thumb(3).locator("section svg");
  await expect(svg.locator("text")).toHaveText("第1四半期");
  await expect(svg.locator("rect")).toHaveCount(1);
  await expect(thumb(3).locator("section > p")).toHaveText("図の後の文");
  await expect(thumb(3).locator(".slide-nobr")).toHaveCount(0);
  // 保存した HTML と編集キャンバスには span を入れない（表示用）。
  const stored = await page.evaluate(async (id) => {
    const res = await fetch(`/api/files/${id}/text`);
    return JSON.stringify(await res.json());
  }, id);
  expect(stored).toContain("第4四半期");
  expect(stored).not.toContain("slide-nobr");
  await expect(canvas.locator(".slide-nobr")).toHaveCount(0);
});

test("日付だけの欄（年表の時期・狭い表のセル）は、収まらないとき年・月の後ろで折り、数字の途中や「月」1 字で行を分けない（文の中の日付は分けない）", async ({ page }) => {
  // 色面の狭い年表で、時期が「2025年1｜0月」「2025年4｜月」と折れていた。
  const ms = (date: string, title: string, cls = "") =>
    `<div class="milestone${cls ? ` ${cls}` : ""}"><p class="milestone-date">${date}</p><h3>${title}</h3><p>説明</p></div>`;
  // 済んだ節目・いまの節目・予定の混ざる年表。
  const dated = `${ms("2025年4月", "試行", "dim")}${ms("2025年10月", "展開", "dim")}${ms("2026年4月", "定着")}${ms("2027年1月末", "完了", "plan")}`;
  await openDeck(page, "date-alone", [
    `<section class="layout-split"><div class="panel"><h2>導入の流れ</h2><div class="timeline">${ms("2025年4月", "試行")}${ms("2025年10月", "展開")}${ms("2026年4月", "定着")}${ms("2027年1月末", "完了")}</div></div><div><ul><li>試行で効果を測る</li></ul></div></section>`,
    `<section class="layout-split"><div class="panel"><h2>導入の流れ</h2><div class="timeline">${ms("2025年4月", "試行")}${ms("2025年10月", "展開")}${ms("2026年4月", "定着")}</div></div><div><ul><li>試行で効果を測る</li></ul></div></section>`,
    '<section class="layout-content"><h2>日程表</h2><table><thead><tr><th>工程</th><th>A</th><th>B</th><th>C</th><th>D</th><th>E</th><th>F</th><th>G</th></tr></thead><tbody><tr><td>開始</td><td>2026年10月15日</td><td>2026年11月20日</td><td>2027年1月末</td><td>2月</td><td>3月</td><td>4月</td><td>5月</td></tr></tbody></table></section>',
    '<section class="layout-content"><h2>日程</h2><div class="cols"><div><h3>開始</h3><p>新しい手順は2026年10月15日の受付分から使います。</p></div><div><h3>訪問</h3><p>主な取引先には2027年2月末までに訪問します。</p></div><div><h3>工事</h3><p>工事は11月20日から始めます。</p></div><div><h3>期限</h3><p>見直しは毎年6月30日に共有します。</p></div></div></section>',
    `<section class="layout-split"><div class="panel"><h2>導入の流れ</h2><div class="timeline">${ms("12月", "準備")}${ms("2025年10月", "展開")}<div class="milestone"><p class="milestone-date">2026年4月</p><h3>定着</h3><p>全拠点で新しい手順に切り替えて定着を確かめる</p></div>${ms("2027年1月末", "完了")}</div></div><div><ul><li>試行で効果を測る</li></ul></div></section>`,
    `<section class="layout-center"><h2>沿革</h2><figure><div class="timeline">${ms("2025年4月", "試行")}${ms("2025年10月", "展開")}${ms("2026年4月", "定着")}${ms("2027年1月末", "完了")}</div><figcaption>出典: 社史</figcaption></figure></section>`,
    `<section class="layout-split"><div class="panel"><h2>導入の流れ</h2><div class="timeline">${dated}</div></div><div><ul><li>試行で効果を測る</li></ul></div></section>`,
    `<section class="layout-center"><h2>沿革</h2><div class="timeline">${dated}</div></section>`,
  ]);
  const thumb = (n: number) =>
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  /// 日付の塊ごとに、行の始まる字の位置（1 字目を除く）と字。
  const breaks = (n: number, sel: string) =>
    thumb(n)
      .locator(sel)
      .evaluateAll((spans) =>
        spans.map((span) => {
          const chars: { ch: string; top: number }[] = [];
          const walker = document.createTreeWalker(span, NodeFilter.SHOW_TEXT);
          for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
            for (let i = 0; i < node.data.length; i++) {
              const range = document.createRange();
              range.setStart(node, i);
              range.setEnd(node, i + 1);
              chars.push({ ch: node.data[i], top: range.getClientRects()[0].top });
            }
          }
          const text = chars.map((c) => c.ch).join("");
          const at = chars.flatMap((c, i) => (i > 0 && c.top > chars[i - 1].top + 1 ? [i] : []));
          return { text, at };
        }),
      );
  /// 行の始まりが、数字に続く年・月の後ろで、かつ数字の前に限られること（「1｜0月」「4｜月」「月｜末」で分けない）。
  const atDateJoint = (text: string, i: number) => /[0-9][年月]$/.test(text.slice(0, i)) && /^[0-9]/.test(text.slice(i));

  // 年表の時期: 色面に 4 つ・3 つの節目を並べると列が狭く、時期が 1 行に収まらない。どれも年の後ろ（または月と日のあいだ）で
  // 折れる。4 つでは字を下げて「2025年」を 1 行に収め、3 つ（22px のまま）では「2025年1｜0月」と折れていた所を年の後ろで折る。
  const sizes: number[] = [];
  for (const [n, dates] of [
    [0, ["2025年4月", "2025年10月", "2026年4月", "2027年1月末"]],
    [1, ["2025年4月", "2025年10月", "2026年4月"]],
  ] as const) {
    await expect(thumb(n).locator(".milestone-date .slide-date")).toHaveText([...dates], { timeout: 20_000 });
    const milestones = await breaks(n, ".milestone-date .slide-date");
    // 前提: どれも 1 行に収まらない（折れ方を確かめている）。
    for (const m of milestones) expect(m.at.length, m.text).toBeGreaterThan(0);
    for (const m of milestones) for (const i of m.at) expect(atDateJoint(m.text, i), `${m.text} @${i}`).toBe(true);
    sizes.push(await thumb(n).locator(".milestone-date").first().evaluate((el) => parseFloat(getComputedStyle(el).fontSize)));
  }
  // 4 つでは字を下げるが、小さくしすぎない。3 つは既定の 22px のまま。
  expect(sizes[0]).toBeGreaterThanOrEqual(16);
  expect(sizes[0]).toBeLessThan(22);
  expect(sizes[1]).toBe(22);
  // 字を下げても、節目どうしの段（時期の下端・見出しの上端）はそろったまま（時期の行数や説明の長さが節目ごとに違っても）。
  const rows = await thumb(4)
    .locator(".milestone")
    .evaluateAll((els) =>
      els.map((m) => ({
        lines: Math.round(m.querySelector(".milestone-date")!.getBoundingClientRect().height),
        date: m.querySelector(".milestone-date")!.getBoundingClientRect().bottom,
        title: m.querySelector("h3")!.getBoundingClientRect().top,
      })),
    );
  expect(rows).toHaveLength(4);
  // 前提: 1 行の時期（12月）と 2 行の時期が混ざる。
  expect(new Set(rows.map((r) => r.lines)).size).toBeGreaterThan(1);
  for (const r of rows) {
    expect(Math.abs(r.date - rows[0].date)).toBeLessThanOrEqual(1);
    expect(Math.abs(r.title - rows[0].title)).toBeLessThanOrEqual(1);
  }
  // 中央寄せのスライドで図に包んだ年表も、本文の幅いっぱいに並べ、時期の字を下げない（包みが注記の幅に縮まない）。
  const wrapped = await thumb(5)
    .locator(".timeline")
    .evaluate((tl) => ({
      width: tl.getBoundingClientRect().width / (tl.closest("section")!.getBoundingClientRect().width / 1280),
      date: parseFloat(getComputedStyle(tl.querySelector(".milestone-date")!).fontSize),
    }));
  expect(wrapped.width).toBeGreaterThan(900);
  expect(wrapped.date).toBe(22);
  // 時期の字を大きな字（太字 18.66px）より下げた色面の年表では、済んだ節目・予定の時期も色面との差 4.5 以上の色にする。
  // 字を下げない広い年表では、大きな字向けの淡い色のまま。
  const lum = (rgb: string) => {
    const [r, g, b] = rgb.match(/\d+/g)!.slice(0, 3).map((n) => {
      const v = Number(n) / 255;
      return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (a: string, b: string) => {
    const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
    return (x + 0.05) / (y + 0.05);
  };
  const dimDates = (n: number) =>
    thumb(n)
      .locator(".timeline")
      .evaluate((tl) => {
        const probe = tl.appendChild(document.createElement("span"));
        probe.style.color = "var(--slide-dim-value)";
        const soft = getComputedStyle(probe).color;
        probe.remove();
        const panel = tl.closest(".panel");
        return {
          soft,
          ground: panel ? getComputedStyle(panel).backgroundColor : "",
          dates: [...tl.querySelectorAll(".milestone:is(.dim, .plan) > .milestone-date")].map((d) => ({
            size: parseFloat(getComputedStyle(d).fontSize),
            color: getComputedStyle(d).color,
          })),
        };
      });
  const narrow = await dimDates(6);
  expect(narrow.dates).toHaveLength(3);
  expect(narrow.ground).toMatch(/^rgb\(/);
  for (const d of narrow.dates) {
    expect(d.size).toBeLessThan(18.66);
    expect(contrast(d.color, narrow.ground)).toBeGreaterThanOrEqual(4.5);
  }
  const wide = await dimDates(7);
  for (const d of wide.dates) {
    expect(d.size).toBe(22);
    expect(d.color).toBe(wide.soft);
  }
  // 表の狭いセルの日付も同じ。セルからははみ出さない。
  await expect(thumb(2).locator("td .slide-date")).toHaveText(["2026年10月15日", "2026年11月20日", "2027年1月末"]);
  const cells = await breaks(2, "td .slide-date");
  expect(cells.some((m) => m.at.length > 0)).toBe(true);
  for (const m of cells) for (const i of m.at) expect(atDateJoint(m.text, i), `${m.text} @${i}`).toBe(true);
  const spill = await thumb(2)
    .locator("td:has(.slide-date)")
    .evaluateAll((tds) =>
      tds.map((td) => {
        const right = td.getBoundingClientRect().right - parseFloat(getComputedStyle(td).paddingRight);
        return Math.max(...[...td.querySelector(".slide-date")!.getClientRects()].map((r) => r.right)) - right;
      }),
    );
  for (const over of spill) expect(over).toBeLessThanOrEqual(1);
  // 文の中の日付には折れる所を足さない（行末で「2026年｜10月」と分けず、日付ごと次の行へ送る）。
  await expect(thumb(3).locator(".slide-date")).toHaveText(["2026年10月15日", "2027年2月末", "11月20日", "毎年6月30日"]);
  await expect(thumb(3).locator(".slide-date wbr")).toHaveCount(0);
  for (const m of await breaks(3, ".slide-date")) expect(m.at, m.text).toEqual([]);
});

test("かな 1 字と句読点（「2回にし、」の「し、」）では、閲覧の面で行を始めない（保存する HTML は変えない）", async ({ page }) => {
  // 実 LLM のデッキで「面接を3回から2回に｜し、面接から…」と、行が「し、」で始まったカード。
  await openDeck(page, "kana-punct", [
    '<section class="layout-content"><h2>打ち手</h2><div class="cols"><div class="card"><h3>選考</h3><p>面接を4回から3回にし、面接から20日以内に内定を出します。</p></div><div class="card"><h3>費用</h3><p>外注の費用を半分にし、期間も短くします。</p></div><div class="card"><h3>順序</h3><p>第1に、外注の範囲を絞ります。</p></div><div class="card"><h3>体制</h3>担当を増やし、連絡を支えます。</div></div></section>',
  ]);
  const id = new URL(page.url()).pathname.split("/").pop();
  const thumb = page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').first();
  await expect(thumb.locator("section").first()).toBeVisible({ timeout: 20_000 });
  // 前の 1 字・かな・句読点が 1 つの塊（文の終わりの「す。」も同じ）。数字の接頭語の span とはクラスを分ける。
  await expect(thumb.locator(".card p").first().locator(".slide-kana")).toHaveText(["にし、", "ます。"]);
  // 接頭語の塊の後ろのかな 1 字と句読点は、その塊に含める（「第1｜に、」と分けない）。
  await expect(thumb.locator(".card p").nth(2).locator(".slide-nobr")).toHaveText(["第1に、"]);
  await expect(thumb.locator(".slide-nobr")).toHaveCount(1);
  // 箱の直下で見出しと並ぶ文字は包まない（span が箱の最後の子になり、見出しの下の余白が変わる）。
  await expect(thumb.locator(".card").nth(3).locator("span")).toHaveCount(0);
  // 箱の幅を 100〜400px で 2px ずつ変え、行がかな 1 字と句読点で始まった回数を数える。span を外した写し（包まないときの
  // 折り返し）ではそうなる幅があり（前提）、包んだ文ではどの幅でもならない。
  const starts = await thumb.locator(".card p").evaluateAll((ps: HTMLElement[]) => {
    const count = (el: HTMLElement) => {
      const chars: { ch: string; top: number }[] = [];
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
        for (let k = 0; k < node.length; k++) {
          const range = document.createRange();
          range.setStart(node, k);
          range.setEnd(node, k + 1);
          chars.push({ ch: node.data[k], top: range.getClientRects()[0].top });
        }
      }
      let n = 0;
      for (let k = 1; k + 1 < chars.length; k++) {
        const head = chars[k].top - chars[k - 1].top > 1;
        if (head && /\p{Script=Hiragana}/u.test(chars[k].ch) && /[、。]/.test(chars[k + 1].ch)) n++;
      }
      return n;
    };
    let wrapped = 0;
    let unwrapped = 0;
    for (const p of ps) {
      const plain = p.cloneNode(true) as HTMLElement;
      for (const span of plain.querySelectorAll(".slide-kana")) span.replaceWith(...span.childNodes);
      plain.normalize();
      p.after(plain);
      for (let w = 100; w <= 400; w += 2) {
        p.style.width = plain.style.width = `${w}px`;
        wrapped += count(p);
        unwrapped += count(plain);
      }
      plain.remove();
      p.style.width = "";
    }
    return { wrapped, unwrapped };
  });
  expect(starts.unwrapped).toBeGreaterThan(0);
  expect(starts.wrapped).toBe(0);
  // 保存した HTML と編集キャンバスには span を入れない（表示用）。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("打ち手", { timeout: 20_000 });
  await expect(canvas.locator(".slide-kana")).toHaveCount(0);
  const stored = await page.evaluate(async (id) => {
    const res = await fetch(`/api/files/${id}/text`);
    return JSON.stringify(await res.json());
  }, id);
  expect(stored).toContain("3回にし、");
  expect(stored).not.toContain("slide-kana");
});

test("複合の助詞（として・に向けた）と中黒でつないだ語（関東・関西）は、閲覧の面で途中で行を分けない（長い並び・表のセルは包まず、保存する HTML は変えない）", async ({ page }) => {
  // 実 LLM のデッキで「…考慮せず、関連と｜して捉えます。」「中部センターを閉じ、関東・｜関西の…」「配属に｜向けた不安や…」と
  // 分かれた文。
  const texts = [
    "対象者の条件差は考慮せず、関連として捉えます。",
    "中部センターを閉じ、関東・関西の2拠点体制へ移行する。",
    "配属前に面談を追加し、配属に向けた不安や疑問を確認します。",
    "品質に対して責任を持ち、実績に基づく判断で、全国にわたり広げる。",
    // 14 字の中黒の並び（狭い箱でも、並び全体を 1 つの塊にせず、はみ出さない）。
    "営業企画・開発推進・製造管理の連携を強める。",
  ];
  await openDeck(page, "compound-particle", [
    `<section class="layout-content"><h2>打ち手</h2><div class="cols">${texts.map((t, i) => `<div class="card"><h3>案${i + 1}</h3><p>${t}</p></div>`).join("")}</div><p>北海道・東北・関東・中部の4地域と、システムエンジニアリング・データサイエンスの2職種。</p><p>営業企画部・開発推進部・製造管理部と、売上・利益率85%。</p><p class="sur">営業企画部門・開発推進部門・魚𩸽に、伝える。</p><p class="tail">品質については、関東・関西に、配属に向ける。営業企画部・開発推進部・製造管理部に、伝える。</p><table><tr><th>地域</th><th>扱い</th></tr><tr><td>関東・関西</td><td>関連として</td></tr></table></section>`,
  ]);
  const id = new URL(page.url()).pathname.split("/").pop();
  const thumb = page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').first();
  await expect(thumb.locator("section").first()).toBeVisible({ timeout: 20_000 });
  // 助詞は nowrap の塊（かな 1 字と句読点と同じクラス）。8 字までの中黒の並びは全体を、それより長い並びは語と後ろの中黒
  // （営業企画・）をそれぞれ nowrap の塊にする（行は中黒の後ろでだけ分かれる）。文字は保存した文と同じ。
  const card = (i: number) => thumb.locator(".card p").nth(i);
  await expect(card(0).locator(".slide-kana")).toHaveText(["せず、", "として", "ます。"]);
  await expect(card(1).locator(".slide-nobr")).toHaveText(["関東・関西"]);
  await expect(card(2).locator(".slide-kana", { hasText: "に向けた" })).toHaveCount(1);
  await expect(card(3).locator(".slide-kana")).toContainText(["に対して", "に基づく", "にわたり"]);
  for (const [i, t] of texts.entries()) await expect(card(i)).toHaveText(t);
  // 4 語の並び・14 字を超える並び・表のセルの中の並び・後ろに数の続く並び（売上・利益率85%）は包まない。助詞は短いので
  // セルでも包む。指標の名前と数（利益率85%）は従来どおり 1 つの塊のまま。
  await expect(thumb.locator("section > p:not(.tail) .slide-nobr")).toHaveCount(0);
  await expect(thumb.locator("section > p .slide-date")).toHaveText(["利益率85%"]);
  // 塊の後ろのかな 1 字と句読点も塊に含める（「について｜は、」「関西｜に、」と、かなと句読点だけが残らない）。
  await expect(thumb.locator("p.tail .slide-nobr")).toHaveText(["関東・関西に、"]);
  // 包まない長い並びの後ろのかなと句読点は、並びの最後の字とともに塊にする（「に、」だけで行を始めない）。
  await expect(thumb.locator("p.tail .slide-kana")).toHaveText(["については、", "に向ける。", "部に、", "える。"]);
  await expect(card(4).locator(".slide-nobr")).toHaveText(["営業企画・", "開発推進・", "製造管理"]);
  // 並びの最後の字が 2 単位の字（𩸽）でも、後ろのかなと句読点の塊を字の途中で始めない（字が化けない）。
  await expect(thumb.locator("p.sur .slide-kana")).toHaveText(["𩸽に、", "える。"]);
  await expect(thumb.locator("p.sur")).toHaveText("営業企画部門・開発推進部門・魚𩸽に、伝える。");
  await expect(thumb.locator("td .slide-nobr")).toHaveCount(0);
  await expect(thumb.locator("td .slide-kana")).toHaveText(["として"]);
  // 箱の幅を 120〜400px で 2px ずつ変え、包んだ塊の途中で行が分かれた回数を数える。span を外した写し（包まないときの
  // 折り返し）では分かれる幅があり（前提）、包んだ文ではどの幅でも分かれない。
  const splits = await thumb.locator(".card p").evaluateAll((ps: HTMLElement[]) => {
    const kept = (el: HTMLElement) => {
      const inside = new Set<number>();
      const particles = new Set<number>();
      let at = 0;
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
        const span = node.parentElement;
        const run =
          (span?.classList.contains("slide-kana") && /^(と|に|を)/.test(node.data) && node.data.length > 2) ||
          (span?.classList.contains("slide-nobr") && node.data.includes("・"));
        // 中黒の塊は塊の中に加えて、どの中黒の前（営業企画｜・開発推進）でも分かれない（行を中黒で始めない）ことを見る。
        for (let k = 0; k < node.length; k++) if ((run && k > 0) || node.data[k] === "・") inside.add(at + k);
        if (span?.classList.contains("slide-kana")) for (let k = 1; k < node.length; k++) particles.add(at + k);
        at += node.length;
      }
      return { inside, particles };
    };
    const count = (el: HTMLElement, inside: Set<number>) => {
      const tops: number[] = [];
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
        for (let k = 0; k < node.length; k++) {
          const range = document.createRange();
          range.setStart(node, k);
          range.setEnd(node, k + 1);
          tops.push(range.getClientRects()[0].top);
        }
      }
      let n = 0;
      for (let k = 1; k < tops.length; k++) if (tops[k] - tops[k - 1] > 1 && inside.has(k)) n++;
      return n;
    };
    let wrapped = 0;
    let unwrapped = 0;
    let unwrappedParticles = 0;
    let overflow = 0;
    for (const p of ps) {
      const { inside, particles } = kept(p);
      const plain = p.cloneNode(true) as HTMLElement;
      for (const span of plain.querySelectorAll("span")) span.replaceWith(...span.childNodes);
      plain.normalize();
      p.after(plain);
      for (let w = 120; w <= 400; w += 2) {
        p.style.width = plain.style.width = `${w}px`;
        wrapped += count(p, inside);
        unwrapped += count(plain, inside);
        unwrappedParticles += count(plain, particles);
        if (p.scrollWidth > p.clientWidth + 1) overflow++;
      }
      plain.remove();
      p.style.width = "";
    }
    return { wrapped, unwrapped, unwrappedParticles, overflow };
  });
  expect(splits.unwrapped).toBeGreaterThan(0);
  // 包まなければ、助詞（かなと句読点の塊）の途中でも行が分かれる幅がある（中黒の前だけで前提を満たさない）。
  expect(splits.unwrappedParticles).toBeGreaterThan(0);
  expect(splits.wrapped).toBe(0);
  // 塊にしても、狭い箱（14 字の中黒の並びのカードも）から字がはみ出さない（並び全体を 1 つの nowrap にすると、120px の
  // 箱で 336px まではみ出した）。
  expect(splits.overflow).toBe(0);
  // 保存した HTML と編集キャンバスには span を入れない（表示用）。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("打ち手", { timeout: 20_000 });
  await expect(canvas.locator(".slide-kana, .slide-nobr")).toHaveCount(0);
  const stored = await page.evaluate(async (id) => {
    const res = await fetch(`/api/files/${id}/text`);
    return JSON.stringify(await res.json());
  }, id);
  expect(stored).toContain("関連として捉えます");
  expect(stored).not.toContain("slide-kana");
});

test("漢字の語（方法・方式・部門）は、閲覧の面で語の途中で行を分けない（数字・英字の隣の語は包まず、保存する HTML は変えない）", async ({ page }) => {
  // 実 LLM のデッキで「設置方｜法を」「移行方｜式と」「営業部｜門から」と、Chrome の文節の区切りが語の途中で行を分けた段組の文。
  await openDeck(page, "kanji-word", [
    '<section class="layout-content"><h2>推進体制</h2><div class="cols"><div><h3>現場</h3><p>展開前に代表設備で取付け可否と設置方法を確認し、個別対応の範囲を定めます。</p></div><div><h3>移行</h3><p>データ量が多く、移行や照合に時間を要する可能性があります。移行チームを中心に移行方式と確認方法を検討します。</p></div><div><h3>体制</h3><p>12月はテスト担当が不足する懸念がある。営業部門から4名を2カ月確保し、テストを進める。</p></div><div><h3>見込み</h3><p>営業部門の2026<b>年度</b>の計画と、<b>Web</b>移行の方針を示します。</p></div><div><h3>補足</h3><p>2026年度に、<b>Web</b>移行に、後始末に、伝える。</p></div></div></section>',
  ]);
  const id = new URL(page.url()).pathname.split("/").pop();
  const thumb = page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').first();
  await expect(thumb.locator("section").first()).toBeVisible({ timeout: 20_000 });
  // 2〜4 字の漢字の語を包む。文字は保存した文と同じ。
  await expect(thumb.locator(".cols p").first().locator(".slide-word")).toHaveText(["展開", "代表", "設備", "可否", "設置", "方法", "確認し、", "個別", "対応", "範囲"]);
  await expect(thumb.locator(".cols p").first()).toHaveText("展開前に代表設備で取付け可否と設置方法を確認し、個別対応の範囲を定めます。");
  // 数字・英字に続く語は、要素で分かれていても包まない（keep-all が「Web移行」「2026年度」を 1 つの語とみなし、収まらない
  // 幅で語の中で折れる）。前の語を包んだ後も、隣の字を同じ段落の字として見る。
  await expect(thumb.locator(".cols p").nth(3).locator(".slide-word")).toHaveText(["営業", "部門", "計画と、", "方針"]);
  // かな 1 字と句読点の塊が取る前の字が漢字の語の最後の字なら、語の頭から塊にする（「確｜認し、」「確｜保し、」「計｜画と、」と
  // 語を 2 つの文字に分けて、語の途中の区切りを残さない）。語は keep-all の span にし、nowrap は語の最後の字・かな・句読点
  // だけにする。数字・英字に続く語（2026年度・要素で分かれた Web移行）は広げない。
  const kanaWord = (i: number) => thumb.locator(".cols p").nth(i).locator(".slide-word:has(.slide-kana)");
  await expect(kanaWord(0)).toHaveText(["確認し、"]);
  await expect(kanaWord(0).locator(".slide-kana")).toHaveText(["認し、"]);
  await expect(kanaWord(2)).toHaveText(["確保し、"]);
  await expect(kanaWord(3)).toHaveText(["計画と、"]);
  await expect(kanaWord(4)).toHaveText(["後始末に、"]);
  await expect(thumb.locator(".cols p").nth(4).locator(".slide-kana")).toHaveText(["度に、", "行に、", "末に、", "える。"]);
  await expect(thumb.locator(".cols p").nth(4)).toHaveText("2026年度に、Web移行に、後始末に、伝える。");
  // 語の幅に足りない箱（3.5 字）では、語の中（keep-all の span の中）で折れて、はみ出さない（塊まるごとを nowrap にすると
  // 5 字分はみ出す）。
  const narrow = await thumb.locator(".cols p").nth(4).evaluate((p: HTMLElement) => {
    p.style.width = "3.5em";
    const over = p.scrollWidth - p.clientWidth;
    const word = p.querySelector(".slide-word:has(.slide-kana)");
    const tops = new Set([...(word?.getClientRects() ?? [])].map((r) => Math.round(r.top)));
    p.style.width = "";
    return { over, lines: tops.size };
  });
  expect(narrow).toEqual({ over: expect.any(Number), lines: 2 });
  expect(narrow.over).toBeLessThanOrEqual(1);
  // 箱の幅を 120〜400px で 2px ずつ変え、行が包んだ語の中で分かれないことを確かめる（語の途中で分けるのは新しい
  // Chrome の文節の区切りで、E2E の Chromium では包まない文でも起きないため、ここでは包んで悪くならないことを見る）。
  const splits = await thumb.locator(".cols p").evaluateAll((ps: HTMLElement[]) => {
    // 包んだ語の 2 字目からの文字の位置（段落の文字の通し番号）。かなと句読点の塊を中に持つ語（確認し、）は、中の
    // 塊の字も語の字として数える（「確｜認し、」の境目も見る）。
    const words = (el: HTMLElement) => {
      const inside = new Set<number>();
      const seen = new Set<Element>();
      let at = 0;
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
        const word = node.parentElement?.closest(".slide-word");
        for (let k = 0; k < node.length; k++) {
          if (word && seen.has(word)) inside.add(at + k);
          if (word) seen.add(word);
        }
        at += node.length;
      }
      return inside;
    };
    const count = (el: HTMLElement, inside: Set<number>) => {
      const tops: number[] = [];
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
        for (let k = 0; k < node.length; k++) {
          const range = document.createRange();
          range.setStart(node, k);
          range.setEnd(node, k + 1);
          tops.push(range.getClientRects()[0].top);
        }
      }
      let n = 0;
      for (let k = 1; k < tops.length; k++) if (tops[k] - tops[k - 1] > 1 && inside.has(k)) n++;
      return n;
    };
    let n = 0;
    for (const p of ps) {
      const inside = words(p);
      for (let w = 120; w <= 400; w += 2) {
        p.style.width = `${w}px`;
        n += count(p, inside);
      }
      p.style.width = "";
    }
    return n;
  });
  expect(splits).toBe(0);
  // 保存した HTML と編集キャンバスには span を入れない（表示用）。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("推進体制", { timeout: 20_000 });
  await expect(canvas.locator(".slide-word")).toHaveCount(0);
  const stored = await page.evaluate(async (id) => {
    const res = await fetch(`/api/files/${id}/text`);
    return JSON.stringify(await res.json());
  }, id);
  expect(stored).toContain("営業部門から4名");
  expect(stored).not.toContain("slide-word");
});

test("「〜」「～」でつないだ短い数の範囲（2027年4〜9月・10～20%）は、閲覧の面で記号の前後で行を分けない（日まである範囲・右に年のある範囲は日付として扱い、狭い表のセルからははみ出さない）", async ({ page }) => {
  // 実 LLM のデッキで「2027年4〜｜9月」と、範囲の途中で行が分かれた段組の箱。
  await openDeck(page, "number-range", [
    '<section class="layout-content"><h2>切替の時期</h2><div class="cols"><div><h3>切替</h3><p>切替は繁忙期を避け、2027年4〜9月の導入期間内に、費用の1.5〜2.0億円と人員の10～20%を充てます。</p></div><div><h3>保守</h3><p>移行は4月〜9月末に終え、故障時は4時間以内に駆け付けます。</p></div></div></section>',
    // 列の多い表の狭いセルの範囲。片側だけの「4月〜」は範囲とみなさず、日まである「4月〜9月30日」は日付だけを包む。
    '<section class="layout-content"><h2>計画</h2><table><thead><tr><th>工程</th><th>A</th><th>B</th><th>C</th><th>D</th><th>E</th><th>F</th><th>G</th></tr></thead><tbody><tr><td>導入</td><td>2027年4〜9月</td><td>1,500,000〜2,000,000円</td><td>500万〜1,000万円</td><td>10～20%</td><td>4月〜9月</td><td>4月〜</td><td>4月〜9月30日</td></tr></tbody></table></section>',
  ]);
  const id = new URL(page.url()).pathname.split("/").pop();
  const thumb = (n: number) =>
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  await expect(thumb(0).locator("section").first()).toBeVisible({ timeout: 20_000 });
  // 範囲は日付と同じ塊（keep-all）で、記号の前の 1 字・記号・後ろの数の 1 字目だけが nowrap。月末まである範囲は「末」まで
  // 1 つの塊にする（「9月末」を「月｜末」で分けない）。
  await expect(thumb(0).locator(".slide-date")).toHaveText(["2027年4〜9月", "1.5〜2.0億円", "10～20%", "4月〜9月末"]);
  await expect(thumb(0).locator(".slide-date > .slide-nobr")).toHaveText(["4〜9", "5〜2", "0～2", "月〜9"]);
  // 箱の幅を 100〜400px で 2px ずつ変え、記号と前後の字が別の行に分かれた回数を数える（「〜」は後ろで、全角の「～」は
  // 前で分かれる）。span を外した写し（包まないときの折り返し）では分かれる幅があり（前提）、包んだ文ではどの幅でも
  // 分かれない。
  const splits = await thumb(0)
    .locator(".cols p")
    .first()
    .evaluate((p: HTMLElement) => {
      const plain = p.cloneNode(true) as HTMLElement;
      for (const span of plain.querySelectorAll(".slide-date, .slide-nobr")) span.replaceWith(...span.childNodes);
      plain.normalize();
      p.after(plain);
      // 文字を文書の順に並べ（span の境目をまたいで）、記号とその前後の字の行の上端を比べる。
      const count = (el: HTMLElement) => {
        const chars: { ch: string; top: number }[] = [];
        const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
        for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
          for (let k = 0; k < node.length; k++) {
            const range = document.createRange();
            range.setStart(node, k);
            range.setEnd(node, k + 1);
            chars.push({ ch: node.data[k], top: range.getClientRects()[0].top });
          }
        }
        let n = 0;
        for (let k = 1; k + 1 < chars.length; k++) {
          if (!/[〜～]/.test(chars[k].ch) || !/[0-9]/.test(chars[k + 1].ch)) continue;
          if (Math.abs(chars[k + 1].top - chars[k].top) > 1 || Math.abs(chars[k].top - chars[k - 1].top) > 1) n++;
        }
        return n;
      };
      let wrapped = 0;
      let unwrapped = 0;
      for (let w = 100; w <= 400; w += 2) {
        p.style.width = plain.style.width = `${w}px`;
        wrapped += count(p);
        unwrapped += count(plain);
      }
      plain.remove();
      p.style.width = "";
      return { wrapped, unwrapped };
    });
  expect(splits.unwrapped).toBeGreaterThan(0);
  expect(splits.wrapped).toBe(0);
  // 狭い表のセルの範囲は折れてもセルに収まる（桁の多い数も、nowrap は記号の前後の 3 字だけ）。
  await expect(thumb(1).locator("section").first()).toBeVisible({ timeout: 20_000 });
  await expect(thumb(1).locator("td .slide-date")).toHaveText(["2027年4〜9月", "1,500,000〜2,000,000円", "500万〜1,000万円", "10～20%", "4月〜9月", "9月30日"]);
  await expect(thumb(1).locator("td .slide-nobr")).toHaveText(["4〜9", "0〜2", "万〜1", "0～2", "月〜9"]);
  const spill = await thumb(1)
    .locator("td:has(.slide-date)")
    .evaluateAll((cells) =>
      cells.map((td) => {
        const right = td.getBoundingClientRect().right - parseFloat(getComputedStyle(td).paddingRight);
        const span = td.querySelector(".slide-date")!;
        return Math.max(...[...span.getClientRects()].map((r) => r.right)) - right;
      }),
    );
  for (const over of spill) expect(over).toBeLessThanOrEqual(1);
  // 保存した HTML と編集キャンバスには span を入れない（表示用）。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("切替の時期", { timeout: 20_000 });
  await expect(canvas.locator(".slide-date")).toHaveCount(0);
  const stored = await page.evaluate(async (id) => {
    const res = await fetch(`/api/files/${id}/text`);
    return JSON.stringify(await res.json());
  }, id);
  expect(stored).toContain("2027年4〜9月");
  expect(stored).not.toContain("slide-date");
});

test("万・億と数字の混ざる数（2万9,400件・3億4,560万円）は、閲覧の面で「万」「億」の後ろで行を分けない（範囲の両側にもなり、「2万件」のように後ろに数字の無い数は包まず、狭い表のセルからははみ出さない）", async ({ page }) => {
  // 実 LLM のデッキの締めの文で「年間2万｜9,400件」と、1 つの数が 2 行に割れた。
  await openDeck(page, "mixed-number", [
    '<section class="layout-content"><h2>効果と費用</h2><div class="cols"><div><h3>効果</h3><p>導入後は年間2万9,400件を自動で解決し、承認額の3億4,560万円と約1兆2,000億円の市場に対して、2万件と1億円の目安を置き、件数は2万9,400〜3万件、費用は1,234万5,678円と見込みます。</p></div><div><h3>体制</h3><p>担当は今のまま置きます。</p></div></div></section>',
    // 列の多い表の狭いセル（数より狭く、塊の中で折れるしかない）。
    '<section class="layout-content"><h2>内訳</h2><table><thead><tr><th>項目</th><th>A</th><th>B</th><th>C</th><th>D</th><th>E</th><th>F</th><th>G</th><th>H</th><th>I</th><th>J</th><th>K</th></tr></thead><tbody><tr><td>件数</td><td>2万9,400件</td><td>3億4,560万円</td><td>1兆2,000億円</td><td>12万3,456人</td><td>1,234万5,678円</td><td>2万9,400〜3万件</td><td>2万件</td><td>1億円</td><td>9,400件</td><td>1億2千万円</td><td>3億4,560.5万円</td></tr></tbody></table></section>',
  ]);
  const id = new URL(page.url()).pathname.split("/").pop();
  const thumb = (n: number) =>
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  await expect(thumb(0).locator("section").first()).toBeVisible({ timeout: 20_000 });
  // 数は日付と同じ塊（keep-all）。後ろに数字の無い「2万件」「1億円」は包まない。範囲は記号の前後の 3 字が nowrap。
  const para = thumb(0).locator(".cols p").first();
  await expect(para.locator(".slide-date")).toHaveText(["年間2万9,400件", "3億4,560万円", "約1兆2,000億円", "2万9,400〜3万件", "1,234万5,678円"]);
  await expect(para.locator(".slide-date > .slide-nobr")).toHaveText(["0〜3"]);
  // 箱の幅を 100〜400px で 2px ずつ変え、数の途中で行が分かれた回数を数える（数が 1 行に収まらない幅は数えない。そこでは
  // 数の末尾で折れるしかない）。span を外した写し（包まないときの折り返し）では分かれる幅があり（前提）、包んだ文では
  // 分かれない。
  const splits = await thumb(0)
    .locator(".cols p")
    .first()
    .evaluate((p: HTMLElement) => {
      // 塊は接頭語ごと（年間・約）1 つにするので、接頭語を含めた幅で数える。
      const targets = ["年間2万9,400件", "3億4,560万円", "約1兆2,000億円", "2万9,400〜3万件", "1,234万5,678円"];
      const plain = p.cloneNode(true) as HTMLElement;
      for (const span of plain.querySelectorAll(".slide-date, .slide-nobr, .slide-kana")) span.replaceWith(...span.childNodes);
      plain.normalize();
      p.after(plain);
      const count = (el: HTMLElement) => {
        const chars: { ch: string; top: number }[] = [];
        const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
        for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
          for (let k = 0; k < node.length; k++) {
            const range = document.createRange();
            range.setStart(node, k);
            range.setEnd(node, k + 1);
            chars.push({ ch: node.data[k], top: range.getClientRects()[0].top });
          }
        }
        const text = chars.map((c) => c.ch).join("");
        let n = 0;
        for (const target of targets) {
          if (wide[target] > el.clientWidth) continue;
          const at = text.indexOf(target);
          const tops = chars.slice(at, at + target.length).map((c) => c.top);
          if (Math.max(...tops) - Math.min(...tops) > 1) n++;
        }
        return n;
      };
      // 数を 1 行に並べたときの幅（字の幅の和）。
      const wide: Record<string, number> = {};
      const probe = document.createElement("span");
      probe.style.whiteSpace = "nowrap";
      p.append(probe);
      for (const target of targets) {
        probe.textContent = target;
        wide[target] = probe.getBoundingClientRect().width;
      }
      probe.remove();
      let wrapped = 0;
      let unwrapped = 0;
      for (let w = 100; w <= 400; w += 2) {
        p.style.width = plain.style.width = `${w}px`;
        wrapped += count(p);
        unwrapped += count(plain);
      }
      plain.remove();
      p.style.width = "";
      return { wrapped, unwrapped };
    });
  expect(splits.unwrapped).toBeGreaterThan(0);
  expect(splits.wrapped).toBe(0);
  // 狭い表のセルの数は、収まらなければ折れてもセルに収まる（折れたセルがあることも確かめる）。
  await expect(thumb(1).locator("section").first()).toBeVisible({ timeout: 20_000 });
  await expect(thumb(1).locator("td .slide-date")).toHaveText([
    "2万9,400件",
    "3億4,560万円",
    "1兆2,000億円",
    "12万3,456人",
    "1,234万5,678円",
    "2万9,400〜3万件",
    "1億2千万円",
    "3億4,560.5万円",
  ]);
  const cells = await thumb(1)
    .locator("td:has(.slide-date)")
    .evaluateAll((cells) =>
      cells.map((td) => {
        const right = td.getBoundingClientRect().right - parseFloat(getComputedStyle(td).paddingRight);
        const span = td.querySelector(".slide-date")!;
        const tops = new Set([...span.getClientRects()].map((r) => Math.round(r.top)));
        return { over: Math.max(...[...span.getClientRects()].map((r) => r.right)) - right, lines: tops.size };
      }),
    );
  expect(cells.some((c) => c.lines > 1)).toBe(true);
  for (const c of cells) expect(c.over).toBeLessThanOrEqual(1);
  // 保存した HTML と編集キャンバスには span を入れない（表示用）。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("効果と費用", { timeout: 20_000 });
  await expect(canvas.locator(".slide-date")).toHaveCount(0);
  const stored = await page.evaluate(async (id) => {
    const res = await fetch(`/api/files/${id}/text`);
    return JSON.stringify(await res.json());
  }, id);
  expect(stored).toContain("2万9,400件");
  expect(stored).not.toContain("slide-date");
});

test("ハイフンでつないだ番号（電話番号・型番）は、閲覧の面でハイフンの後ろで行を分けない（英数字の長い列・表のセルは包まず、保存する HTML は変えない）", async ({ page }) => {
  // 実 LLM の研修のデッキで、カードの本文の「POSヘルプデスク（0120-｜118-552、…）」と電話番号が 2 行に割れた。
  await openDeck(page, "hyphen-number", [
    '<section class="layout-content"><h2>困ったとき</h2><div class="cols"><div><h3>連絡先</h3><p>困ったときはヘルプデスク（0120-118-552、受付は朝から夜まで）へ。東京は03-1234-5678、型番KT-3080の部品は〒100-0001の倉庫から送ります。夜間は、携帯090-1234-5678に連絡し、型番AB-1234-1234-1234とSKU12345-67890-12345-67890-1234は長い列です。</p></div><div><h3>体制</h3><p>担当は今のまま置きます。</p></div></div></section>',
    '<section class="layout-content"><h2>窓口</h2><table><thead><tr><th>窓口</th><th>電話</th></tr></thead><tbody><tr><td>ヘルプデスク</td><td>0120-118-552</td></tr></tbody></table></section>',
  ]);
  const id = new URL(page.url()).pathname.split("/").pop();
  const thumb = (n: number) =>
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  await expect(thumb(0).locator("section").first()).toBeVisible({ timeout: 20_000 });
  const para = thumb(0).locator(".cols p").first();
  await expect(para.locator(".slide-nobr")).toHaveText(["0120-118-552", "03-1234-5678", "KT-3080", "100-0001", "090-1234-5678"]);
  // 指標の名前に続く番号（携帯090-1234-5678）は、名前ごとの塊（keep-all）の中で番号を nowrap にする。
  await expect(para.locator(".slide-date")).toHaveText(["携帯090-1234-5678"]);
  // 箱の幅を 100〜400px で 2px ずつ変え、番号の途中で行が分かれた回数を数える（番号が 1 行に収まらない幅は数えない）。
  // span を外した写し（包まないときの折り返し）では分かれる幅があり（前提）、包んだ文では分かれない。
  const splits = await para.evaluate((p: HTMLElement) => {
    const targets = ["0120-118-552", "03-1234-5678", "KT-3080", "100-0001", "携帯090-1234-5678"];
    const plain = p.cloneNode(true) as HTMLElement;
    for (const span of plain.querySelectorAll(".slide-date, .slide-nobr, .slide-kana")) span.replaceWith(...span.childNodes);
    plain.normalize();
    p.after(plain);
    const wide: Record<string, number> = {};
    const probe = document.createElement("span");
    probe.style.whiteSpace = "nowrap";
    p.append(probe);
    for (const target of targets) {
      probe.textContent = target;
      wide[target] = probe.getBoundingClientRect().width;
    }
    probe.remove();
    const count = (el: HTMLElement) => {
      const chars: { ch: string; top: number }[] = [];
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
        for (let k = 0; k < node.length; k++) {
          const range = document.createRange();
          range.setStart(node, k);
          range.setEnd(node, k + 1);
          chars.push({ ch: node.data[k], top: range.getClientRects()[0].top });
        }
      }
      const text = chars.map((c) => c.ch).join("");
      let n = 0;
      for (const target of targets) {
        if (wide[target] > el.clientWidth) continue;
        const at = text.indexOf(target);
        const tops = chars.slice(at, at + target.length).map((c) => c.top);
        if (Math.max(...tops) - Math.min(...tops) > 1) n++;
      }
      return n;
    };
    let wrapped = 0;
    let unwrapped = 0;
    for (let w = 100; w <= 400; w += 2) {
      p.style.width = plain.style.width = `${w}px`;
      wrapped += count(p);
      unwrapped += count(plain);
    }
    plain.remove();
    p.style.width = "";
    return { wrapped, unwrapped };
  });
  expect(splits.unwrapped).toBeGreaterThan(0);
  expect(splits.wrapped).toBe(0);
  // 長い番号（ハイフンの後ろの組が 3 つ以上。nowrap では狭い箱からはみ出す）・英数字の長い列（前後に英数字の続く所）と、
  // 表のセルの番号は包まない。
  await expect(para.locator(".slide-nobr", { hasText: "1234-1234" })).toHaveCount(0);
  await expect(para.locator(".slide-nobr", { hasText: "SKU" })).toHaveCount(0);
  await expect(thumb(1).locator("section").first()).toBeVisible({ timeout: 20_000 });
  await expect(thumb(1).locator("td").nth(1)).toHaveText("0120-118-552");
  await expect(thumb(1).locator("td .slide-nobr")).toHaveCount(0);
  // 保存した HTML と編集キャンバスには span を入れない（表示用）。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("困ったとき", { timeout: 20_000 });
  await expect(canvas.locator(".slide-nobr")).toHaveCount(0);
  const stored = await page.evaluate(async (id) => {
    const res = await fetch(`/api/files/${id}/text`);
    return JSON.stringify(await res.json());
  }, id);
  expect(stored).toContain("0120-118-552");
  expect(stored).not.toContain("slide-nobr");
});

test("指標の名前と続く数（入力率85%・合計2.4億円）は、閲覧の面で名前の後ろで行を分けず、名前の途中でも分けない（長い名前・前に英字や送りがなの付く語・後ろに漢字や % の続く数・表のセルの中は包まない）", async ({ page }) => {
  // 実 LLM のデッキの締めの文で「…2026年度末に入力率｜85%」と、名前だけが行末に残った。
  await openDeck(page, "metric-number", [
    '<section class="layout-content"><h2>来期の目標</h2><div class="cols"><div><h3>目標</h3><p>2026年度末に入力率85%・全体受注率22%を実現し、合計2.4億円の投資で受注件数1,200件を見込みます。丸の内1丁目の拠点は稼働率92.5%に、見積もり額500万円を抑えます。営業利益は前年比8%減で、試行期間3か月間で検証し、<b>新規顧客</b>獲得数120社を追います。コンバージョン率3.5%とKPI達成率85%は3か月2回の見直しで追います。</p></div><div><h3>体制</h3><p>担当は今のまま置きます。</p></div></div></section>',
    // 列の多い表の狭いセル（名前と数より狭い）。セルの中では包まない。
    '<section class="layout-content"><h2>指標</h2><table><thead><tr><th>項目</th><th>A</th><th>B</th><th>C</th><th>D</th><th>E</th><th>F</th><th>G</th><th>H</th><th>I</th><th>J</th><th>K</th></tr></thead><tbody><tr><td>目標</td><td>入力率85%</td><td>全体受注率22%</td><td>受注件数1,200件</td><td>合計2.4億円</td><td>稼働率92.5%</td><td>離職率3.1%</td><td>粗利率30%</td><td>単価1,200円</td><td>人員5名</td><td>在庫回転率12回</td><td>前年800万円</td></tr></tbody></table></section>',
  ]);
  const id = new URL(page.url()).pathname.split("/").pop();
  const thumb = (n: number) =>
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  await expect(thumb(0).locator("section").first()).toBeVisible({ timeout: 20_000 });
  // 名前ごと日付と同じ塊（keep-all）。6 字以上の名前・英字の後ろの名前・送りがなの後ろの名前（見積もり額）・「3か月2回」の
  // 「月」・後ろに漢字の続く数（丸の内1丁目）・後ろに % や「か月」の続く数（前年比8%減の「前年比8」）・太字の語に続く名前
  // （<b>新規顧客</b>獲得数120社の「獲得数」。文字ノードの始めでも文の始めではない）は包まない。% の後ろのかなと読点は塊の中で nowrap にする（keep-all では
  // 「%｜に、」で分かれる）。
  const para = thumb(0).locator(".cols p").first();
  const targets = ["入力率85%", "全体受注率22%", "合計2.4億円", "受注件数1,200件", "稼働率92.5%に、"];
  await expect(para.locator(".slide-date")).toHaveText(targets);
  await expect(para.locator(".slide-date > .slide-kana")).toHaveText(["%に、"]);
  await expect(para.locator(".slide-date > .slide-kana")).toHaveCSS("white-space", "nowrap");
  await expect(para.locator(".slide-nobr")).toHaveCount(0);
  // 箱の幅を 100〜400px で 2px ずつ変え、名前と数の途中で行が分かれた回数を数える（塊が 1 行に収まらない幅は数えない）。
  // span を外した写し（包まないときの折り返し）では分かれる幅があり（前提）、包んだ文では分かれない。
  const splits = await para.evaluate((p: HTMLElement, targets: string[]) => {
    const plain = p.cloneNode(true) as HTMLElement;
    for (const span of plain.querySelectorAll(".slide-date, .slide-nobr, .slide-kana")) span.replaceWith(...span.childNodes);
    plain.normalize();
    p.after(plain);
    const count = (el: HTMLElement) => {
      const chars: { ch: string; top: number }[] = [];
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
        for (let k = 0; k < node.length; k++) {
          const range = document.createRange();
          range.setStart(node, k);
          range.setEnd(node, k + 1);
          chars.push({ ch: node.data[k], top: range.getClientRects()[0].top });
        }
      }
      const text = chars.map((c) => c.ch).join("");
      let n = 0;
      for (const target of targets) {
        if (wide[target] > el.clientWidth) continue;
        const at = text.indexOf(target);
        const tops = chars.slice(at, at + target.length).map((c) => c.top);
        if (Math.max(...tops) - Math.min(...tops) > 1) n++;
      }
      return n;
    };
    // 塊を 1 行に並べたときの幅（字の幅の和）。
    const wide: Record<string, number> = {};
    const probe = document.createElement("span");
    probe.style.whiteSpace = "nowrap";
    p.append(probe);
    for (const target of targets) {
      probe.textContent = target;
      wide[target] = probe.getBoundingClientRect().width;
    }
    probe.remove();
    let wrapped = 0;
    let unwrapped = 0;
    for (let w = 100; w <= 400; w += 2) {
      p.style.width = plain.style.width = `${w}px`;
      wrapped += count(p);
      unwrapped += count(plain);
    }
    plain.remove();
    p.style.width = "";
    return { wrapped, unwrapped };
  }, targets);
  expect(splits.unwrapped).toBeGreaterThan(0);
  expect(splits.wrapped).toBe(0);
  // 表のセルの中は包まない（塊にすると、狭い列で収まらないとき「受注件数1,2｜00件」と数の途中で折れる。包まなければ名前と
  // 数のあいだで折れる）。名前と数のあいだで折れたセルがあり、数の途中で折れたセルは無い。
  await expect(thumb(1).locator("section").first()).toBeVisible({ timeout: 20_000 });
  await expect(thumb(1).locator("td").nth(2)).toHaveText("全体受注率22%");
  await expect(thumb(1).locator("td .slide-date, td .slide-nobr")).toHaveCount(0);
  const cellBreaks = await thumb(1)
    .locator("td")
    .evaluateAll((cells) =>
      cells.slice(1).map((td) => {
        // セルの文字（漢字の語の span に分かれていることがある）を順に、1 字ずつ行の上端を取る。
        const nodes: Text[] = [];
        const walker = document.createTreeWalker(td, NodeFilter.SHOW_TEXT);
        for (let node = walker.nextNode(); node; node = walker.nextNode()) nodes.push(node as Text);
        const tops = nodes.flatMap((node) =>
          [...node.data].map((_, k) => {
            const range = document.createRange();
            range.setStart(node, k);
            range.setEnd(node, k + 1);
            return Math.round(range.getClientRects()[0].top);
          }),
        );
        const text = nodes.map((node) => node.data).join("");
        // 行の変わる所の前後の 2 字。
        const at = tops.findIndex((top, k) => k > 0 && top !== tops[k - 1]);
        return at < 0 ? "" : text.slice(at - 1, at + 1);
      }),
    );
  expect(cellBreaks.some((pair) => /^[^0-9][0-9]$/.test(pair))).toBe(true);
  for (const pair of cellBreaks) expect(pair, pair).not.toMatch(/^[0-9.,][0-9.,%]$/);
  // 保存した HTML と編集キャンバスには span を入れない（表示用）。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("来期の目標", { timeout: 20_000 });
  await expect(canvas.locator(".slide-date")).toHaveCount(0);
  const stored = await page.evaluate(async (id) => {
    const res = await fetch(`/api/files/${id}/text`);
    return JSON.stringify(await res.json());
  }, id);
  expect(stored).toContain("入力率85%");
  expect(stored).not.toContain("slide-date");
});

test("数値のカード 1 枚と文の段 1 つの段組は、文の段をカードの縦の中ほどに置き（pptx も同じ）、文の段が 2 つ以上なら上にそろえる", async ({ page }) => {
  const card = '<div class="card"><p class="stat-value">58<span class="unit">%</span></p><p class="stat-label">評価理由が不明</p><p>昨年の社員調査</p></div>';
  const side = (h: string) => `<div><h3>${h}</h3><p>評価の機会と対話を増やし、結果の理由を本人に伝えます。</p></div>`;
  const slide = (cols: string) =>
    `<section class="layout-content"><h2>評価の理由が伝わる仕組みに変える</h2><p class="lead">昨年の社員調査の結果です。</p><div class="cols">${cols}</div><p class="takeaway">評価の過程と結果を本人に見せる。</p></section>`;
  const long = "評価の機会と対話を増やし、結果の理由を本人に伝えます。".repeat(6);
  await openDeck(page, "stat-side", [
    slide(card + side("今回のねらい")),
    slide(card + side("今回のねらい") + side("進め方")),
    slide(`${card}<div><h3>今回のねらい</h3><p>${long}</p></div>`),
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  const filmstrip = page.getByTestId("slide-filmstrip").getByRole("option");
  // スライドの座標（720px の高さ）での、数値のカードと最初の文の段の上下。
  const measure = () =>
    canvas.locator(".cols").first().evaluate((cols) => {
      const s = cols.closest("section")!.getBoundingClientRect();
      const k = s.height / 720;
      const box = (el: Element) => {
        const r = el.getBoundingClientRect();
        return { top: (r.top - s.top) / k, bottom: (r.bottom - s.top) / k };
      };
      return { card: box(cols.querySelector(".card")!), side: box(cols.querySelector(":scope > div:not(.card)")!) };
    });
  await expect(canvas.locator(".cols > div")).toHaveCount(2, { timeout: 20_000 });
  await canvas.locator(".cols").first().evaluate((el) => el.ownerDocument.fonts.ready.then(() => true));
  // 文の段（上罫を含む）の中ほどがカードの中ほどにそろい、上罫はカードの上端より下がる。
  const centered = await measure();
  expect(Math.abs((centered.side.top + centered.side.bottom) / 2 - (centered.card.top + centered.card.bottom) / 2)).toBeLessThanOrEqual(1);
  expect(centered.side.top - centered.card.top).toBeGreaterThan(40);
  // 文の段が 2 つあると、上罫の高さがずれないよう上にそろえたまま。
  await filmstrip.nth(1).click();
  await expect(canvas.locator(".cols > div")).toHaveCount(3, { timeout: 20_000 });
  const two = await measure();
  expect(Math.abs(two.side.top - two.card.top)).toBeLessThanOrEqual(1);
  // 文がカードより高ければ、段は上からそろう（中ほどに置いてもカードの上にはみ出さない）。
  await filmstrip.nth(2).click();
  await expect(canvas.locator(".cols > div > p")).toHaveCount(4, { timeout: 20_000 });
  await expect.poll(async () => (await measure()).side.bottom - (await measure()).side.top, { timeout: 20_000 }).toBeGreaterThan(250);
  const tall = await measure();
  expect(tall.side.bottom - tall.side.top).toBeGreaterThanOrEqual(tall.card.bottom - tall.card.top - 1);
  expect(Math.abs(tall.side.top - tall.card.top)).toBeLessThanOrEqual(1);
  // pptx でも、1 枚目の文の段の見出しはカードの札より下に、2 枚目は札と同じ高さの近くに写る。
  const xmls = await exportSlideXmls(page);
  const y = (xml: string, text: string) => {
    const sp = Array.from(xml.matchAll(/<p:sp>.*?<\/p:sp>/gs), (m) => m[0]).find((s) => s.includes(`>${text}</a:t>`));
    expect(sp, text).toBeTruthy();
    return (Number(/<a:off x="\d+" y="(\d+)"/.exec(sp!)![1]) / 6858000) * 720;
  };
  expect(y(xmls[0], "今回のねらい") - y(xmls[0], "評価理由が不明")).toBeGreaterThan(40);
  expect(Math.abs(y(xmls[1], "今回のねらい") - y(xmls[1], "評価理由が不明"))).toBeLessThan(40);
});

test("数の後ろの「以上・以下・未満・超」（開封率5%未満・約10%以上・2万9,400件以上）は、閲覧の面で数と語のあいだで行を分けない（「超過」「超え」「超高速」・後ろに別の漢字の続く数・表のセルの中は包まない）", async ({ page }) => {
  // 実 LLM の訓練の報告のデッキの決めてほしいことで、「…開封率5%｜未満・報告率70%以上」と条件の後ろ半分だけが次の行に送られた。
  await openDeck(page, "qualifier-number", [
    '<section class="layout-content"><h2>次の目標</h2><div class="cols"><div><h3>目標</h3><p>訓練の結果は開封率5%未満・報告率60%以上を目指し、値引き10%超の承認は課長に上げ、目標10%以下を保ちます。約10%以上の削減と3年以上の経験、件数は2万9,400件以上、比率は10〜20%以上、差は1〜2%以上とします。対象は18歳以上で2週間以上の在籍者、容量は3GB以上、費用は毎月1,000万円以上です。20%超過した月と3年超えの契約、10倍超高速の回線、前年比8%減は別に報告します。</p></div><div><h3>体制</h3><p>担当は今のまま置きます。</p></div></div></section>',
    // 列の多い表の狭いセル。セルの中では包まない。
    '<section class="layout-content"><h2>条件</h2><table><thead><tr><th>項目</th><th>A</th><th>B</th><th>C</th><th>D</th><th>E</th><th>F</th><th>G</th><th>H</th><th>I</th><th>J</th><th>K</th></tr></thead><tbody><tr><td>条件</td><td>5%未満</td><td>60%以上</td><td>10%超</td><td>3年以上</td><td>20前後</td><td>5ポイント以上</td><td>10%以下</td><td>1割程度</td><td>8%未満</td><td>30日以内</td><td>2回以上</td></tr></tbody></table></section>',
  ]);
  const id = new URL(page.url()).pathname.split("/").pop();
  const thumb = (n: number) =>
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(n);
  await expect(thumb(0).locator("section").first()).toBeVisible({ timeout: 20_000 });
  // 接頭語・範囲・混ざる数は塊（keep-all）の中で、数の最後の 1 字から語までを nowrap にする（数まるごとを nowrap に
  // すると、桁の多い数が狭い箱からはみ出す）。指標の名前の付く数は数の始めから nowrap にする。範囲の記号の nowrap と重なれば
  // 1 つにする。名前の無い数は、数の最後の 1 字から語までを nowrap にする（期間・年齢・英字の単位も）。語の直後の読点・句点は
  // 指標の名前の付く塊にだけ含める（ここには無い）。
  const para = thumb(0).locator(".cols p").first();
  await expect(para.locator(".slide-date")).toHaveText([
    "開封率5%未満",
    "報告率60%以上",
    "目標10%以下",
    "約10%以上",
    "2万9,400件以上",
    "10〜20%以上",
    "1〜2%以上",
    "毎月1,000万円以上",
  ]);
  await expect(para.locator(".slide-date > .slide-nobr")).toHaveText([
    "5%未満",
    "60%以上",
    "10%以下",
    "0%以上",
    "0件以上",
    "0〜2",
    "0%以上",
    "1〜2%以上",
    "0万円以上",
  ]);
  await expect(para.locator(".slide-nobr:not(.slide-date .slide-nobr)")).toHaveText(["0%超", "3年以上", "8歳以上", "2週間以上", "3GB以上"]);
  // 「超過」「超え」「超高速」は「超」が後ろの語の頭なので包まない。後ろに「減」の続く数も包まない。
  await expect(para.locator(".slide-nobr", { hasText: /超過|超え|超高|減/ })).toHaveCount(0);
  // 箱の幅を 100〜400px で 2px ずつ変え、塊ごとに途中で行が分かれた回数を数える（塊が 1 行に収まらない幅は数えない）。
  // span を外した写し（包まないときの折り返し）ではどの塊にも分かれる幅があり（前提）、包んだ文ではどの塊も分かれない。
  const splits = await para.evaluate((p: HTMLElement) => {
    // 漢字・英字の単位のもの（3年以上・18歳以上・2週間以上・3GB以上）は、包まなくても文節の区切りで分かれないので数えない。
    const targets = ["開封率5%未満", "報告率60%以上", "10%超", "目標10%以下", "約10%以上", "2万9,400件以上", "10〜20%以上", "1〜2%以上", "毎月1,000万円以上"];
    const plain = p.cloneNode(true) as HTMLElement;
    for (const span of plain.querySelectorAll(".slide-date, .slide-nobr, .slide-kana")) span.replaceWith(...span.childNodes);
    plain.normalize();
    p.after(plain);
    const wide: Record<string, number> = {};
    const probe = document.createElement("span");
    probe.style.whiteSpace = "nowrap";
    p.append(probe);
    for (const target of targets) {
      probe.textContent = target;
      wide[target] = probe.getBoundingClientRect().width;
    }
    probe.remove();
    const count = (el: HTMLElement, out: Record<string, number>) => {
      const chars: { ch: string; top: number }[] = [];
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
        for (let k = 0; k < node.length; k++) {
          const range = document.createRange();
          range.setStart(node, k);
          range.setEnd(node, k + 1);
          chars.push({ ch: node.data[k], top: range.getClientRects()[0].top });
        }
      }
      const text = chars.map((c) => c.ch).join("");
      for (const target of targets) {
        if (wide[target] > el.clientWidth) continue;
        // 塊は文の中に 1 回ずつ（前後の字ごと探すと、同じ字の並びの別の所を取り違えない）。
        const at = text.indexOf(target);
        if (at < 0 || text.indexOf(target, at + 1) >= 0) throw new Error(`target ${target} must occur once`);
        const tops = chars.slice(at, at + target.length).map((c) => c.top);
        if (Math.max(...tops) - Math.min(...tops) > 1) out[target]++;
      }
    };
    const wrapped = Object.fromEntries(targets.map((t) => [t, 0]));
    const unwrapped = Object.fromEntries(targets.map((t) => [t, 0]));
    for (let w = 100; w <= 400; w += 2) {
      p.style.width = plain.style.width = `${w}px`;
      count(p, wrapped);
      count(plain, unwrapped);
    }
    plain.remove();
    p.style.width = "";
    return { wrapped, unwrapped };
  });
  for (const n of Object.values(splits.unwrapped)) expect(n).toBeGreaterThan(0);
  for (const n of Object.values(splits.wrapped)) expect(n).toBe(0);
  // 表のセルの中は包まず、狭いセルからはみ出さない。
  await expect(thumb(1).locator("section").first()).toBeVisible({ timeout: 20_000 });
  await expect(thumb(1).locator("td").nth(1)).toHaveText("5%未満");
  await expect(thumb(1).locator("td .slide-nobr")).toHaveCount(0);
  const over = await thumb(1)
    .locator("td")
    .evaluateAll((cells) =>
      Math.max(
        ...cells.map((td) => {
          const range = document.createRange();
          range.selectNodeContents(td);
          const right = td.getBoundingClientRect().right - parseFloat(getComputedStyle(td).paddingRight);
          return Math.max(...[...range.getClientRects()].map((r) => r.right)) - right;
        }),
      ),
    );
  expect(over).toBeLessThanOrEqual(1);
  // 保存した HTML と編集キャンバスには span を入れない（表示用）。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("次の目標", { timeout: 20_000 });
  await expect(canvas.locator(".slide-nobr, .slide-date")).toHaveCount(0);
  const stored = await page.evaluate(async (id) => {
    const res = await fetch(`/api/files/${id}/text`);
    return JSON.stringify(await res.json());
  }, id);
  expect(stored).toContain("開封率5%未満");
  expect(stored).not.toContain("slide-nobr");
});

test("数の後ろの「相当」（購入費1.08億円相当）も塊にし、「以上」などの直後の句読点を塊に含めて、閲覧の面で句読点だけで行を始めず、収まらない幅では名前と数のあいだで折る（相当数・相当額は包まない）", async ({ page }) => {
  // 実 LLM の PC 更新の計画のデッキの手順で、「購入費｜1.08億円相当」と名前と数のあいだで行が分かれた。塊にすると、塊が行に
  // ちょうど収まる幅で「購入費1.08億円相当｜。」と句点で行を始め、収まらない幅で「購入費1.0｜8億円相当。」と数の途中で折れた。
  await openDeck(page, "qualifier-soutou", [
    '<section class="layout-content"><h2>更新の費用</h2><div class="cols"><div><h3>費用</h3><p>対象は600台。購入費1.08億円相当。拠点の端末を順に入れ替え、総額は約3億円相当、前年は年1,200万円相当で、開封率5%未満。100件相当数と1億円相当額は別に数えます。</p></div><div><h3>体制</h3><p>担当は今のまま置きます。</p></div></div></section>',
  ]);
  const id = new URL(page.url()).pathname.split("/").pop();
  const thumb = page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').first();
  await expect(thumb.locator("section").first()).toBeVisible({ timeout: 20_000 });
  const para = thumb.locator(".cols p").first();
  // 指標の名前の付く数は数の始めから nowrap にし、語の直後の句読点も含める。名前の無い数（約3億円相当）は数の最後の 1 字から
  // nowrap にし、句読点は含めない（含めると、塊が収まらない幅で数の途中で折れる）。
  await expect(para.locator(".slide-date")).toHaveText(["購入費1.08億円相当。", "約3億円相当", "年1,200万円相当で、", "開封率5%未満。"]);
  await expect(para.locator(".slide-date > .slide-nobr")).toHaveText(["1.08億円相当。", "3億円相当", "0万円相当で、", "5%未満。"]);
  // 「相当」が後ろの語の頭（相当数・相当額）の所は包まない。
  await expect(para.locator(".slide-date, .slide-nobr, .slide-kana", { hasText: /相当[数額]/ })).toHaveCount(0);
  // 箱の幅を 100〜400px で 2px ずつ変えて数える。前提として、句読点を塊と nowrap の外に出した写しでは句読点で行が
  // 始まり、数の最後の 1 字から nowrap にした写しでは、塊が収まらない幅で数の途中で折れる。包んだ文ではどれも起きない。
  const count = await para.evaluate((p: HTMLElement) => {
    const targets = ["購入費1.08億円相当。", "約3億円相当", "年1,200万円相当で、", "開封率5%未満。"];
    const outside = p.cloneNode(true) as HTMLElement;
    for (const nobr of outside.querySelectorAll(".slide-date > .slide-nobr")) {
      const mark = /[、。]$/.exec(nobr.textContent ?? "");
      if (!mark) continue;
      nobr.textContent = nobr.textContent!.slice(0, -1);
      nobr.parentElement!.after(mark[0]);
    }
    const lastDigit = p.cloneNode(true) as HTMLElement;
    for (const nobr of lastDigit.querySelectorAll(".slide-date > .slide-nobr")) {
      if (!nobr.textContent?.startsWith("1.08")) continue;
      nobr.before("1.0");
      nobr.textContent = nobr.textContent.slice(3);
    }
    p.after(outside, lastDigit);
    const wide: Record<string, number> = {};
    const probe = document.createElement("span");
    probe.style.whiteSpace = "nowrap";
    p.append(probe);
    for (const t of [...targets, "1.08億円相当。"]) {
      probe.textContent = t;
      wide[t] = probe.getBoundingClientRect().width;
    }
    probe.remove();
    // 文字を文書の順に並べ（span の境目をまたいで）、各字の前で行が変わるか。
    const lines = (el: HTMLElement) => {
      const chars: { ch: string; top: number }[] = [];
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
        for (let k = 0; k < node.length; k++) {
          const range = document.createRange();
          range.setStart(node, k);
          range.setEnd(node, k + 1);
          chars.push({ ch: node.data[k], top: range.getClientRects()[0].top });
        }
      }
      return { text: chars.map((c) => c.ch).join(""), breaks: chars.map((c, i) => i > 0 && c.top - chars[i - 1].top > 1) };
    };
    const count = { punct: { wrapped: 0, outside: 0 }, split: { wrapped: 0 }, number: { wrapped: 0, lastDigit: 0 } };
    for (let w = 100; w <= 400; w += 2) {
      for (const el of [p, outside, lastDigit]) el.style.width = `${w}px`;
      const now = lines(p);
      const old = lines(outside);
      const last = lines(lastDigit);
      for (const t of targets) {
        const at = now.text.indexOf(t);
        if (at < 0 || now.text.indexOf(t, at + 1) >= 0) throw new Error(`target ${t} must occur once`);
        const end = at + t.length - 1;
        // 塊の終わりの句読点で行が始まる。
        if (/[、。]$/.test(t) && now.breaks[end]) count.punct.wrapped++;
        if (/[、。]$/.test(t) && old.breaks[end]) count.punct.outside++;
        // 塊が収まる幅で、塊の途中で行が分かれる。
        if (wide[t] <= p.clientWidth && now.breaks.slice(at + 1, end + 1).some(Boolean)) count.split.wrapped++;
      }
      // 塊は収まらず、数から後ろは収まる幅で、数の途中（「1.08億円相当。」の 2 字目から後ろの前）で行が分かれる。
      const t = "購入費1.08億円相当。";
      if (wide[t] > p.clientWidth && wide["1.08億円相当。"] <= p.clientWidth) {
        const inNumber = (x: { text: string; breaks: boolean[] }) => {
          const at = x.text.indexOf(t);
          return x.breaks.slice(at + 4, at + t.length).some(Boolean);
        };
        if (inNumber(now)) count.number.wrapped++;
        if (inNumber(last)) count.number.lastDigit++;
      }
    }
    outside.remove();
    lastDigit.remove();
    p.style.width = "";
    return count;
  });
  expect(count.punct.outside).toBeGreaterThan(0);
  expect(count.punct.wrapped).toBe(0);
  expect(count.split.wrapped).toBe(0);
  expect(count.number.lastDigit).toBeGreaterThan(0);
  expect(count.number.wrapped).toBe(0);
  // 保存した HTML と編集キャンバスには span を入れない（表示用）。
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("更新の費用", { timeout: 20_000 });
  await expect(canvas.locator(".slide-nobr, .slide-date")).toHaveCount(0);
  const stored = await page.evaluate(async (id) => {
    const res = await fetch(`/api/files/${id}/text`);
    return JSON.stringify(await res.json());
  }, id);
  expect(stored).toContain("購入費1.08億円相当。");
  expect(stored).not.toContain("slide-nobr");
});

test("段落・見出しの 1 行目の頭の開き括弧（「）は半角の空きを詰めて左の線にそろえ、整形済みテキストでは詰めない", async ({ page }) => {
  // 実 LLM の営業研修のデッキ。発言を「」でくくった段組の見出しと文で、1 行目の頭の「だけ半角右へ入って見えた。
  await openDeck(page, "bracket-trim", [
    `<section class="layout-content"><h2>「導入費が高い」と言われたら</h2><p>\n  「初期費用だけでなく、紙の申請を回す手間も含めて比べませんか。」</p><p>「約2割」の手間が減る部署から比べます。</p><p>（1）（2）の順に試算を見直します。</p><pre>「受付」→「承認」</pre></section>`,
    `<section class="layout-content"><h2>「紙の申請」をなくす順番</h2><ol class="agenda"><li>「受付」の電子化</li><li>「承認」の電子化</li></ol></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  // 要素の 1 字目の字送りの幅と、要素の左端から 2 字目までの距離（字の大きさに対する比）。
  const firstChar = (el: Element) => {
    // 閲覧の面では語を span で包むので、字のある文字ノードを順にたどって 1 字目と 2 字目の位置を取る。
    const walker = el.ownerDocument.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    const chars: { node: Text; at: number }[] = [];
    for (let n = walker.nextNode() as Text | null; n && chars.length < 2; n = walker.nextNode() as Text | null) {
      for (let i = 0; i < n.length && chars.length < 2; i++) if (n.data[i].trim() !== "") chars.push({ node: n, at: i });
    }
    const range = el.ownerDocument.createRange();
    const rectOf = ({ node, at }: { node: Text; at: number }) => {
      range.setStart(node, at);
      range.setEnd(node, at + 1);
      return range.getBoundingClientRect();
    };
    const first = rectOf(chars[0]);
    const second = rectOf(chars[1]);
    // サムネイルは縮めて描くので、画面上の幅と CSS の幅の比で字の大きさを直す。
    const box = el.getBoundingClientRect();
    const scale = box.width / (el as HTMLElement).offsetWidth;
    const style = getComputedStyle(el);
    const size = parseFloat(style.fontSize) * scale;
    const left = box.left + parseFloat(style.paddingLeft) * scale;
    // 書体が詰められる幅: 同じ書体の「を halt（半角の字送り）で組んだ幅を、全角の字の幅との比で取る（字の空きを詰める
    // 働きは書体の halt に頼るので、halt を持たない書体（CI の IPA ゴシックなど）では全角のまま）。
    const probe = el.ownerDocument.createElement("span");
    probe.style.cssText = `position:absolute;visibility:hidden;white-space:pre;font-family:${style.fontFamily};font-weight:${style.fontWeight};font-size:${style.fontSize}`;
    probe.innerHTML = '<span style="font-feature-settings:\'halt\'">「</span><span>国</span>';
    el.ownerDocument.documentElement.append(probe);
    const [haltRect, fullRect] = [...probe.children].map((c) => c.getBoundingClientRect());
    probe.remove();
    return {
      advance: first.width / size,
      secondFromLeft: (second.left - left) / size,
      halt: haltRect.width / fullRect.width,
      trim: style.getPropertyValue("text-spacing-trim"),
      // 1 字目が要素の直下の文字か（閲覧の面で語を包む span の中に入ると、Chrome は行頭の括弧を詰めない）。
      headIsDirect: chars[0].node.parentNode === el,
    };
  };
  // 編集の面と、閲覧の面（語・数字を span で包む。サムネイル・発表）で確かめる。
  const check = async (frame: FrameLocator) => {
    await expect(frame.locator("h2")).toBeVisible({ timeout: 20_000 });
    await expect(async () => {
      for (const sel of ["h2", "p:first-of-type", "p:nth-of-type(2)", "p:nth-of-type(3)"]) {
        const m = await frame.locator(sel).first().evaluate(firstChar);
        expect(m.trim, sel).toBe("trim-start");
        expect(m.headIsDirect, sel).toBe(true);
        // 「の字送りは書体の詰められる幅（halt を持つ書体なら半角）まで詰まり、2 字目は左端からその幅の位置で始まる。
        expect(m.advance, sel).toBeLessThan(m.halt + 0.05);
        expect(m.secondFromLeft, sel).toBeLessThan(m.halt + 0.05);
      }
      // 整形済みテキストは字の位置で列をそろえるので、「を全角のまま置く。
      const pre = await frame.locator("pre").evaluate(firstChar);
      expect(pre.trim).toBe("space-all");
      expect(pre.advance).toBeGreaterThan(0.8);
    }).toPass({ timeout: 10_000 });
  };
  await check(canvas);
  const thumbs = page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe');
  await check(thumbs.first());
  // flex で組む目次の行の文字は、括弧と続きの 2 つのアイテムに分けない（あいだに gap が入る）。
  await expect(thumbs.nth(1).locator(".agenda > li").first()).toBeVisible({ timeout: 20_000 });
  const agenda = await thumbs.nth(1).locator(".agenda > li").first().evaluate((li) => ({
    first: li.firstChild?.nodeType,
    text: li.textContent,
  }));
  expect(agenda).toEqual({ first: 1, text: "「受付」の電子化" });
  await page.getByTestId("slide-present").click();
  await check(page.getByTestId("present-mode").frameLocator('[data-testid="slide-frame"] iframe').first());
});

test("中央寄せの言い切りは約物を半角の字形で組んで行を中央にそろえ（pptx は約物の分だけ箱を広げる）、注記は詰めない", async ({ page }) => {
  // 実 LLM の出店先の決定資料の締め。全角の「、」「。」の右半分の空きの分だけ、句読点で終わる行が左へずれて見えた。
  await openDeck(page, "center-halt", [
    `<section class="layout-center"><p class="statement">候補Bは年営業利益2,900万円を見込み、初期投資8,200万円の承認を求める。</p><p class="footnote">物流費・販管費は含まない。</p></section>`,
  ]);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator(".statement")).toBeVisible({ timeout: 20_000 });
  // 要素の中の字 ch の字送りの幅と、同じ書体で halt あり・なしに組んだ ch の幅（いずれも字の大きさに対する比）。
  // halt を持たない書体（CI の IPA ゴシックなど）では、halt ありでも全角のまま。
  const measure = (sel: string, ch: string) =>
    canvas.locator(sel).evaluate((el, ch) => {
      const scale = el.getBoundingClientRect().width / (el as HTMLElement).offsetWidth;
      const style = getComputedStyle(el);
      const size = parseFloat(style.fontSize) * scale;
      const walker = el.ownerDocument.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      let advance = -1;
      for (let node = walker.nextNode() as Text | null; node && advance < 0; node = walker.nextNode() as Text | null) {
        const at = node.data.indexOf(ch);
        if (at < 0) continue;
        const range = el.ownerDocument.createRange();
        range.setStart(node, at);
        range.setEnd(node, at + 1);
        advance = range.getBoundingClientRect().width / size;
      }
      const probe = el.ownerDocument.createElement("span");
      probe.style.cssText = `position:absolute;visibility:hidden;white-space:pre;font-family:${style.fontFamily};font-weight:${style.fontWeight};font-size:${style.fontSize}`;
      probe.innerHTML = `<span style="font-feature-settings:'halt'">${ch}</span><span>${ch}</span>`;
      el.ownerDocument.documentElement.append(probe);
      const [halted, full] = [...probe.children].map((c) => c.getBoundingClientRect().width / parseFloat(style.fontSize));
      probe.remove();
      return { advance, halted, full, features: style.fontFeatureSettings };
    }, ch);
  let fontHasHalt = false;
  await expect(async () => {
    const comma = await measure(".statement", "、");
    const period = await measure(".statement", "。");
    const dot = await measure(".footnote", "・");
    expect(comma.features).toContain("halt");
    expect(comma.advance).toBeCloseTo(comma.halted, 1);
    expect(period.advance).toBeCloseTo(period.halted, 1);
    // 小さな注記の「・」は全角のまま（詰めると語の区切りが見えにくい）。
    expect(dot.features).not.toContain("halt");
    expect(dot.advance).toBeCloseTo(dot.full, 1);
    fontHasHalt = comma.halted < comma.full - 0.2;
  }).toPass({ timeout: 10_000 });
  if (fontHasHalt) {
    // 各行の字面（句読点は字の左半分）がスライドの中央にそろう（ずれは字の大きさの 1 割まで）。
    const offsets = await canvas.locator(".statement").evaluate((el) => {
      const scale = el.getBoundingClientRect().width / (el as HTMLElement).offsetWidth;
      const size = parseFloat(getComputedStyle(el).fontSize);
      const slide = el.closest("section")!.getBoundingClientRect();
      const node = el.firstChild as Text;
      const range = el.ownerDocument.createRange();
      const lines = new Map<number, { left: number; right: number }>();
      for (let i = 0; i < node.length; i++) {
        range.setStart(node, i);
        range.setEnd(node, i + 1);
        const rect = range.getBoundingClientRect();
        const right = "、。".includes(node.data[i]) ? rect.left + (size / 2) * scale : rect.right;
        const key = Math.round(rect.top / (size * scale));
        const line = lines.get(key);
        lines.set(key, { left: Math.min(line?.left ?? rect.left, rect.left), right: Math.max(line?.right ?? right, right) });
      }
      return [...lines.values()].map((l) => ((l.left + l.right) / 2 - (slide.left + slide.width / 2)) / scale / size);
    });
    expect(offsets.length).toBeGreaterThanOrEqual(2);
    for (const off of offsets) expect(Math.abs(off)).toBeLessThan(0.1);
  }
  // pptx は約物を全角で組むので、言い切りの箱を約物 2 つ（半字ずつ）の分だけ広げる。
  const box = await canvas.locator(".statement").evaluate((el) => {
    const style = getComputedStyle(el);
    const width = (el as HTMLElement).clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
    return { width, size: parseFloat(style.fontSize) };
  });
  const xml = (await exportSlideXmls(page))[0];
  const sp = xml.split("<p:sp>").find((s) => s.includes("初期投資"));
  expect(sp).toBeTruthy();
  const cx = (Number(/<a:ext cx="(\d+)"/.exec(sp!)![1]) / 12192000) * 1280;
  expect(cx).toBeGreaterThanOrEqual(box.width + box.size - 1);
});
