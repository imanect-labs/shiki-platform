import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import { expect, test, type Page } from "@playwright/test";

import { curlExample, nodeExample, SECRET_ENV } from "../src/components/workflow/editor/config-panel/webhook-examples";
import { cleanupQueue, loginViaKeycloak, removeWorkflowApi, uniqueName } from "./helpers";

/// Webhook の受信で起動するトリガの e2e（engine.md §5.7・GAP-21・#1474）:
/// - 管理画面の停止スイッチ（既定オフ）。オフの間、エディタは理由を出して URL を発行させない。
/// - エディタで URL を発行すると鍵を一度だけ見せ、きっかけの `scope.webhook` に入る。同意の画面は外部から起動することを言う。
/// - 画面の署名の例（curl・Node.js）をそのまま流すと run が 1 本起き（同じ冪等キーの 2 回目は重複）、最近の受信に出る。
/// - 鍵の作り直しは前の鍵の猶予を出し、URL の作り直しで前の URL は 404 になる。
/// 前提: shiki-server が hooks リスナ（SHIKI__GATEWAY__HOOKS_PORT=8092・docker-compose.ci.yml）と workflow を有効にしている。
/// 実行の環境に bash・curl・openssl・node が要る（署名の例をそのまま流す）。

const cleanup = cleanupQueue();
test.afterEach(() => cleanup.run());

async function csrfHeaders(page: Page): Promise<Record<string, string>> {
  const csrf = (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
  return { "x-csrf-token": csrf, "content-type": "application/json" };
}

type Settings = { enabled: boolean; available: boolean };

async function webhookSettings(page: Page): Promise<Settings> {
  const res = await page.request.get("/api/org-admin/workflow-webhook");
  expect(res.ok(), await res.text()).toBeTruthy();
  return (await res.json()) as Settings;
}

async function setWebhookEnabled(page: Page, enabled: boolean): Promise<void> {
  const res = await page.request.put("/api/org-admin/workflow-webhook", {
    headers: await csrfHeaders(page),
    data: { enabled },
  });
  expect(res.ok(), await res.text()).toBeTruthy();
}

/// 画面の署名の例を、鍵を環境変数に入れて流す（例は鍵を埋め込まない）。出力の最後の行を返す。
function runExample(kind: "curl" | "node", url: string, secret: string): string {
  const dir = mkdtempSync(path.join(tmpdir(), "shiki-webhook-"));
  try {
    // 色付けを切る（Playwright が FORCE_COLOR を渡すと、Node の console.log が値に色の制御文字を混ぜる）。
    const env: NodeJS.ProcessEnv = { ...process.env, NO_COLOR: "1", [SECRET_ENV]: secret };
    delete env.FORCE_COLOR;
    if (kind === "curl") {
      const file = path.join(dir, "send.sh");
      writeFileSync(file, `set -euo pipefail\n${curlExample(url)} -sS -w '\\n%{http_code}'\n`);
      return execFileSync("bash", [file], { env, encoding: "utf8" }).trim();
    }
    const file = path.join(dir, "send.mjs");
    writeFileSync(file, nodeExample(url));
    return execFileSync(process.execPath, [file], { env, encoding: "utf8" }).trim();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("Webhook: 停止スイッチ → URL の発行 → 同意 → 署名の例で起動 → 作り直し（GAP-21）", async ({ page }) => {
  test.setTimeout(240_000);
  await loginViaKeycloak(page);
  const before = await webhookSettings(page);
  if (!before.available) {
    // CI（docker-compose.ci.yml）では必ず受ける。ローカルで hooks を立てていなければ、理由を言って見送る。
    test.skip(!process.env.CI, "hooks リスナが無い（SHIKI__GATEWAY__HOOKS_PORT を設定していない）");
    throw new Error("CI の compose で hooks リスナが立っていません（docker-compose.ci.yml）");
  }
  // テナントの設定を元に戻す（ほかの spec に残さない）。
  cleanup.add(() => setWebhookEnabled(page, before.enabled));
  await setWebhookEnabled(page, false);

  const name = uniqueName("webhook-e2e");
  const created = await page.request.post("/api/workflows", {
    headers: await csrfHeaders(page),
    data: {
      ir: {
        ir_version: 1,
        name,
        display_name: name,
        triggers: [{ kind: "interactive" }],
        nodes: [
          {
            id: "pick",
            type: "script.run",
            label: "受信を受け取る",
            params: { source: { inline: "function main(input) { return { message: input.body.message }; }" } },
          },
        ],
        edges: [],
      },
    },
  });
  expect(created.ok(), await created.text()).toBeTruthy();
  const id = ((await created.json()) as { id: string }).id;
  cleanup.add(() => removeWorkflowApi(page, id));

  // きっかけを「Webhook を受けたとき」にする。テナントが止めている間は発行できない。
  await page.goto(`/workflows/${id}`);
  const canvas = page.locator(".react-flow");
  await canvas.getByText("手動で実行").first().click();
  const panel = page.getByRole("complementary", { name: "きっかけの設定" });
  await panel.getByRole("combobox", { name: "きっかけの種類" }).click();
  await page.getByRole("option", { name: "できごとが起きたとき" }).click();
  await panel.getByRole("combobox", { name: "できごと" }).click();
  await page.getByRole("option", { name: "Webhook を受けたとき" }).click();
  await expect(panel.getByTestId("webhook-disabled")).toContainText("管理者が Webhook を止めています");
  await expect(panel.getByRole("button", { name: "URL を発行" })).toBeDisabled();

  // 管理画面（別のタブ）で許可する（切り替えたらすぐ保存・監査に残る）。エディタの編集はそのまま。
  const admin = await page.context().newPage();
  await admin.goto("/admin/workflows/settings");
  const toggle = admin.getByRole("switch", { name: "Webhook を許可する" });
  await expect(toggle).not.toBeChecked();
  await toggle.click();
  await expect(admin.getByText("Webhook を許可しました").first()).toBeVisible();
  await expect(toggle).toBeChecked();
  await admin.close();
  expect((await webhookSettings(page)).enabled).toBe(true);

  // きっかけの設定を開き直すと発行できる。鍵は今だけ見せる。
  await canvas.getByText("受信を受け取る").first().click();
  await canvas.getByText("Webhook を受けたとき").first().click();
  await expect(panel.getByTestId("webhook-disabled")).toHaveCount(0);
  await panel.getByRole("button", { name: "URL を発行" }).click();
  const url = await panel.getByTestId("webhook-url").inputValue();
  expect(url).toMatch(/^http:\/\/localhost:8092\/w\/[A-Za-z0-9_-]{43}$/);
  const secret = await panel.getByTestId("webhook-secret").inputValue();
  expect(secret).toMatch(/^whsec_[A-Za-z0-9_-]{43}$/);
  await expect(panel.getByTestId("webhook-secret-revealed")).toContainText("今だけ表示します");

  await page.getByRole("button", { name: "保存", exact: true }).click();
  await expect(page.getByText(/保存しました/).first()).toBeVisible({ timeout: 15_000 });
  const ir = ((await (await page.request.get(`/api/workflows/${id}`)).json()) as {
    ir: { triggers: { kind: string; source?: string; scope?: { webhook?: string } }[] };
  }).ir;
  expect(ir.triggers).toHaveLength(1);
  expect(ir.triggers[0]).toMatchObject({ kind: "event", source: "webhook.received" });
  const webhookId = ir.triggers[0].scope?.webhook ?? "";
  expect(webhookId).toMatch(/^[0-9a-f-]{36}$/);

  // 開き直すと鍵は見えない（発行と作り直しのときだけ）。
  await page.reload();
  await canvas.getByText("Webhook を受けたとき").first().click();
  await expect(panel.getByTestId("webhook-url")).toHaveValue(url);
  await expect(panel.getByTestId("webhook-secret")).toHaveCount(0);

  // 同意の画面は、外部から呼び出されて起動することを言う（§5.7.6）。
  await page.getByRole("button", { name: "自動実行を有効化" }).click();
  const dialog = page.locator('[role="dialog"]');
  await expect(dialog.getByTestId("enable-webhook-note")).toContainText("外部から呼び出されて起動します");
  await dialog.getByRole("button", { name: "同意してオンにする" }).click();
  await expect(page.getByText(/自動実行をオンにしました/).first()).toBeVisible({ timeout: 15_000 });

  // 画面の署名の例をそのまま流す。同じ冪等キーの 2 回目（Node.js）は重複として受け、run は増えない。
  const curlOut = runExample("curl", url, secret).split("\n");
  expect(curlOut.at(-1)).toBe("202");
  const first = JSON.parse(curlOut[0]) as { delivery_id: string; duplicate: boolean };
  expect(first.duplicate).toBe(false);
  const nodeOut = runExample("node", url, secret);
  expect(nodeOut).toContain("202");
  expect(nodeOut).toContain(first.delivery_id);
  // Node の console.log はオブジェクトを複数行に整形することがある。
  expect(nodeOut).toMatch(/duplicate:\s*true/);

  let runId = "";
  await expect
    .poll(
      async () => {
        const list = (await (await page.request.get(`/api/workflows/${id}/runs`)).json()) as {
          items: { run_id: string; trigger_kind: string }[];
        };
        const events = list.items.filter((r) => r.trigger_kind === "event");
        runId = events[0]?.run_id ?? "";
        return events.length;
      },
      { timeout: 60_000, intervals: [1_000] },
    )
    .toBe(1);
  const detail = (await (await page.request.get(`/api/workflows/${id}/runs/${runId}`)).json()) as {
    input: { delivery_id: string; body: { message: string } };
  };
  expect(detail.input.delivery_id).toBe(first.delivery_id);
  expect(detail.input.body.message).toBe("hello");

  // 最近の受信に、起動した受信が 1 件出る（本文は出さない）。
  const deliveries = panel.getByTestId("webhook-deliveries");
  await deliveries.locator("summary").click();
  await expect
    .poll(
      async () => {
        await deliveries.getByRole("button", { name: "読み直す" }).click();
        return deliveries.locator("[data-outcome]").first().getAttribute("data-outcome");
      },
      { timeout: 30_000, intervals: [1_000] },
    )
    .toBe("fired");
  await expect(deliveries.getByTestId("webhook-delivery-list").locator("li")).toHaveCount(1);
  await expect(deliveries).toContainText("起動しました");

  // 鍵を作り直す: 新しい鍵を見せ、前の鍵も 24 時間受け付けると言う。
  await panel.getByRole("button", { name: "鍵を作り直す" }).click();
  const confirm = panel.getByTestId("webhook-rotate-confirm");
  await expect(confirm).toContainText("今の鍵も 24 時間は受け付けます");
  await confirm.getByRole("button", { name: "作り直す" }).click();
  const rotated = await panel.getByTestId("webhook-secret").inputValue();
  expect(rotated).toMatch(/^whsec_/);
  expect(rotated).not.toBe(secret);
  await expect(panel.getByTestId("webhook-grace")).toContainText("前の鍵も");

  // URL を作り直すと、前の URL は 404（存在を明かさない）。
  await panel.getByRole("button", { name: "URL を作り直す" }).click();
  await expect(confirm).toContainText("今の URL はすぐに使えなくなります");
  await confirm.getByRole("button", { name: "作り直す" }).click();
  await expect(panel.getByTestId("webhook-url")).not.toHaveValue(url);
  const fresh = await panel.getByTestId("webhook-url").inputValue();
  expect(fresh).toMatch(/^http:\/\/localhost:8092\/w\//);
  const gone = await page.request.post(url, { headers: { "content-type": "application/json" }, data: {} });
  expect(gone.status()).toBe(404);

  // 管理者が止めると、エディタは理由を出して作り直しをさせない。
  await setWebhookEnabled(page, false);
  await page.reload();
  await canvas.getByText("Webhook を受けたとき").first().click();
  await expect(panel.getByTestId("webhook-disabled")).toBeVisible();
  await expect(panel.getByRole("button", { name: "鍵を作り直す" })).toBeDisabled();
});
