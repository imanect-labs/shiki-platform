import { expect, test, type Page } from "@playwright/test";

import { cleanupQueue, deleteArtifactApi, loginViaKeycloak, uniqueName } from "./helpers";

/// 新規作成の「AI と作る」（#1482）。
/// - 一覧の作成ボタンの ▾ から「AI と作る」を選ぶと、公式の作るスキルを付けたチャットが開き、最初のメッセージは
///   AI 側の声掛け（スキルが持つ決まった文）になる。声掛けには評価・書き出しの操作を付けない。
/// - 返事を送ると、声掛けに続けて会話が進む。
/// - 作るスキルが組織に取り込まれていなければ「AI と作る」は押せない。
///
/// 公式スキルの署名 import は CI の前提にできないので、声掛けを持つスキルを自分で作り、レジストリの一覧の応答で
/// それを公式の作るスキルとして見せる（スレッドの作成とピンの解決は本物の API を通る）。

const cleanup = cleanupQueue();
test.afterEach(() => cleanup.run());

const OPENING = "ワークフローを作ります。次のうち、分かるものを教えてください。\n\n- いつ動かすか\n- 何をするか\n- 結果をどこに出すか";

async function csrf(page: Page): Promise<string> {
  return (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
}

async function createSkill(page: Page, name: string, opening?: string): Promise<string> {
  const res = await page.request.post("/api/skills", {
    headers: { "content-type": "application/json", "x-csrf-token": await csrf(page) },
    data: JSON.stringify({
      name,
      body: { description: "ワークフローを作る", instructions: "聞いてから作る。", ...(opening ? { opening } : {}) },
    }),
  });
  expect(res.ok(), await res.text()).toBeTruthy();
  return ((await res.json()) as { id: string }).id;
}

/// レジストリの一覧の応答を差し替える（`entries` だけを返す）。
async function stubRegistry(page: Page, entries: object[]) {
  await page.route(/\/api\/skills\/registry$/, (route) =>
    route.request().method() === "GET"
      ? route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ entries }) })
      : route.fallback(),
  );
}

test("ワークフローの一覧: AI と作ると、声掛けから始まるチャットが開き、返事で会話が続く", async ({ page }) => {
  test.setTimeout(90_000);
  await loginViaKeycloak(page);
  const skillId = await createSkill(page, uniqueName("maker").toLowerCase().replace(/[^a-z0-9-]/g, "-"), OPENING);
  cleanup.add(() => deleteArtifactApi(page, skillId));
  await stubRegistry(page, [
    {
      name: "workflow-maker",
      version: "1",
      artifact_id: skillId,
      trust_tier: "first_party",
      yanked: false,
      created_at: "2026-12-01T00:00:00Z",
    },
  ]);

  await page.goto("/workflows");
  // 主ボタンはいままでどおり白紙から作る。▾ で作り方を選ぶ。
  await expect(page.getByRole("button", { name: "新しいワークフロー", exact: true })).toBeVisible({ timeout: 20_000 });
  await page.getByTestId("create-menu-workflows-more").click();
  const menu = page.getByRole("menu");
  await expect(menu.getByRole("menuitem")).toHaveText([/空から作成/, /AI と作る/, /テンプレートから作成/]);
  if (process.env.E2E_SHOTS_DIR) await page.screenshot({ path: `${process.env.E2E_SHOTS_DIR}/create-menu.png` });
  await page.getByTestId("create-menu-workflows-ai").click();

  await page.waitForURL(/\/c\/[0-9a-f-]+$/, { timeout: 20_000 });
  const threadId = page.url().split("/").pop()!;
  cleanup.add(async () => {
    await page.request.delete(`/api/threads/${threadId}`, { headers: { "x-csrf-token": await csrf(page) } });
  });
  // 最初のメッセージは AI の声掛け（利用者はまだ何も送っていない）。
  await expect(page.getByText("ワークフローを作ります。次のうち、分かるものを教えてください。")).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText("結果をどこに出すか")).toBeVisible();
  await expect(page.getByTestId("user-message-actions")).toHaveCount(0);
  await expect(page.getByTestId("chat-disclaimer")).toHaveCount(0);
  if (process.env.E2E_SHOTS_DIR) await page.screenshot({ path: `${process.env.E2E_SHOTS_DIR}/create-with-ai-opening.png` });

  // 返事を送ると、声掛けの後ろに続く（声掛けは残る）。
  const box = page.getByRole("textbox").last();
  await box.fill("毎週金曜 17 時に、今週のメモから週報の下書きを作って");
  await box.press("Enter");
  await expect(page.getByTestId("user-message-actions")).toHaveCount(1, { timeout: 20_000 });
  type Msg = { role: string; parent_id: string | null; id: string };
  const read = async (): Promise<Msg[]> =>
    ((await (await page.request.get(`/api/threads/${threadId}/messages`)).json()) as { messages: Msg[] }).messages;
  await expect.poll(async () => (await read()).length, { timeout: 20_000 }).toBeGreaterThanOrEqual(2);
  const messages = await read();
  expect(messages[0].role).toBe("assistant");
  expect(messages[0].parent_id).toBeNull();
  expect(messages[1].role).toBe("user");
  expect(messages[1].parent_id).toBe(messages[0].id);
});

test("作るスキルが取り込まれていなければ、AI と作るは押せない", async ({ page }) => {
  await loginViaKeycloak(page);
  await stubRegistry(page, []);
  await page.goto("/apps");
  await page.getByTestId("create-menu-apps-more").click();
  const ai = page.getByTestId("create-menu-apps-ai");
  await expect(ai).toContainText("公式の作るスキルが取り込まれていません", { timeout: 10_000 });
  await expect(ai).toHaveAttribute("data-disabled", "");
  // テンプレートから作成はストアの該当の種類を開く。
  await page.getByRole("menuitem", { name: /テンプレートから作成/ }).click();
  await page.waitForURL(/\/store\?kind=apps$/);
});
