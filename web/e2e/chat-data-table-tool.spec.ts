import { expect, test, type Page } from "@playwright/test";

import { loginViaKeycloak, uniqueName } from "./helpers";

/// チャットの AI がテーブル（台帳）を作る道具（data_table_create・T05・前提: LLM=stub）。
///
/// stub 駆動: `calltool:data_table_create <入力 JSON>` で道具を決定的に呼ぶ。
/// - 承認カードに、テーブル名・列の一覧（表示名・型・必須・選択肢）・状態の進め方を利用者の言葉で出す（内部の
///   キーや JSON を前に出さない）。
/// - 却下すると作られない。承認すると作られ、参照カード（builder_ref の data_table）からデータの画面で開ける。
/// `E2E_SHOTS_DIR` を渡すと PC と電話の幅のスクリーンショットを保存する。

const SHOTS = process.env.E2E_SHOTS_DIR;
const PHONE = { width: 390, height: 844 };

async function ask(page: Page, text: string) {
  const input = page.getByLabel("メッセージを入力");
  await input.fill(text);
  await page.getByRole("button", { name: "送信" }).click();
}

/// 本人に見えるテーブルの中に、その名前のものがあるか（一覧 API・名前で絞る）。
async function tableExists(page: Page, name: string): Promise<boolean> {
  const res = await page.request.get(`/api/data/tables?q=${encodeURIComponent(name)}&limit=50`);
  expect(res.status(), await res.text()).toBe(200);
  const body = (await res.json()) as { items: { name: string }[] };
  return body.items.some((t) => t.name === name);
}

function ledger(name: string) {
  return {
    name,
    columns: [
      { name: "照会番号", key: "inquiry_no", type: "text", required: true, unique: true },
      { name: "取引先", key: "customer", type: "text", required: true },
      { name: "品番", type: "text" },
      { name: "数量", type: "number" },
      { name: "状態", key: "status", type: "select", options: ["確認待ち", "回答可", "差し戻し"] },
    ],
    status: {
      field: "状態",
      transitions: [
        { from: "確認待ち", to: "回答可", who: ["editors"] },
        { from: "確認待ち", to: "差し戻し", who: ["editors"] },
        { from: "差し戻し", to: "確認待ち", who: ["creator"] },
      ],
    },
  };
}

test("テーブルを作る承認カードに列と状態の進め方を出し、却下すると作られない", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const name = uniqueName("見積照会台帳");
  await page.goto("/");
  await ask(page, `calltool:data_table_create ${JSON.stringify(ledger(name))}`);
  const card = page.getByTestId("approval-card");
  await expect(card).toBeVisible({ timeout: 30_000 });
  const summary = card.getByTestId("data-table-summary");
  await expect(summary).toContainText(`テーブル「${name}」を新しく作ります。あなたが持ち主になります。`);
  // 列: 表示名と、型・必須・選択肢を利用者の言葉で（参照名は出さない）。
  const columns = summary.getByRole("region", { name: "列" });
  await expect(columns).toContainText("照会番号文字・必須・重複なし");
  await expect(columns).toContainText("数量数値");
  await expect(columns).toContainText("状態単一選択・選択肢: 確認待ち・回答可・差し戻し");
  await expect(columns).not.toContainText("inquiry_no");
  // 状態の進め方: どこからどこへ・誰が進められるか。
  const flow = summary.getByRole("region", { name: "状態の進め方" });
  await expect(flow).toContainText("状態の列「状態」・最初は「確認待ち」");
  const steps = flow.getByRole("listitem");
  await expect(steps).toHaveCount(3);
  await expect(steps.nth(0)).toContainText("確認待ち");
  await expect(steps.nth(0)).toContainText("回答可：編集できる人みんなが進められる");
  await expect(steps.nth(2)).toContainText("確認待ち：レコードを作った人が進められる");
  if (SHOTS) {
    await card.scrollIntoViewIfNeeded();
    await page.screenshot({ path: `${SHOTS}/data-table-approval-pc.png` });
    await page.setViewportSize(PHONE);
    await card.scrollIntoViewIfNeeded();
    await page.screenshot({ path: `${SHOTS}/data-table-approval-phone.png` });
    await page.setViewportSize({ width: 1280, height: 800 });
  }

  await card.getByRole("button", { name: "却下" }).click();
  await expect(card).toHaveCount(0, { timeout: 30_000 });
  expect(await tableExists(page, name)).toBe(false);
});

test("承認するとテーブルが作られ、参照カードからデータの画面で開ける", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const name = uniqueName("見積照会台帳");
  await page.goto("/");
  await ask(page, `calltool:data_table_create ${JSON.stringify(ledger(name))}`);
  const card = page.getByTestId("approval-card");
  await expect(card).toBeVisible({ timeout: 30_000 });
  await card.getByRole("button", { name: "承認" }).click();

  const ref = page.getByTestId("builder-ref-card");
  await expect(ref).toBeVisible({ timeout: 60_000 });
  await expect(ref).toContainText(name);
  expect(await tableExists(page, name)).toBe(true);
  await ref.getByRole("link", { name: "テーブルを開く" }).click();
  await expect(page).toHaveURL(/\/data\/[0-9a-f-]{36}/);
  await expect(page.getByText(name).first()).toBeVisible({ timeout: 30_000 });
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/data-table-opened-pc.png` });
  // グリッドは canvas で描くので、列の表示名はテーブルの定義で確かめる（内部のキーではなく表示名で作られている）。
  const id = page.url().match(/\/data\/([0-9a-f-]{36})/)?.[1];
  const res = await page.request.get(`/api/data/tables/${id}`);
  expect(res.status(), await res.text()).toBe(200);
  const table = (await res.json()) as { schema: { fields: { key: string; display_name: string }[]; status_field?: string } };
  expect(table.schema.fields.map((f) => f.display_name)).toEqual(["照会番号", "取引先", "品番", "数量", "状態"]);
  expect(table.schema.status_field).toBe("status");
});
