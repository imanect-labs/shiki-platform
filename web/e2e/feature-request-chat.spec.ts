import { test, expect, type Page } from "@playwright/test";
import { policy, shot, loginReport } from "./bug-report-fixtures";

// 画面は決定的な応答に固定する。道具を渡す条件・本人だけが読めること・二重に受け付けないことは Rust の IT で見る。
test.use({ deviceScaleFactor: 2, colorScheme: process.env.BUG_REPORT_DARK ? "dark" : "light", viewport: { width: 1440, height: 1000 } });
const thread = "22345678-1234-4234-8234-123456789abc";
const id = "52345678-1234-4234-8234-123456789abc";
const draftContent = {
  category: "feature_request",
  title: "フォルダの文書を毎週 PDF にまとめたい",
  symptom: "毎週月曜に、フォルダの文書を 1 つの PDF にまとめて配りたい",
  steps_tried: "",
  expected_behavior: "決めた曜日に自動でまとまる",
};
type Report = { status: string; rev: number; content: typeof draftContent };
type Fake = {
  report: Report;
  visible: boolean;
  destination: boolean;
  submits: string[];
  /** まだ何も送っていない会話として開く。 */
  fresh?: boolean;
  /** 次の送信で起こすこと（accepted: 受け付けた後に通信が切れる・lost: 届かない・rejected: 上限）。 */
  nextSubmit?: "accepted" | "lost" | "rejected";
};

async function open(page: Page, change: Partial<Fake> = {}): Promise<Fake> {
  const fake: Fake = {
    report: { status: "draft", rev: 1, content: draftContent },
    visible: true,
    destination: true,
    submits: [],
    ...change,
  };
  const body = () => ({ id, reporter_id: "alice", submission_rev: fake.report.status === "draft" ? 0 : 1, ...fake.report });
  await loginReport(page);
  await page.route(new RegExp(`/api/threads/${thread}(?:/.*)?$`), async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path.includes("/help-cases/"))
      return route.fulfill({ json: { id: "c", guidance_message_id: "a", hit_count: 0, resolution: "unknown", report_intent: false, report_id: null } });
    // 送ったばかりの回答（読み直しの無い、生成直後の行）。
    if (path.endsWith("/messages") && route.request().method() === "POST")
      return route.fulfill({ json: { run_id: "r", user_message_id: "u", assistant_message_id: "a" } });
    if (path.endsWith("/stream"))
      return route.fulfill({
        contentType: "text/event-stream",
        body: [
          { type: "token", text: "今の Shiki ではできません。" },
          { type: "feature_request_draft", report_id: id },
          { type: "done", message_id: "a" },
        ].map((e) => `data: ${JSON.stringify(e)}\n\n`).join(""),
      });
    if (path.endsWith("/messages") && fake.fresh) return route.fulfill({ json: { messages: [], active_run_id: null } });
    if (path.endsWith("/messages"))
      return route.fulfill({
        json: {
          messages: [
            { id: "u", role: "user", content: [{ type: "text", text: "毎週月曜に、このフォルダを PDF にまとめて" }], created_at: "2026-12-31T00:00:00Z" },
            {
              id: "a",
              role: "assistant",
              content: [
                { type: "help_case_ref", case_id: "c" },
                { type: "text", text: "今の Shiki では、フォルダの文書を定期的に PDF へまとめることはできません。下のフォームから要望として送れます。" },
                { type: "feature_request_draft", report_id: id },
              ],
              created_at: "2026-12-31T00:00:01Z",
            },
          ],
          active_run_id: null,
        },
      });
    if (path === `/api/threads/${thread}`)
      return route.fulfill({ json: { id: thread, title: "相談", agent_mode: false, skill_pins: [], created_at: "2026-12-31T00:00:00Z", updated_at: "2026-12-31T00:00:00Z" } });
    return route.fulfill({ json: {} });
  });
  await page.route("**/api/bug-reports/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path.endsWith("/policy"))
      return route.fulfill({ json: { policy, destination_available: fake.destination, destination_version: fake.destination ? 1 : null } });
    if (!fake.visible) return route.fulfill({ status: 404, json: {} });
    if (request.method() === "GET") return route.fulfill({ json: { report: body(), submission: null } });
    const sent = request.postDataJSON();
    if (sent.expected_rev !== fake.report.rev) return route.fulfill({ status: 409, json: {} });
    if (request.method() === "PATCH") {
      if (sent.content.symptom.includes("://"))
        return route.fulfill({ status: 400, json: { status: 400, title: "Bad Request", code: "invalid_field", field: "symptom", message: "URL は書けません。" } });
      fake.report = { ...fake.report, rev: fake.report.rev + 1, content: sent.content };
      return route.fulfill({ json: body() });
    }
    if (path.endsWith("/cancel")) {
      fake.report = { ...fake.report, rev: fake.report.rev + 1, status: "cancelled" };
      return route.fulfill({ json: body() });
    }
    expect(sent.consent).toBe(true);
    fake.submits.push(request.headers()["idempotency-key"]);
    const next = fake.nextSubmit;
    fake.nextSubmit = undefined;
    if (next === "lost") return route.abort("connectionreset");
    if (next === "rejected") return route.fulfill({ status: 429, json: {} });
    fake.report = { ...fake.report, rev: fake.report.rev + 1, status: fake.destination ? "pending_approval" : "held" };
    if (next === "accepted") return route.abort("connectionreset");
    return route.fulfill({ json: body() });
  });
  await page.goto(`/c/${thread}`);
  return fake;
}
const consent = (page: Page) => page.getByRole("switch", { name: /共有することに同意/ });
const check = (page: Page) => page.getByRole("button", { name: "内容を確認する" });
const send = (page: Page) => page.getByRole("button", { name: "この内容で送る" });

test("要望フォーム: キーボードだけで直して、確かめて、送れる", async ({ page }) => {
  const fake = await open(page);
  const title = page.getByLabel("欲しい機能をひとことで");
  await expect(title).toHaveValue(draftContent.title);
  // 解決の確認・不具合のカードを重ねない。
  await expect(page.getByRole("region", { name: "ヘルプの解決確認" })).toHaveCount(0);
  await expect(page.getByText("不具合として報告しますか？")).toHaveCount(0);
  await shot(page, "feature-form");

  // 同意しなければ、確認へ進めず何も送られない。
  await check(page).focus();
  await page.keyboard.press("Enter");
  await expect(page.getByText("送るには、共有への同意が必要です。")).toBeVisible();
  await expect(consent(page)).toBeFocused();
  await expect(send(page)).toHaveCount(0);

  await title.focus();
  await page.keyboard.press("End");
  await page.keyboard.type("（自動）");
  for (let i = 0; i < 4; i++) await page.keyboard.press("Tab");
  await expect(consent(page)).toBeFocused();
  await page.keyboard.press("Space");
  await page.keyboard.press("Tab");
  await expect(check(page)).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.getByText("この内容で送りますか")).toBeFocused();
  await expect(page.getByText(`${draftContent.title}（自動）`)).toBeVisible();
  expect(fake.submits).toHaveLength(0);
  await shot(page, "feature-confirm");
  await page.keyboard.press("Tab");
  await expect(send(page)).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.getByText("要望を受け付けました")).toBeVisible();
  await expect(page.getByText("管理者の確認待ち")).toBeVisible();
  await expect(page.getByRole("link", { name: "詳しく見る" })).toHaveAttribute("href", `/bug-reports/${id}`);
  await shot(page, "feature-sent");
  expect(fake.submits).toHaveLength(1);
  // 開き直しても同じ表示。
  await page.reload();
  await expect(page.getByText("要望を受け付けました")).toBeVisible();
  await expect(check(page)).toHaveCount(0);
});

test("要望フォーム: 送ったその場の回答で、読み込み直さなくても出て送れる", async ({ page }) => {
  const fake = await open(page, { fresh: true });
  await page.getByLabel("メッセージを入力").fill("FAX で送って");
  await page.getByRole("button", { name: "送信", exact: true }).click();
  await expect(page.getByLabel("欲しい機能をひとことで")).toHaveValue(draftContent.title);
  await consent(page).click();
  await check(page).click();
  await send(page).click();
  await expect(page.getByText("要望を受け付けました")).toBeVisible();
  expect(fake.submits).toHaveLength(1);
});

test("要望フォーム: 断られた理由を欄の近くに出し、書いた内容を消さない", async ({ page }) => {
  const fake = await open(page, { destination: false });
  const need = page.getByLabel(/^やりたかったこと/);
  await need.fill("https://example.com を PDF にしたい");
  await consent(page).click();
  await check(page).click();
  await expect(page.getByText("やりたかったこと　※URL は書けません。")).toBeVisible();
  await expect(need).toHaveValue("https://example.com を PDF にしたい");
  await expect(need).toBeFocused();
  await shot(page, "feature-error");
  await need.fill("");
  await check(page).click();
  await expect(page.getByText("この内容で送りますか")).toHaveCount(0);
  await need.fill("PDF にしたい");
  await check(page).click();
  await expect(page.getByText(/組織の中で保留にし/).last()).toBeVisible();
  // 戻って直しても、書いた内容が残る。
  await page.getByRole("button", { name: "戻って直す" }).click();
  await expect(need).toHaveValue("PDF にしたい");
  await check(page).click();
  // 上限・通信の切れで失敗しても、確認の画面と内容が残り、同じ送信のやり直しは同じキーで送る。
  fake.nextSubmit = "rejected";
  await send(page).click();
  await expect(page.getByRole("alert").filter({ hasText: "1時間に5件" })).toBeVisible();
  fake.nextSubmit = "lost";
  await send(page).click();
  await expect(page.getByRole("alert").filter({ hasText: "まだ受け付けられていない" })).toBeVisible();
  await send(page).dblclick();
  await expect(page.getByText("保留（外部には未送信）")).toBeVisible();
  expect(fake.submits).toHaveLength(3);
  expect(new Set(fake.submits).size).toBe(1);
});

test("要望フォーム: 受け付けた後に通信が切れたら、送り直させずに受付済みを出す", async ({ page }) => {
  const fake = await open(page, { nextSubmit: "accepted" });
  await consent(page).click();
  await check(page).click();
  await send(page).click();
  await expect(page.getByText("要望を受け付けました")).toBeVisible();
  expect(fake.submits).toHaveLength(1);
});

test("要望フォーム: 別の画面で変わっても、書いた内容を消さない", async ({ page }) => {
  const fake = await open(page);
  const title = page.getByLabel("欲しい機能をひとことで");
  await title.fill("こちらの題");
  fake.report = { ...fake.report, rev: 5, content: { ...draftContent, title: "別の画面の題" } };
  await consent(page).click();
  await check(page).click();
  await expect(page.getByText(/別の画面で内容が変わりました/)).toBeVisible();
  await expect(title).toHaveValue("こちらの題");
  await page.getByRole("button", { name: "別の画面の内容を読み込む" }).click();
  await expect(title).toHaveValue("別の画面の題");
  // 確認の画面にいる間に別の画面で変わったときは、確かめていない内容を送らない。
  await consent(page).click();
  await check(page).click();
  fake.report = { ...fake.report, rev: 9, content: { ...draftContent, title: "さらに別の題" } };
  await send(page).click();
  await expect(page.getByRole("alert").filter({ hasText: "別の画面で" })).toBeVisible();
  await expect(send(page)).toBeDisabled();
  expect(fake.report.status).toBe("draft");
});

test("要望フォーム: 画面を離れている間の保存を黙って上書きせず、種別が変わったら要望として送らない", async ({ page }) => {
  const fake = await open(page);
  const title = page.getByLabel("欲しい機能をひとことで");
  await title.fill("書きかけの題");
  // 画面の中で移動して（読み込み直さずに）戻る。
  await page.getByRole("button", { name: "新しいチャット", exact: true }).last().click();
  await expect(title).toHaveCount(0);
  fake.report = { ...fake.report, rev: 3, content: { ...draftContent, title: "別の画面の題" } };
  await page.goBack();
  await expect(title).toHaveValue("書きかけの題");
  await expect(page.getByText(/別の画面で保存した内容があります/)).toBeVisible();
  await page.getByRole("button", { name: "別の画面の内容を読み込む" }).click();
  await expect(title).toHaveValue("別の画面の題");
  fake.report = { ...fake.report, rev: 4, content: { ...draftContent, category: "bug" } };
  await page.reload();
  await expect(page.getByRole("link", { name: "下書きを開く" })).toBeVisible();
  await expect(check(page)).toHaveCount(0);
});

test("要望フォーム: 送らないを選ぶと閉じ、開き直しても出ない", async ({ page }) => {
  const fake = await open(page);
  await page.getByRole("button", { name: "送らない" }).click();
  await expect(page.getByText("この要望は送りませんでした")).toBeVisible();
  await shot(page, "feature-dismissed");
  await page.reload();
  await expect(page.getByText("この要望は送りませんでした")).toBeVisible();
  await expect(check(page)).toHaveCount(0);
  expect(fake.submits).toHaveLength(0);
});

test("要望フォーム: 会話を共有された相手には中身を出さない", async ({ page }) => {
  await open(page, { visible: false });
  await expect(page.getByText(/頼んだ本人にだけ表示されます/)).toBeVisible();
  await expect(page.getByText(draftContent.symptom)).toHaveCount(0);
  await expect(check(page)).toHaveCount(0);
});
