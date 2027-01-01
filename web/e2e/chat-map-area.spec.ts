import { test, expect, type Page } from "@playwright/test";

import { mockMapApi } from "./basemap-mock";
import { loginViaKeycloak } from "./helpers";

/// 会話の地図で範囲（中心と半径）を選び、入力欄に決まった形の文を入れる。答えの地図には、直前の発話の範囲を円で重ねる。
/// 前提: LLM=stub。地図の API と、保存済みの会話の本文（地図の図を含む回答）は差し替える。

const MAP_ANSWER = [
  "拠点の一覧です。",
  "",
  "```ui",
  "map 拠点",
  "- 拠点A | 35.681236 | 139.767125 | 12 件",
  "- 拠点B | 35.675 | 139.763 | 8 件",
  "- 拠点C | 35.689 | 139.77 | 3 件",
  "```",
  "",
].join("\n");

type Msg = { role: string; content: { type: string; text?: string }[] };

/// 会話を 1 往復作り、読み直した会話の質問と回答を差し替えて開く。
async function openThread(page: Page, question: string) {
  await loginViaKeycloak(page);
  await mockMapApi(page, true);
  await page.goto("/");
  await page.getByLabel("メッセージを入力").fill(question);
  await page.getByRole("button", { name: "送信" }).click();
  await page.waitForURL(/\/c\/[0-9a-f-]+/i, { timeout: 20_000 });
  await expect(page.getByTestId("message-more").last()).toBeAttached({ timeout: 60_000 });
  await page.route("**/api/threads/*/messages", async (route) => {
    if (route.request().method() !== "GET") return route.fallback();
    const res = await route.fetch();
    const data = (await res.json()) as { messages: Msg[] };
    for (const m of data.messages) if (m.role === "assistant") m.content = [{ type: "text", text: MAP_ANSWER }];
    await route.fulfill({ response: res, json: data });
  });
  await page.reload();
  const figure = page.getByTestId("basemap-figure");
  await figure.scrollIntoViewIfNeeded();
  await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
  return figure;
}

const composerText = (page: Page) => page.getByLabel("メッセージを入力").innerText();

test.describe("地図の範囲選択", () => {
  test("地図で中心と半径を選び、入力欄に範囲の文を入れる（送信はしない）", async ({ page }) => {
    const figure = await openThread(page, "拠点を地図に出して");
    await expect(figure).not.toHaveAttribute("data-area", /.+/);
    await figure.getByRole("button", { name: "範囲を選ぶ" }).click();
    const bar = figure.getByTestId("basemap-area-bar");
    const ask = bar.getByRole("button", { name: "この範囲で聞く" });
    await expect(bar).toContainText("地図を押して中心を決めてください");
    await expect(ask).toBeDisabled();

    // 地点を押すと、その地点の座標がそのまま中心になる。
    await figure.getByTestId("basemap-tag").filter({ hasText: "拠点A" }).click();
    await expect(figure).toHaveAttribute("data-area", "35.681236,139.767125,500");
    // 何も無い所を押すと中心が動く。
    const box = (await figure.getByTestId("basemap-canvas").boundingBox())!;
    await page.mouse.click(box.x + box.width * 0.3, box.y + box.height * 0.35);
    await expect(figure).not.toHaveAttribute("data-area", /^35\.681236,/);
    // 半径: 決まった値・数の入力。範囲の外の値では聞けない。
    await bar.getByRole("button", { name: "1 km" }).click();
    await expect(figure).toHaveAttribute("data-area", /,1000$/);
    const input = bar.getByLabel("半径（メートル）");
    await input.fill("5");
    await expect(ask).toBeDisabled();
    await expect(bar).toContainText("10 m から 100 km まで");
    // 小数・負・長すぎる桁は、黙って別の整数に直さず、打った字のまま誤りにする。
    for (const wrong of ["1.5", "-500", "1000000", "1e3"]) {
      await input.fill(wrong);
      await expect(input).toHaveValue(wrong);
      await expect(input).toHaveAttribute("aria-invalid", "true");
      await expect(ask).toBeDisabled();
    }
    await expect(figure).toHaveAttribute("data-area", /,1000$/);
    await input.fill("７５０");
    await expect(figure).toHaveAttribute("data-area", /,750$/);

    const [lat, lng] = (await figure.getAttribute("data-area"))!.split(",").map(Number) as [number, number];
    const line = `【地図の範囲】中心 ${lat.toFixed(6)}, ${lng.toFixed(6)}・半径 750 m`;
    const before = await page.locator("[data-message-state]").count();
    await ask.click();
    await expect.poll(() => composerText(page)).toContain(line);
    expect(await composerText(page)).toContain("この範囲の中の件数と内訳を教えてください。");
    await expect(page.getByLabel("メッセージを入力")).toBeFocused();
    expect(await page.locator("[data-message-state]").count()).toBe(before);

    // 続きは文の末尾に打てる。選び直すと範囲だけが差し替わり、打った文は残る。
    await page.keyboard.type("月ごとにも。");
    await figure.getByRole("button", { name: "範囲を選ぶ" }).click();
    await figure.getByRole("button", { name: "画面の中央" }).click();
    await bar.getByRole("button", { name: "300 m" }).click();
    await bar.getByRole("button", { name: "この範囲で聞く" }).click();
    await expect.poll(() => composerText(page)).toContain("半径 300 m");
    const text = await composerText(page);
    expect(text.match(/【地図の範囲】/g)).toHaveLength(1);
    expect(text).toContain("教えてください。月ごとにも。");
  });

  for (const width of [1280, 390]) {
    test(`選び始めても、下のほうの地点は帯に隠れず中心に選べる（幅 ${width}）`, async ({ page }) => {
      await page.setViewportSize({ width, height: 844 });
      const figure = await openThread(page, "拠点を地図に出して");
      await figure.getByRole("button", { name: "範囲を選ぶ" }).click();
      const bar = figure.getByTestId("basemap-area-bar");
      // いちばん南の地点。帯の上に札が出る。
      const tag = figure.getByTestId("basemap-tag").filter({ hasText: "拠点B" });
      await expect.poll(async () => {
        const [t, b] = [await tag.boundingBox(), await bar.boundingBox()];
        return t !== null && b !== null && t.y + t.height <= b.y;
      }).toBe(true);
      await tag.click({ timeout: 5_000 });
      await expect(figure).toHaveAttribute("data-area", "35.675,139.763,500");
      // 帯は円にも重ならない（中心が決まった後も、地点は帯の上に残る）。
      const [t, b] = [await tag.boundingBox(), await bar.boundingBox()];
      expect(t!.y + t!.height).toBeLessThanOrEqual(b!.y);
    });
  }

  test("中心を決める前に自分で拡大したら、半径の入力で地図を引き戻さない", async ({ page }) => {
    const figure = await openThread(page, "拠点を地図に出して");
    await figure.getByRole("button", { name: "範囲を選ぶ" }).click();
    for (let i = 0; i < 3; i++) {
      await figure.getByRole("button", { name: "拡大", exact: true }).click();
      await page.waitForTimeout(600);
    }
    // 寄ったので、いちばん南の地点は見えない。
    const tag = figure.getByTestId("basemap-tag").filter({ hasText: "拠点B" });
    await expect(tag).toBeHidden();
    await figure.getByLabel("半径（メートル）").fill("8");
    await expect(figure.getByTestId("basemap-area-bar")).toContainText("10 m から 100 km まで");
    await page.waitForTimeout(1_000);
    await expect(tag).toBeHidden();
  });

  test("選んでいる円は、全画面にしても見える所に残る", async ({ page }) => {
    const figure = await openThread(page, "拠点を地図に出して");
    await figure.getByRole("button", { name: "範囲を選ぶ" }).click();
    await figure.getByTestId("basemap-tag").filter({ hasText: "拠点B" }).click();
    await figure.getByRole("button", { name: "全画面で表示", exact: true }).click();
    await expect(figure).toHaveAttribute("data-list", "panel");
    await expect(figure).toHaveAttribute("data-area", "35.675,139.763,500");
    await expect(figure.getByTestId("basemap-tag").filter({ hasText: "拠点B" })).toBeVisible();
    await expect(figure.getByRole("button", { name: "この範囲で聞く" })).toBeEnabled();
  });

  test("全画面から聞くと入力欄に戻る・Esc と × でやめると円が消える", async ({ page }) => {
    const figure = await openThread(page, "拠点を地図に出して");
    await figure.getByRole("button", { name: "範囲を選ぶ" }).click();
    await figure.getByRole("button", { name: "画面の中央" }).click();
    await expect(figure).toHaveAttribute("data-area", /,500$/);
    await page.keyboard.press("Escape");
    await expect(figure.getByTestId("basemap-area-bar")).toHaveCount(0);
    await expect(figure).not.toHaveAttribute("data-area", /.+/);

    await figure.getByRole("button", { name: "全画面で表示", exact: true }).click();
    await expect(figure).toHaveAttribute("data-list", "panel");
    await figure.getByRole("button", { name: "範囲を選ぶ" }).click();
    await expect(figure.getByTestId("basemap-panel")).toHaveCount(0);
    await figure.getByRole("button", { name: "画面の中央" }).click();
    await figure.getByRole("button", { name: "この範囲で聞く" }).click();
    await expect(figure).toHaveAttribute("data-list", "overlay");
    await expect.poll(() => composerText(page)).toContain("【地図の範囲】");
  });

  test("答えの地図に、直前の質問で選んだ範囲の円を重ねる", async ({ page }) => {
    const figure = await openThread(page, "【地図の範囲】中心 35.680000, 139.765000・半径 800 m この範囲の件数は？");
    await expect(figure).toHaveAttribute("data-area", "35.68,139.765,800");
    await expect(figure.getByTestId("basemap-area-note")).toContainText("中心 35.680000, 139.765000・半径 800 m");
  });
});
