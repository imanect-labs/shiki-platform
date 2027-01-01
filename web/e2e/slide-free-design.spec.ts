import { expect, test, type Page } from "@playwright/test";
import { readFileSync } from "node:fs";
import JSZip from "jszip";

import { isFreeDesign } from "../src/lib/slides/design";
import { mergeSlideEdit } from "../src/lib/slides/draft";
import cases from "../src/lib/slides/free-design-cases.json";
import { cleanupQueue, loginViaKeycloak, trackCreatedResources, uniqueName } from "./helpers";

// 画面から作ったもの（会話・スライド）を、テストの後に片付ける（BUG-126）。
const cleanup = cleanupQueue();
test.beforeEach(({ page }) => trackCreatedResources(page, cleanup));
test.afterEach(() => cleanup.run());

/// 自由なデザイン（位置と見た目を style に書くスライド）の画面側: 作り方の見分け・テーマの一覧の断り・
/// 一部だけを直した下書きの重ね方・残った崩れの表示（design §4.8.3）。

const free = (text: string) =>
  `<section class="layout-free"><p style="position:absolute;left:80px;top:80px;width:600px;font-size:32px;line-height:1.5;color:#14342b">${text}</p></section>`;
const themed = (text: string) => `<section class="layout-content"><h2>${text}</h2></section>`;

test("作り方の見分けがサーバーと同じ例で一致する", () => {
  for (const c of cases) expect(isFreeDesign(c.html), c.name).toBe(c.free);
});

test("一部だけを直した下書きは、手で直したほかのスライドを残す", () => {
  const deck = (slides: [string, string][], meta = {}) =>
    JSON.stringify({ version: 1, meta, slides: slides.map(([id, html]) => ({ id, html })) });
  const merge = (local: string, next: string, changed: string[]) =>
    (JSON.parse(mergeSlideEdit(local, next, changed)) as { slides: { id: string; html: string }[] }).slides.map(
      (s) => `${s.id}:${s.html}`,
    );
  // b は人が直し、c は人が足し、d は人が消した。AI は a を書き換え、e を b の後ろに足した。
  const local = deck([["a", "1"], ["b", "人"], ["c", "人"]]);
  const next = deck([["a", "AI"], ["b", "1"], ["e", "AI"], ["d", "1"]]);
  expect(merge(local, next, ["a", "e"])).toEqual(["a:AI", "b:人", "e:AI", "c:人"]);
  // AI が消した b は消え、人が消した後に AI が書き換えた d は戻る。
  expect(merge(local, deck([["a", "1"], ["d", "AI"]]), ["b", "d"])).toEqual(["a:1", "d:AI", "c:人"]);
  // 手元が読めなければ AI の内容をそのまま使う。
  expect(mergeSlideEdit("壊れた", next, ["a"])).toBe(next);
});

async function openDeck(page: Page, slides: { id: string; html: string }[]) {
  await page.goto("/drive");
  const id = await page.evaluate(
    async ({ name, slides }) => {
      const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
      const res = await fetch("/api/slides", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
        body: JSON.stringify({ parent_id: null, name, content: { version: 1, meta: { page_numbers: "off" }, slides } }),
      });
      if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
      return ((await res.json()) as { id: string }).id;
    },
    { name: uniqueName("自由なデザイン"), slides },
  );
  await page.goto(`/slides/${id}`);
  await expect(page.getByTestId("slide-filmstrip")).toBeVisible({ timeout: 20_000 });
}

test("テーマの一覧は、色が変わらないスライドがあることを断る", async ({ page }) => {
  await loginViaKeycloak(page);
  await openDeck(page, [
    { id: "a", html: free("表紙") },
    { id: "b", html: free("本文") },
  ]);
  await page.getByTestId("slide-theme").click();
  const note = page.getByTestId("slide-theme-free-note");
  await expect(note).toContainText("テーマを選んでも見た目は変わりません");

  // 選んでも、スライドに書いた色はそのまま。
  const color = () =>
    page
      .getByTestId("slide-frame")
      .first()
      .frameLocator("iframe")
      .locator("p")
      .evaluate((el) => getComputedStyle(el).color);
  await page.getByTestId("slide-theme-dark").click();
  await expect.poll(color).toBe("rgb(20, 52, 43)");

  await openDeck(page, [
    { id: "a", html: free("表紙") },
    { id: "b", html: themed("本文") },
  ]);
  await page.getByTestId("slide-theme").click();
  await expect(note).toContainText("2 枚のうち 1 枚");

  await openDeck(page, [{ id: "a", html: themed("本文") }]);
  await page.getByTestId("slide-theme").click();
  await expect(page.getByTestId("slide-theme-picker")).toBeVisible();
  await expect(note).toHaveCount(0);
});

test("直しきれなかった崩れは、下書きのカードに出る", async ({ page }) => {
  await loginViaKeycloak(page);
  const name = uniqueName("研修");
  const answer = {
    id: "00000000-0000-4000-8000-000000000002",
    role: "assistant",
    content: [
      { type: "text", text: "下書きを作りました。" },
      {
        type: "slide_draft",
        draft: {
          name,
          content: JSON.stringify({ version: 1, slides: [{ id: "a", html: free("表紙") }] }),
          issues: ["3 枚目: 「締め切りは月末」がスライドの下へ 12px はみ出す"],
        },
      },
    ],
    agent_mode: null,
    created_at: "2027-01-01T00:00:00Z",
  };
  // 会話は本物を作り、回答だけを崩れの残った下書きに差し替える（stub では崩れを作れない）。
  await page.route(/\/api\/threads\/[0-9a-f-]{36}\/messages$/, async (route) => {
    if (route.request().method() !== "GET") return route.continue();
    const res = await route.fetch();
    const body = await res.json();
    await route.fulfill({ response: res, json: { ...body, messages: [...body.messages.slice(0, 1), answer] } });
  });
  await page.goto("/");
  await page.getByLabel("メッセージを入力").fill("こんにちは");
  await page.getByRole("button", { name: "送信" }).click();
  await page.waitForURL(/[0-9a-f-]{36}/, { timeout: 25_000 });
  await page.reload();
  const issues = page.getByTestId("slide-draft-issues");
  await expect(issues).toContainText("見直したい所が 1 か所", { timeout: 20_000 });
  await issues.locator("summary").click();
  await expect(issues).toContainText("3 枚目: 「締め切りは月末」がスライドの下へ 12px はみ出す");
});

test("pptx の表に、行に書いた地の色と罫線が写る", async ({ page }) => {
  const res = await fetch(`${process.env.E2E_B1_ORIGIN ?? "http://localhost:8091"}/builtin/slide-editor`).catch(() => null);
  test.skip(!res?.ok, "エディタバンドル未配備のためスキップ");
  await loginViaKeycloak(page);
  await openDeck(page, [
    {
      id: "a",
      html: '<section class="layout-free"><table style="position:absolute;left:80px;top:80px;width:600px;border-collapse:collapse;table-layout:fixed;font-size:20px"><tr style="background:#1f2a30;color:#ffffff"><th style="width:300px;height:48px">区分</th><th style="width:300px">件数</th></tr><tr style="border-bottom:2px solid #c0392b"><td style="height:48px">駅前</td><td>1,250件</td></tr></table></section>',
    },
  ]);
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 60_000 });
  await page.getByTestId("slide-export").click();
  await page.getByTestId("slide-export-pptx").click();
  await expect(page.getByTestId("slide-export-report")).toBeVisible({ timeout: 60_000 });
  const downloading = page.waitForEvent("download");
  await page.getByTestId("slide-export-download").click();
  const zip = await JSZip.loadAsync(readFileSync(await (await downloading).path()));
  const xml = await zip.file("ppt/slides/slide1.xml")!.async("string");
  const cells = xml.match(/<a:tc>[\s\S]*?<\/a:tc>/g) ?? [];
  const cell = (text: string) => cells.find((c) => c.includes(text)) ?? "";
  // 白い字の見出しの行が、白地に白い字にならない。
  expect(cell("区分")).toContain("1F2A30");
  expect(cell("件数")).toContain("1F2A30");
  expect(cell("駅前")).toContain("C0392B");
});
