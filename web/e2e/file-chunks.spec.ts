import { expect, test, type Page } from "@playwright/test";

import { loginViaKeycloak, uniqueName } from "./helpers";

/// ファイルの「解析の結果」画面（#44）: 区切りの一覧と解析の出来の警告。
///
/// CI の E2E は検索（RAG）を切って動き、チャンク一覧 API は 503 を返す。画面の流れを確かめるため、
/// チャンク一覧の応答だけを page.route で差し替える（認可・窓・本文の切り詰めは Rust の結合テスト
/// `crates/api/tests/http/doc_chunks.rs` で確かめている）。ファイルそのもの（ドライブ・メタデータ）は実物。

type Chunk = {
  ordinal: number;
  id: string;
  parent_id: string | null;
  kind: "parent" | "leaf" | "table";
  page: number | null;
  heading_path: string[];
  content: string;
  char_count: number;
  content_offset: number;
  content_truncated: boolean;
};

const uuid = (n: number) => `00000000-0000-4000-8000-${n.toString().padStart(12, "0")}`;

function chunk(ordinal: number, kind: Chunk["kind"], content: string, extra: Partial<Chunk> = {}): Chunk {
  return {
    ordinal,
    id: uuid(ordinal + 1),
    parent_id: null,
    kind,
    page: 1,
    heading_path: [],
    content,
    char_count: Array.from(content).length,
    content_offset: 0,
    content_truncated: false,
    ...extra,
  };
}

const QUALITY = {
  metrics: {
    parse: {
      parser: "docling",
      fallback: "none",
      page_count: 3,
      pages_with_text: 3,
      ocr_page_ratio: 0,
      ocr_confidence: null,
      table_count: 2,
      table_cell_count: 12,
      tables_without_cells: 1,
      heading_count: 2,
      heading_levels: { "1": 1, "2": 1 },
      replacement_char_ratio: 0,
    },
    chunks: { count: 3, p50: 40, p90: 80, max: 90, short_ratio: 0, long_ratio: 0, long_threshold: 1800, table_count: 2 },
  },
  signals: ["table_structure_lost"],
};

const FIRST_PAGE = {
  chunks: [
    chunk(0, "parent", "第1章 料金 の文脈（親）", { heading_path: ["第1章 料金"] }),
    chunk(1, "leaf", "基本料金は月額 1,000 円です。", { parent_id: uuid(1), heading_path: ["第1章 料金", "1.1 基本料金"] }),
    chunk(2, "table", "| プラン | 月額 |\n| --- | --- |\n| 標準 | 1,000 円 |", {
      page: 2,
      heading_path: ["第1章 料金", "1.2 料金表"],
    }),
  ],
  next_from: 3,
  quality: QUALITY,
  skipped: null,
};

const SECOND_PAGE = {
  chunks: [chunk(3, "leaf", "解約は前月末までに申し出てください。", { page: 3, heading_path: ["第2章 解約"] })],
  next_from: null,
  quality: QUALITY,
  skipped: null,
};

/// チャンク一覧 API の応答を差し替える。`respond` は from（窓の先頭）ごとに応答を返す。
async function mockChunks(page: Page, fileId: string, respond: (from: number) => { status: number; body: unknown }) {
  await page.route(new RegExp(`/api/files/${fileId}/versions/\\d+/chunks`), async (route) => {
    const from = Number(new URL(route.request().url()).searchParams.get("from") ?? "0");
    const { status, body } = respond(from);
    await route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });
  });
}

/// ドライブに .txt を上げ、確定したノードの ID を返す（ルートが 50 件を超えても探せるよう確定を待つ）。
async function uploadText(page: Page, fileName: string): Promise<string> {
  await page.goto("/drive");
  const finalized = page.waitForResponse(
    async (r) =>
      /\/files\/[^/]+\/finalize$/.test(new URL(r.url()).pathname) &&
      r.request().method() === "POST" &&
      (await r.json().catch(() => null))?.name === fileName,
    { timeout: 20_000 },
  );
  await page.locator('input[type="file"][multiple]').setInputFiles({
    name: fileName,
    mimeType: "text/plain",
    buffer: Buffer.from("基本料金は月額 1,000 円です。\n"),
  });
  const res = await finalized;
  expect(res.ok()).toBe(true);
  return ((await res.json()) as { id: string }).id;
}

test("ドライブの操作メニューから解析の結果を開き、区切りの一覧と表の警告が出る", async ({ page }) => {
  await loginViaKeycloak(page);
  const fileName = `${uniqueName("解析結果")}.txt`;
  const fileId = await uploadText(page, fileName);
  await mockChunks(page, fileId, (from) => ({ status: 200, body: from === 0 ? FIRST_PAGE : SECOND_PAGE }));

  // 一覧はアップロード直後の再取得で揺れるため、検索で絞ってから行の操作メニューを開く。
  await page.getByPlaceholder("ドライブを検索").fill(fileName);
  await expect(page.getByText(fileName, { exact: true }).first()).toBeVisible({ timeout: 10_000 });
  // 本文検索の結果が遅れて届くと行が差し替わり、開いたメニューごと消えることがある（slides.spec と同じ）。
  // 遷移しなければメニューを開き直す。
  const target = new RegExp(`/file/${fileId}/chunks$`);
  for (let i = 0; i < 3 && !target.test(page.url()); i++) {
    await page.getByRole("button", { name: `「${fileName}」の操作` }).first().click();
    await page
      .getByRole("menuitem", { name: "解析の結果" })
      .click({ timeout: 5_000 })
      .catch(() => page.keyboard.press("Escape"));
    await page.waitForURL(target, { timeout: 5_000 }).catch(() => {});
  }
  await expect(page).toHaveURL(target);

  // 解析の出来: 利用者向けの言葉と根拠の数値。
  const warnings = page.getByTestId("analysis-warnings");
  await expect(warnings.getByText("表の構造が失われた可能性があります")).toBeVisible({ timeout: 20_000 });
  await expect(warnings.getByText(/2 個の表のうち 1 個で、セルを読み取れませんでした/)).toBeVisible();

  // 区切りの一覧: 表チャンクのページ・見出しの文脈・本文。
  const list = page.getByTestId("chunk-list");
  const table = list.locator('[data-kind="table"]');
  await expect(table.getByText("2 ページ")).toBeVisible();
  await expect(table.getByTestId("chunk-headings")).toContainText("1.2 料金表");
  await expect(table).toContainText("| 標準 | 1,000 円 |");

  // 続きの窓は末尾が見えると読み足す（ボタンでも読める）。最後まで読むと終わりの表示。
  const more = page.getByRole("button", { name: "続きを読み込む" });
  if (await more.isVisible()) await more.click().catch(() => {});
  await expect(list.getByText("解約は前月末までに申し出てください。")).toBeVisible();
  await expect(page.getByText("最後の区切りまで表示しました")).toBeVisible();
  // 既定では前後の文脈用のまとまり（parent）を隠し、本文と表だけを出す。
  await expect(list.getByTestId("chunk-item")).toHaveCount(3);
  await expect(list.locator('[data-kind="parent"]')).toHaveCount(0);

  // 文脈用のまとまりも出せる。
  await page.getByTestId("analysis-show-context").click();
  await expect(list.locator('[data-kind="parent"]')).toHaveCount(1);
});

test("解析の結果: 対象外の形式・解析前・エラー・開けないファイルの表示", async ({ page }) => {
  await loginViaKeycloak(page);
  const fileId = await uploadText(page, `${uniqueName("解析状態")}.txt`);
  const empty = (skipped: string | null, quality: unknown = null) => ({
    status: 200,
    body: { chunks: [], next_from: null, quality, skipped },
  });

  let respond: () => { status: number; body: unknown } = () => empty("unsupported_type");
  await mockChunks(page, fileId, () => respond());
  const url = `/file/${fileId}/chunks`;

  await page.goto(url);
  await expect(page.getByText("この形式のファイルは解析の対象外です")).toBeVisible({ timeout: 20_000 });

  // 解析前: 読み込み直すと、解析が終わっていれば一覧が出る。
  respond = () => empty(null);
  await page.goto(url);
  await expect(page.getByText("まだ解析が終わっていません")).toBeVisible({ timeout: 20_000 });
  respond = () => ({ status: 200, body: { ...SECOND_PAGE, quality: { metrics: QUALITY.metrics, signals: [] } } });
  await page.getByTestId("analysis-reload").click();
  await expect(page.getByTestId("analysis-quality-ok")).toBeVisible();
  await expect(page.getByTestId("chunk-item")).toHaveCount(1);

  // サーバのエラーは再試行できる。
  respond = () => ({ status: 500, body: { status: 500, title: "Internal Server Error" } });
  await page.goto(url);
  await expect(page.getByText("解析の結果を読み込めませんでした")).toBeVisible({ timeout: 20_000 });
  respond = () => empty("too_large");
  await page.getByTestId("analysis-retry").click();
  await expect(page.getByText("ファイルが大きすぎるため解析していません")).toBeVisible();

  // 区切りが 0 件でも、品質の信号があれば警告を出す（文字が取れない・代わりの解析など）。
  respond = () => empty(null, { metrics: QUALITY.metrics, signals: ["no_text_pages", "fallback"] });
  await page.goto(url);
  await expect(page.getByText("本文を取り出せませんでした")).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("analysis-warnings").locator("[data-signal]")).toHaveCount(2);
  await expect(page.getByText("通常の方法で解析できませんでした")).toBeVisible();

  // 続きの読み込みで読めなくなった（共有の解除など）ら、取得済みの本文も消して「開けません」にする。
  await mockChunks(page, fileId, (from) =>
    from === 0 ? { status: 200, body: FIRST_PAGE } : { status: 404, body: { status: 404, title: "Not Found" } },
  );
  await page.goto(url);
  await expect(page.getByText("このファイルの解析の結果は開けません")).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText("基本料金は月額 1,000 円です。")).toHaveCount(0);
  await page.unroute(new RegExp(`/api/files/${fileId}/versions/\\d+/chunks`));
  await mockChunks(page, fileId, () => respond());


  respond = () => ({ status: 503, body: { status: 503, title: "Service Unavailable" } });
  await page.goto(url);
  await expect(page.getByText("文書の検索が無効になっています")).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("analysis-retry")).toHaveCount(0);

  // 存在しない（読めない）ファイルは開けない旨とドライブへの導線（API は差し替えない）。
  await page.goto(`/file/${uuid(999)}/chunks`);
  await expect(page.getByText("このファイルの解析の結果は開けません")).toBeVisible({ timeout: 20_000 });
  await expect(page.getByRole("link", { name: "ドライブへ戻る" })).toBeVisible();

  // ファイル情報の取得がサーバのエラー（5xx）なら、権限エラーと分けて再試行できる。
  let nodeFails = true;
  await page.route(new RegExp(`/api/files/${fileId}$`), async (route) => {
    if (nodeFails) {
      await route.fulfill({ status: 502, contentType: "application/json", body: '{"status":502,"title":"Bad Gateway"}' });
    } else {
      await route.continue();
    }
  });
  respond = () => empty("unsupported_type");
  await page.goto(url);
  await expect(page.getByText("解析の結果を読み込めませんでした")).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText("このファイルの解析の結果は開けません")).toHaveCount(0);
  nodeFails = false;
  await page.getByTestId("analysis-retry").click();
  await expect(page.getByText("この形式のファイルは解析の対象外です")).toBeVisible();
});

test("解析の結果: 長い本文の続きは、表示を切り替えても二重に足さない", async ({ page }) => {
  await loginViaKeycloak(page);
  const fileId = await uploadText(page, `${uniqueName("解析続き")}.txt`);
  const head = "前半".repeat(400);
  const tail = "後半の本文です。";
  const truncated = {
    ...chunk(0, "parent", head, { char_count: Array.from(head + tail).length, content_truncated: true }),
  };
  let restCalls = 0;
  await page.route(new RegExp(`/api/files/${fileId}/versions/\\d+/chunks`), async (route) => {
    const q = new URL(route.request().url()).searchParams;
    if (q.get("content_offset")) {
      restCalls += 1;
      // 応答を遅らせ、その間に表示を切り替えて「続き」を押し直せるようにする。
      await new Promise((r) => setTimeout(r, 1_500));
      const body = {
        chunks: [{ ...truncated, content: tail, content_offset: Number(q.get("content_offset")), content_truncated: false }],
        next_from: null,
        quality: null,
        skipped: null,
      };
      return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(body) });
    }
    const body = { chunks: [truncated, chunk(1, "leaf", "本文。", { parent_id: uuid(1) })], next_from: null, quality: null, skipped: null };
    return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(body) });
  });

  await page.goto(`/file/${fileId}/chunks`);
  await page.getByTestId("analysis-show-context").click();
  const parent = page.locator('[data-kind="parent"]');
  await parent.getByRole("button", { name: "全文を表示" }).click();
  await parent.getByRole("button", { name: "本文の続きを読み込む" }).click();
  // 読み込み中に文脈を隠して出し直すと項目が作り直される。もう一度押しても二重に読まない。
  await page.getByTestId("analysis-show-context").click();
  await page.getByTestId("analysis-show-context").click();
  const again = page.locator('[data-kind="parent"]');
  await again.getByRole("button", { name: "全文を表示" }).click();
  const button = again.getByRole("button", { name: "本文の続きを読み込む" });
  if (await button.isVisible()) await button.click();
  await expect(again).toContainText(tail, { timeout: 10_000 });
  await expect(again.getByRole("button", { name: "本文の続きを読み込む" })).toHaveCount(0);
  const text = (await again.textContent()) ?? "";
  expect(text.split(tail).length - 1).toBe(1);
  expect(restCalls).toBe(1);
});
