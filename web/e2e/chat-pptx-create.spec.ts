import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";

import { expect, test, type Page } from "@playwright/test";

import { loginViaKeycloak, uniqueName } from "./helpers";

/// 見本の pptx から作る（pptx.create）の通し（前提: LLM=stub）。
///
/// ingestion-worker と SQL のランナーが要るため、既定の CI では動かない。PPTX_E2E=1 で動かす
/// （承認の画面そのものは pptx-approval.spec.ts が CI で確かめる）。
test.skip(process.env.PPTX_E2E !== "1", "PPTX_E2E=1 のときのみ実行（ingestion-worker が必要）");

const SAMPLES = join(__dirname, "../../eval/pptx-template/samples");
const PPTX = "application/vnd.openxmlformats-officedocument.presentationml.presentation";

async function api<T>(page: Page, method: string, path: string, data?: unknown): Promise<T> {
  const csrf = (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
  const res = await page.request.fetch(`/api${path}`, { method, data, headers: { "X-CSRF-Token": csrf } });
  expect(res.ok(), `${method} ${path} → ${res.status()} ${await res.text()}`).toBe(true);
  return (await res.json()) as T;
}

async function put(page: Page, parent: string, name: string, body: Buffer, type: string): Promise<string> {
  const ticket = await api<{ upload_id: string; upload_url: string }>(page, "POST", "/files", {
    parent_id: parent,
    name,
    content_type: type,
    size: body.length,
    sha256: createHash("sha256").update(body).digest("hex"),
    target_node_id: null,
    base_version: null,
  });
  const sent = await page.request.put(ticket.upload_url, { headers: { "content-type": type }, data: body });
  expect(sent.ok()).toBe(true);
  return (await api<{ id: string }>(page, "POST", `/files/${ticket.upload_id}/finalize`)).id;
}

async function names(page: Page, folder: string): Promise<string[]> {
  const got = await api<{ items: { name: string }[] }>(page, "GET", `/nodes?parent_id=${folder}&limit=100`);
  return got.items.map((i) => i.name).sort();
}

test("検査に落ちた回は承認を求めず、通った中身だけを承認して 1 つのファイルを作る", async ({ page }) => {
  test.setTimeout(240_000);
  await loginViaKeycloak(page);
  const folder = (await api<{ id: string }>(page, "POST", "/folders", { name: uniqueName("見本から作る"), parent_id: null })).id;
  const template = await put(page, folder, "見本.pptx", readFileSync(join(SAMPLES, "product-wide.pptx")), PPTX);
  const data = await put(page, folder, "一覧.csv", readFileSync(join(SAMPLES, "product.csv")), "text/csv");
  const where = `FROM data WHERE "商品名" = 'たためる買い物かご'`;
  const input = (lead: string) => ({
    template_id: template,
    page: 1,
    name: "買い物かご",
    parent_id: folder,
    texts: [
      { slot: "ひとこと", text: lead },
      { slot: "特長", text: "たたむと厚さ4センチ\n耐える重さは10キロ" },
    ],
    data: {
      node_id: data,
      values_sql: `SELECT "商品名", count(*) AS "種類の数", min("価格") AS "価格の下限" ${where} GROUP BY "商品名"`,
      tables: [{ slot: "品ぞろえ", sql: `SELECT "色", "大きさ", "価格" || '円', "発売日" ${where} ORDER BY "価格"` }],
    },
  });
  // 入力欄は記号を Markdown としてエスケープし、SQL の入った JSON が崩れる。送る直前の本文で置き換える。
  let command = "";
  await page.route(/\/api\/threads\/[^/]+\/messages$/, async (route) => {
    const body = route.request().postData();
    if (route.request().method() !== "POST" || !body) return route.fallback();
    await route.continue({ postData: body.replace("見本から作って", () => JSON.stringify(command).slice(1, -1)) });
  });
  const ask = async (lead: string) => {
    command = `calltool:pptx.create ${JSON.stringify(input(lead))}`;
    await page.goto("/");
    await page.getByLabel("メッセージを入力").fill("見本から作って");
    await page.getByRole("button", { name: "送信" }).click();
  };
  const card = page.getByTestId("approval-card");
  const before = ["一覧.csv", "見本.pptx"];

  // 長すぎる文: 承認の画面は出ず、ファイルもできない。
  await ask("持ち歩ける買い物かご。".repeat(10));
  await expect(page.getByText("回答:").first()).toBeVisible({ timeout: 60_000 });
  await expect(card).toHaveCount(0);
  const thread = page.url().match(/\/c\/([0-9a-f-]+)/)?.[1];
  await expect
    .poll(async () => JSON.stringify(await api<unknown>(page, "GET", `/threads/${thread}/messages`)), { timeout: 30_000 })
    .toMatch(/文の枠「ひとこと」に入りません。.*max_chars/);
  expect(await names(page, folder)).toEqual(before);

  // 断ると、何も残らない。
  await ask("たたんで持ち歩ける");
  await expect(card).toBeVisible({ timeout: 60_000 });
  await expect(card.getByTestId("pptx-table").getByRole("columnheader").first()).toHaveText("色");
  await expect(card.getByTestId("pptx-data-values")).toContainText("1600");
  expect(await names(page, folder)).toEqual(before);
  await card.getByRole("button", { name: "却下" }).click();
  await expect(card).toHaveCount(0, { timeout: 60_000 });
  expect(await names(page, folder)).toEqual(before);

  // 承認すると、新しいファイルが 1 つできて、カードが出る（画面は勝手に移らない）。
  await ask("たたんで持ち歩ける");
  await expect(card).toBeVisible({ timeout: 60_000 });
  await card.getByRole("button", { name: "承認して続行" }).click();
  const made = page.getByTestId("document-ref-card");
  await expect(made).toContainText("買い物かご.pptx", { timeout: 60_000 });
  await expect(made.getByRole("link", { name: "買い物かご.pptxを開く" })).toHaveAttribute("href", /\/office\//);
  expect(await names(page, folder)).toEqual([...before, "買い物かご.pptx"].sort());
  expect(page.url()).toContain("/c/");

  // オートの会話でも、承認を押すまでファイルはできない（資料の値を別のフォルダへ書き写しうるため）。
  const auto = page.url().match(/\/c\/([0-9a-f-]+)/)?.[1];
  await api(page, "PUT", `/threads/${auto}/autonomous-mode`, { mode: "auto" });
  await page.reload();
  command = `calltool:pptx.create ${JSON.stringify({ ...input("たたんで持ち歩ける"), name: "オート" })}`;
  await page.getByLabel("メッセージを入力").fill("見本から作って");
  await page.getByRole("button", { name: "送信" }).click();
  await expect(card).toBeVisible({ timeout: 60_000 });
  expect(await names(page, folder)).not.toContain("オート.pptx");
  await card.getByRole("button", { name: "承認して続行" }).click();
  await expect.poll(() => names(page, folder), { timeout: 60_000 }).toContain("オート.pptx");
});
