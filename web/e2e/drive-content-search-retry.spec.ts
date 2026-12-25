import { expect, test, type Page, type Route } from "@playwright/test";

import { loginViaKeycloak, uniqueName } from "./helpers";

/// ドライブの本文検索（`POST /search`）が一時的に失敗しても、以後の本文検索を止めない。
///
/// 本文検索の応答は `page.route` で差し替える（RAG の索引作成を待たずに、失敗→復旧の順を作るため）。
/// 名前検索（`GET /nodes?q=`）は実サーバのまま。どのファイル名にも一致しない語で引くので 0 件になる。

/// 本文検索の 1 件の結果（画面が読むのは file_id / file_name / folder_id / content / score だけ）。
function hit(fileName: string, content: string) {
  return {
    chunk_id: "00000000-0000-4000-8000-000000000001",
    file_id: "00000000-0000-4000-8000-000000000002",
    file_name: fileName,
    folder_id: null,
    page: null,
    heading_path: [],
    content,
    parent_content: null,
    score: 0.9,
    rerank_score: 0.9,
    relevance: "high",
    version: 1,
    boxes: [],
  };
}

/// Web の中継が上流に届かないときの 503（`web/src/lib/bff-upstream.ts` と同じ形）。
const UPSTREAM_UNAVAILABLE = {
  status: 503,
  headers: { "retry-after": "5" },
  contentType: "application/json",
  body: JSON.stringify({
    status: 503,
    title: "Service Unavailable",
    code: "upstream_unavailable",
    message: "サーバーに接続できません。少し待ってから再試行してください",
  }),
};

async function openDriveSearch(page: Page) {
  await loginViaKeycloak(page);
  await page.goto("/drive");
  return page.getByPlaceholder("ドライブを検索");
}

test("本文検索が一時的な 503 を返しても、検索語を変えると本文検索をやり直す", async ({ page }) => {
  const fileName = `${uniqueName("議事録")}.txt`;
  const queries: string[] = [];
  await page.route("**/api/search", async (route: Route) => {
    const body = route.request().postDataJSON() as { query: string };
    queries.push(body.query);
    if (queries.length === 1) return route.fulfill(UPSTREAM_UNAVAILABLE);
    return route.fulfill({ json: { results: [hit(fileName, `${body.query} を含む本文`)] } });
  });

  const input = await openDriveSearch(page);
  const first = uniqueName("本文だけ");
  await input.fill(first);

  // 本文は検索できていないので「名前・内容とも一致なし」とは言わない。
  const empty = page.getByText(`「${first}」に名前が一致するファイル・フォルダはありません。`, { exact: false });
  await expect(empty).toBeVisible();
  await expect(empty).toContainText("本文の検索に失敗したため");
  await expect(page.getByText("名前・内容が一致する")).toHaveCount(0);
  expect(queries).toEqual([first]);

  // ページを再読み込みせずに検索語を変えると、本文検索をもう一度送り、本文だけに一致したファイルが出る。
  const second = uniqueName("本文だけ");
  await input.fill(second);
  const contentRows = page.locator('[aria-label="内容が一致した文書"]');
  // 中継の Retry-After（5 秒）が明けるまで待ってから送るので、待ち時間を長めに取る。
  await expect(contentRows.getByText(fileName, { exact: true })).toBeVisible({ timeout: 15_000 });
  await expect(contentRows.getByText(`${second} を含む本文`)).toBeVisible();
  expect(queries).toEqual([first, second]);
  await expect(page.getByText("本文の検索に失敗したため")).toHaveCount(0);
});

test("名前・本文ともに正常に 0 件なら、通常の 0 件表示を出す", async ({ page }) => {
  let calls = 0;
  await page.route("**/api/search", async (route: Route) => {
    calls += 1;
    return route.fulfill({ json: { results: [] } });
  });

  const input = await openDriveSearch(page);
  const q = uniqueName("どこにもない");
  await input.fill(q);
  await expect(page.getByText(`「${q}」に名前・内容が一致するファイル・フォルダはありません。`)).toBeVisible();
  await expect(page.getByText("本文の検索に失敗したため")).toHaveCount(0);
  expect(calls).toBe(1);
});

test("upstream_unavailable 以外のコード付き 503 も一時的な失敗として扱い、次の検索語で再送する", async ({ page }) => {
  const fileName = `${uniqueName("仕様書")}.txt`;
  let calls = 0;
  await page.route("**/api/search", async (route: Route) => {
    calls += 1;
    if (calls === 1) {
      return route.fulfill({
        status: 503,
        contentType: "application/json",
        body: JSON.stringify({ status: 503, title: "Service Unavailable", code: "read_timeout" }),
      });
    }
    return route.fulfill({ json: { results: [hit(fileName, "本文の一致")] } });
  });

  const input = await openDriveSearch(page);
  await input.fill(uniqueName("本文だけ"));
  await expect(page.getByText("本文の検索に失敗したため", { exact: false })).toBeVisible();
  await input.fill(uniqueName("本文だけ"));
  await expect(page.locator('[aria-label="内容が一致した文書"]').getByText(fileName, { exact: true })).toBeVisible();
  expect(calls).toBe(2);
});

test("コード無しの 503 は 60 秒だけ本文検索を控え、過ぎたら次の検索語で再確認する", async ({ page }) => {
  const fileName = `${uniqueName("手順書")}.txt`;
  const queries: string[] = [];
  await page.route("**/api/search", async (route: Route) => {
    const body = route.request().postDataJSON() as { query: string };
    queries.push(body.query);
    if (queries.length === 1) {
      // サーバ自身の 503（RAG の無効設定など）は本文に code を持たない。
      return route.fulfill({ status: 503, json: { status: 503, title: "Service Unavailable" } });
    }
    return route.fulfill({ json: { results: [hit(fileName, "本文の一致")] } });
  });

  await loginViaKeycloak(page);
  // ログインの後で時計を差し替える（Keycloak の画面には影響させない）。
  await page.clock.install();
  await page.goto("/drive");
  const input = page.getByPlaceholder("ドライブを検索");
  /// 入力のデバウンス（300ms）を進めて検索を走らせる。
  const search = async (q: string) => {
    await input.fill(q);
    await page.clock.runFor(400);
  };

  const first = uniqueName("本文だけ");
  await search(first);
  await expect(page.getByText("本文検索は現在利用できないため", { exact: false })).toBeVisible();
  expect(queries).toEqual([first]);

  // 60 秒以内は検索語を変えても送らない（利用不可のまま、名前・内容とも一致なしとは言わない）。
  const second = uniqueName("本文だけ");
  await search(second);
  await expect(page.getByText(`「${second}」に名前が一致するファイル・フォルダはありません。`, { exact: false })).toBeVisible();
  await expect(page.getByText("本文検索は現在利用できないため", { exact: false })).toBeVisible();
  expect(queries).toEqual([first]);

  // 60 秒を過ぎたら、次の検索語で再確認し、本文一致が出る。
  await page.clock.fastForward(60_000);
  const third = uniqueName("本文だけ");
  await search(third);
  await expect(page.locator('[aria-label="内容が一致した文書"]').getByText(fileName, { exact: true })).toBeVisible();
  expect(queries).toEqual([first, third]);
});

test("一時的な 503 の Retry-After が明けるまで、次の検索語の本文検索を遅らせる（捨てない）", async ({ page }) => {
  const fileName = `${uniqueName("計画書")}.txt`;
  const queries: string[] = [];
  await page.route("**/api/search", async (route: Route) => {
    const body = route.request().postDataJSON() as { query: string };
    queries.push(body.query);
    if (queries.length === 1) return route.fulfill(UPSTREAM_UNAVAILABLE);
    return route.fulfill({ json: { results: [hit(fileName, "本文の一致")] } });
  });

  await loginViaKeycloak(page);
  await page.clock.install();
  await page.goto("/drive");
  const input = page.getByPlaceholder("ドライブを検索");

  const first = uniqueName("本文だけ");
  await input.fill(first);
  await page.clock.runFor(400);
  await expect(page.getByText("本文の検索に失敗したため", { exact: false })).toBeVisible();

  // Retry-After（5 秒）の間に検索語を変えても、すぐには送らない。
  const second = uniqueName("本文だけ");
  await input.fill(second);
  await page.clock.runFor(1_000);
  expect(queries).toEqual([first]);

  // 明けたら、変えた検索語で送る。
  await page.clock.runFor(5_000);
  await expect(page.locator('[aria-label="内容が一致した文書"]').getByText(fileName, { exact: true })).toBeVisible();
  expect(queries).toEqual([first, second]);
});

test("検索語を変えたら、前の検索語の本文一致は新しい応答を待つ間も出さない", async ({ page }) => {
  const oldFile = `${uniqueName("古い一致")}.txt`;
  const newFile = `${uniqueName("新しい一致")}.txt`;
  let releaseSecond: () => void = () => {};
  const secondHeld = new Promise<void>((resolve) => (releaseSecond = resolve));
  let calls = 0;
  await page.route("**/api/search", async (route: Route) => {
    calls += 1;
    if (calls === 1) return route.fulfill({ json: { results: [hit(oldFile, "古い本文")] } });
    await secondHeld;
    return route.fulfill({ json: { results: [hit(newFile, "新しい本文")] } });
  });

  const input = await openDriveSearch(page);
  const contentRows = page.locator('[aria-label="内容が一致した文書"]');
  await input.fill(uniqueName("本文だけ"));
  await expect(contentRows.getByText(oldFile, { exact: true })).toBeVisible();

  // 2 回目の応答を止めている間、前の検索語の一致は消えている。
  await input.fill(uniqueName("本文だけ"));
  await expect.poll(() => calls).toBe(2);
  await expect(page.getByText(oldFile, { exact: true })).toHaveCount(0);

  releaseSecond();
  await expect(contentRows.getByText(newFile, { exact: true })).toBeVisible();
  await expect(page.getByText(oldFile, { exact: true })).toHaveCount(0);
});
