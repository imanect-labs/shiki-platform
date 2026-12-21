import { test, expect } from "@playwright/test";

/// ツール実行表示ギャラリー（/reference/tool-activity）の描画検証（issue #386）。
/// 認証・バックエンド・LLM 不要（middleware は /reference を除外）＝ web 単体で回せる。
///
/// **実行中（ローリング）は実チャットでは検証できない**（stub LLM はミリ秒で完了し、
/// 実 LLM はタイミングが非決定的）。固定フィクスチャのギャラリーが唯一の回帰点。
/// `SHOTS_DIR` を渡すと各状態の PNG を保存する。
const SHOTS = process.env.SHOTS_DIR;

/// まとまりの表示が 1 行（ボタン 1 つぶん）に収まっているか。開閉も伸び縮みもしない前提。
async function expectOneLine(cell: import("@playwright/test").Locator) {
  const panel = cell.getByTestId("tool-activity");
  const header = panel.getByRole("button").first();
  const [ph, hh] = await Promise.all([
    panel.evaluate((el) => el.getBoundingClientRect().height),
    header.evaluate((el) => el.getBoundingClientRect().height),
  ]);
  expect(Math.abs(ph - hh)).toBeLessThan(1);
}

test.describe("ツール実行表示ギャラリー", () => {
  test.beforeEach(async ({ page }) => {
    await page.goto("/reference/tool-activity");
  });

  test("実行中は 1 行で、いま実行中の操作と並行の件数を出す", async ({ page }) => {
    const running = page.getByTestId("tool-activity-running");
    await expect(running).toBeVisible();
    // フィクスチャは 5 件（うち 3 件が並行で実行中）。1 行には最新の 1 件と、ほかの件数を出す。
    await expect(running.getByText(/meti\.go\.jp.* を閲覧中/)).toBeVisible();
    await expect(running.getByText("ほか 2 件")).toBeVisible();
    await expectOneLine(running);
    if (SHOTS) await running.screenshot({ path: `${SHOTS}/tool-activity-running.png` });
  });

  test("ステップの合間も 1 行のまま、待ちの文言を出す", async ({ page }) => {
    const between = page.getByTestId("tool-activity-between");
    await expect(between.getByText("次の手順を考えています")).toBeVisible();
    await expectOneLine(between);
    if (SHOTS) await between.screenshot({ path: `${SHOTS}/tool-activity-between.png` });
  });

  test("計画のサブタスクがあればフェーズ行に優先して出る", async ({ page }) => {
    const withPlan = page.getByTestId("tool-activity-running-with-plan");
    await expect(withPlan.getByText("市場規模と成長率を調べています")).toBeVisible();
  });

  test("完了後は 1 行要約（件数と内訳）のまま、押すと全件・並行・成否・結果要約を出す", async ({ page }) => {
    const done = page.getByTestId("tool-activity-done");
    // 完了後も 1 行（件数と内訳）。往復する回答でまとまりごとに行が並ぶので、ここが伸びると
    // 回答が縦に長くなる。
    await expect(done.getByText("5 件の操作")).toBeVisible();
    await expect(done.getByText(/web 3/)).toBeVisible();
    await expectOneLine(done);
    await expect(done.getByText("並行して 2 件")).toHaveCount(0);
    if (SHOTS) await done.screenshot({ path: `${SHOTS}/tool-activity-open.png` });

    // ヘッダを押すと全件のタイムラインになる（**自動では開閉しない**）。
    await done.getByRole("button").first().click();
    // 同一ステップの並列実行がまとまって見える（backend の tool_call.step 由来）。
    await expect(done.getByText("並行して 2 件")).toBeVisible();
    // 対象込みの具体ラベル（URL・ファイル名）。
    await expect(done.getByText(/nikkei\.com\/article\/.* を閲覧しました/)).toBeVisible();
    await expect(done.getByText("notes.md に書き込みました")).toBeVisible();
    // 失敗は成功と区別され、完了形にしない（#358/#386）。
    await expect(done.getByText(/example\.invalid.* を閲覧できませんでした/)).toBeVisible();
    // ツール結果の要約が出る（office 編集の適用件数・保存版など・#358）。
    await expect(done.getByText(/1\/1 件適用・新バージョン v12/)).toBeVisible();
    if (SHOTS) await done.screenshot({ path: `${SHOTS}/tool-activity-expanded.png` });
  });

  test("委譲は同一ステップの並行としてまとまり、展開で担当範囲を出す", async ({ page }) => {
    const delegation = page.getByTestId("tool-activity-delegation");
    await expect(delegation.getByText("3 件の操作")).toBeVisible();
    await delegation.getByRole("button").first().click();
    // 同一ステップの 3 体＝並行（子の生イベントは親へ流れないので、詳細はこの要約だけ）。
    await expect(delegation.getByText("並行して 3 件")).toBeVisible();
    await expect(delegation.getByText(/「.*国内 SaaS 市場規模.*」を調査しました/)).toBeVisible();
    await expect(delegation.getByText(/担当範囲: 北米・欧州・2024〜2026/)).toBeVisible();
    await expect(delegation.getByText(/5 ステップ・ツール 7 回/)).toBeVisible();
    // 予算で止まった体は失敗として区別する（完了形にしない）。
    await expect(delegation.getByText(/を調査できませんでした/)).toBeVisible();
    if (SHOTS) await delegation.screenshot({ path: `${SHOTS}/tool-activity-delegation.png` });
  });

  test("コード実行の行を押すと、実行したコードと記録された出力を開ける", async ({ page }) => {
    const cell = page.getByTestId("tool-activity-code-runs");
    await cell.getByRole("button").first().click();
    const expanded = cell.getByTestId("tool-activity-expanded");
    // 開けるのは結果の本文が届いた 4 行（成功・失敗・shell・却下）。実行中と、本文が空の行（共有の相手が
    // 見る形）は押し先にならない。
    const rows = cell.getByTestId("code-run-open");
    await expect(rows).toHaveCount(4);
    await expect(expanded.getByText("コードを実行中")).toBeVisible();
    const dialog = page.getByTestId("code-run-dialog");

    // 成功: 行の要約（160 文字）より後ろにある出力の末尾まで、加工せずに見える。
    await rows.nth(0).click();
    await expect(dialog).toBeVisible();
    await expect(dialog.getByTestId("code-run-source")).toContainText("df[\"前月比\"] = df[\"売上\"].pct_change()");
    const output = dialog.getByTestId("code-run-output").locator("pre");
    const text = await output.textContent();
    expect(text?.length ?? 0).toBeGreaterThan(300);
    expect(text?.endsWith("合計: 1662（末尾の目印）")).toBe(true);
    await expect(dialog.getByTestId("code-run-description")).toContainText("会話に記録された出力");
    await expect(dialog.getByText("出力（エラー）")).toHaveCount(0);
    // 長い行は折り返し、ダイアログの中に収まる（横スクロールの先に隠れない）。
    const [sw, cw] = await output.evaluate((el) => [el.scrollWidth, el.clientWidth]);
    expect(sw).toBeLessThanOrEqual(cw);
    if (SHOTS) await dialog.screenshot({ path: `${SHOTS}/code-run-dialog.png` });
    // Esc で閉じ、押した行へフォーカスが戻る。
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    await expect(rows.nth(0)).toBeFocused();

    // 失敗: エラーと分かる見出しで、トレースバックの全文を出す。キーボード（Enter）でも開ける。
    await rows.nth(1).focus();
    await page.keyboard.press("Enter");
    await expect(dialog.getByText("出力（エラー）")).toBeVisible();
    await expect(dialog.getByTestId("code-run-output")).toContainText("FileNotFoundError");
    await expect(dialog.getByTestId("code-run-description")).toContainText("実行に失敗しました");
    // 出力に却下の定型文が混ざっていても、却下（未実行）とは出さない。
    await expect(dialog.getByTestId("code-run-description")).not.toContainText("実行していません");
    await expect(expanded.getByText("コードを実行できませんでした")).toBeVisible();
    if (SHOTS) await dialog.screenshot({ path: `${SHOTS}/code-run-dialog-failed.png` });
    await page.keyboard.press("Escape");

    // shell: コマンドと出力。
    await rows.nth(2).click();
    await expect(dialog.getByTestId("code-run-source")).toContainText("wc -l report.csv");
    await expect(dialog.getByTestId("code-run-output")).toContainText("1024 report.csv");
    await page.keyboard.press("Escape");

    // 却下: 実行していないと分かる文言で、実行済み・エラーとは出さない。
    await rows.nth(3).click();
    await expect(dialog.getByTestId("code-run-description")).toContainText("実行していません");
    await expect(dialog.getByText("コマンド（未実行）")).toBeVisible();
    await expect(dialog.getByText("出力（エラー）")).toHaveCount(0);
    await page.keyboard.press("Escape");
  });

  test("コード実行以外の行は押し先にならない", async ({ page }) => {
    const done = page.getByTestId("tool-activity-done");
    await done.getByRole("button").first().click();
    await expect(done.getByTestId("tool-activity-expanded")).toBeVisible();
    await expect(done.getByTestId("code-run-open")).toHaveCount(0);
  });

  test("全ツール語彙に日本語ラベルがある（生の英識別子を出さない）", async ({ page }) => {
    const vocab = page.getByTestId("tool-activity-vocab");
    await vocab.getByRole("button").first().click();
    // 語彙の網羅自体は Record<ToolName, …> が型で保証する。ここでは
    // 「ツール名がそのまま出ていない」ことを代表例で確認する。
    for (const raw of ["office.live_edit", "save_document", "csv.query", "doc_search"]) {
      await expect(vocab.getByText(raw, { exact: false })).toHaveCount(0);
    }
    await expect(vocab.getByText("Office ファイルをライブ編集しました")).toBeVisible();
    await expect(vocab.getByText("「報告書」を Word で作成しました")).toBeVisible();
    if (SHOTS) await vocab.screenshot({ path: `${SHOTS}/tool-activity-vocab.png` });
  });
});
