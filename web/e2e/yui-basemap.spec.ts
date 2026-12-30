import { test, expect } from "@playwright/test";

import { mockMapApi } from "./basemap-mock";

/// ```ui の map に背景地図を重ねる部品（design.md §4.7）を、図のギャラリー（/reference/yui）で確かめる。
/// 地図の API（/api/map/*）は差し替える（basemap-mock.ts）。
/// 認証・バックエンド・LLM 不要。

test.describe("背景地図（map の renderMap）", () => {
  test.use({ viewport: { width: 1280, height: 900 } });

  test("地図データが無ければ Yui の背景なしの図を描く", async ({ page }) => {
    await mockMapApi(page, false);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map");
    await section.scrollIntoViewIfNeeded();
    await expect(section.locator("[data-yui=map]")).toBeVisible({ timeout: 30_000 });
    await expect(section.getByTestId("basemap-figure")).toHaveCount(0);
  });

  test("地図データがあれば背景地図に地点の札を重ね、shiki 以外へ接続しない", async ({ page, baseURL }) => {
    const origin = new URL(baseURL ?? "http://localhost:3000").origin;
    const outside: string[] = [];
    page.on("request", (req) => {
      const u = req.url();
      if (u.startsWith("data:") || u.startsWith("blob:")) return;
      if (new URL(u).origin !== origin) outside.push(u);
    });
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    await expect(figure.locator("canvas.maplibregl-canvas")).toBeVisible();
    // 地図が枠いっぱいに広がっている（MapLibre の position: relative で高さ 0 に潰れない）。
    const canvasBox = await figure.locator("canvas.maplibregl-canvas").boundingBox();
    expect(canvasBox?.height ?? 0).toBeGreaterThan(250);
    // 出典は常に出ている。
    const attribution = figure.getByTestId("basemap-attribution");
    await expect(attribution).toContainText("© OpenStreetMap contributors");
    await expect(attribution).toContainText("© OpenMapTiles");
    // 地点の一覧（名前）と操作ボタン。
    await expect(figure.getByTestId("basemap-legend").getByRole("listitem")).toHaveCount(3);
    await expect(figure.getByTestId("basemap-legend").getByRole("listitem").first()).toContainText("大阪駅");
    // 地図の上の札（名前）が地点の数だけある。
    await expect(figure.getByTestId("basemap-tag")).toHaveCount(3);
    for (const name of ["拡大", "縮小", "全地点を表示", "全画面で表示"]) {
      await expect(figure.getByRole("button", { name, exact: true })).toBeEnabled();
    }
    // 一覧から地点を選ぶとカードが開く（名前は文字として入る）。
    await figure.getByTestId("basemap-legend").getByRole("listitem").nth(2).getByRole("button").click();
    const card = figure.getByTestId("basemap-card");
    await expect(card).toContainText("本社");
    await expect(card).toContainText("10:00 から打ち合わせ");
    // 地図の上の札に乗せると、その地点のカードに替わる（一覧から外れても選んだ地点に戻る）。
    await figure.getByTestId("basemap-tag").first().hover();
    await expect(card).toContainText("大阪駅");
    await expect(card).toContainText("集合場所");
    // 地図の下端のカードの列は 1 つのタブ位置で、←→ で地点を移れる。移った地点のカードが地図に出る。
    await expect(figure).toHaveAttribute("data-list", "overlay");
    await page.mouse.move(0, 0);
    const cards = figure.getByTestId("basemap-legend").getByRole("button");
    // タブで止まるのは最後に移ったカード（上で押した 3 つめ）だけ。
    await expect(figure.getByTestId("basemap-legend").locator('button[tabindex="0"]')).toHaveCount(1);
    await expect(cards.nth(2)).toHaveAttribute("tabindex", "0");
    await cards.nth(2).focus();
    await page.keyboard.press("Home");
    await expect(cards.first()).toBeFocused();
    await page.keyboard.press("ArrowRight");
    await expect(cards.nth(1)).toBeFocused();
    await expect(card).toContainText("梅田スカイビル");
    await page.keyboard.press("End");
    await expect(cards.nth(2)).toBeFocused();
    await expect(card).toContainText("本社");
    // カードの列は地図に重なっていて、地図（キャンバス）の下端に収まっている。
    const legendBox = await figure.getByTestId("basemap-legend").boundingBox();
    const mapBox = await figure.locator("canvas.maplibregl-canvas").boundingBox();
    expect((legendBox?.y ?? 0) + (legendBox?.height ?? 0)).toBeLessThanOrEqual((mapBox?.y ?? 0) + (mapBox?.height ?? 0) + 1);

    // 地図の上でホイールを回してもページがスクロールする（地図はスクロールを奪わない）。
    const box = await figure.getByTestId("basemap-canvas").boundingBox();
    expect(box).not.toBeNull();
    const before = await page.evaluate(() => window.scrollY);
    await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 2);
    await page.mouse.wheel(0, 400);
    await expect.poll(() => page.evaluate(() => window.scrollY)).toBeGreaterThan(before);

    expect(outside).toEqual([]);
  });

  test("スタイルに外部の URL が混ざっていても、読まずに取り除いて描く", async ({ page, baseURL }) => {
    const origin = new URL(baseURL ?? "http://localhost:3000").origin;
    const outside: string[] = [];
    page.on("request", (req) => {
      const u = req.url();
      if (!u.startsWith("data:") && !u.startsWith("blob:") && new URL(u).origin !== origin) outside.push(u);
    });
    await mockMapApi(page, true, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map");
    await section.scrollIntoViewIfNeeded();
    await expect(section.getByTestId("basemap-figure")).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    expect(outside).toEqual([]);
  });

  test("全画面では地点の一覧のパネルを浮かべ、地点の詳しい表示へ移れる", async ({ page }) => {
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    await figure.getByRole("button", { name: "全画面で表示", exact: true }).click();
    await expect(figure).toHaveAttribute("data-list", "panel");
    const panel = figure.getByTestId("basemap-panel");
    await expect(panel).toHaveAttribute("data-view", "list");
    await expect(panel).toContainText("訪問の行程");
    await expect(panel).toContainText("3 か所");
    // 出典は全画面でも出ている。
    await expect(figure.getByTestId("basemap-attribution")).toContainText("© OpenStreetMap contributors");
    // 行を押すと、その地点の詳しい表示（名前・説明・位置・前後への移動）へ。地図にもその地点のカードが出る。
    await panel.getByTestId("basemap-legend").getByRole("button", { name: /本社/ }).click();
    await expect(panel).toHaveAttribute("data-view", "detail");
    await expect(panel.getByTestId("basemap-panel-title")).toHaveText("本社");
    await expect(panel).toContainText("10:00 から打ち合わせ");
    await expect(panel).toContainText("3 / 3");
    await expect(panel).toContainText("34.69370, 135.50230");
    await expect(panel.getByRole("button", { name: "次の地点" })).toBeDisabled();
    await expect(figure.getByTestId("basemap-card")).toContainText("本社");
    await panel.getByRole("button", { name: "前の地点" }).click();
    await expect(panel.getByTestId("basemap-panel-title")).toHaveText("梅田スカイビル");
    await expect(figure.getByTestId("basemap-card")).toContainText("梅田スカイビル");
    await panel.getByRole("button", { name: "この地点へ寄る" }).click();
    await panel.getByRole("button", { name: "一覧", exact: true }).click();
    await expect(panel).toHaveAttribute("data-view", "list");
    // パネルは畳める（地図の左上のボタンで戻す）。
    await panel.getByRole("button", { name: "一覧を隠す" }).click();
    await expect(figure.getByTestId("basemap-panel")).toHaveCount(0);
    await figure.getByRole("button", { name: /一覧を表示/ }).click();
    await expect(figure.getByTestId("basemap-panel")).toBeVisible();
    // 全画面を抜けると、地図の下端のカードの列に戻る。
    await figure.getByRole("button", { name: "全画面を終了", exact: true }).click();
    await expect(figure).toHaveAttribute("data-list", "overlay");
  });

  test("画面から離れた地図は破棄し、戻ると作り直す", async ({ page }) => {
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight));
    await expect(figure.locator("canvas.maplibregl-canvas")).toHaveCount(0, { timeout: 10_000 });
    await expect(figure).toHaveAttribute("data-state", "idle");
    await section.scrollIntoViewIfNeeded();
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
  });

  for (const available of [true, false]) {
    test(`上限を超えた地点は、表示した数と表示していない数を伝える（地図データ${available ? "あり" : "なし"}）`, async ({ page }) => {
      await mockMapApi(page, available);
      await page.goto("/reference/yui");
      const over = page.getByTestId("yui-map-over-limit");
      await over.scrollIntoViewIfNeeded();
      const caption = over.locator("figcaption");
      await expect(caption).toContainText("120 か所のうち 50 か所を表示しています", { timeout: 30_000 });
      await expect(caption).toContainText("残りの 70 か所は");
      // 座標として読めない行は、上限で落ちた地点とは分けて数える。
      await expect(caption).toContainText("2 件の行を表示できませんでした");
      if (available) {
        await expect(over.getByTestId("basemap-figure")).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
        await expect(over.getByTestId("basemap-legend").getByRole("listitem")).toHaveCount(50);
      }
      // ちょうど上限なら注意は出ない。
      const at = page.getByTestId("yui-map-at-limit").locator("figcaption");
      await expect(at.getByRole("button", { name: "表で表示" })).toBeVisible();
      await expect(at).not.toContainText("か所");
      await expect(at).not.toContainText("表示できませんでした");
    });
  }

  test("カードに乗せても列が流れ続けず、カード・札・ほかの要素の全画面が地図の操作を妨げない", async ({ page }) => {
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map-over-limit");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    // 札だけがボタンとして読み上げられる（MapLibre が外側に付ける「Map marker」を残さない）。
    await expect(figure.getByRole("button", { name: "Map marker" })).toHaveCount(0);

    // 右端で切れたカードに乗せて止めても、列は動かない。
    const legend = figure.getByTestId("basemap-legend");
    await figure.evaluate((el) => el.scrollIntoView({ block: "center" }));
    const box = (await legend.boundingBox())!;
    await page.mouse.move(box.x + box.width - 60, box.y + box.height / 2);
    await expect(figure.getByTestId("basemap-card")).toBeVisible();
    await page.waitForTimeout(1500);
    expect(await legend.evaluate((el) => el.scrollLeft)).toBe(0);
    // カードはポインタの操作を受けない（下のピン・地図を押せる）。
    expect(
      await figure.getByTestId("basemap-card").evaluate((el) => {
        const r = el.getBoundingClientRect();
        const hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
        return !!hit && (hit === el.parentElement || el.contains(hit));
      }),
    ).toBe(false);

    // 別の要素が全画面を出入りしても、拡大した表示位置は戻らない（札の並びが変わらない）。
    await page.mouse.move(0, 0);
    await figure.getByRole("button", { name: "拡大", exact: true }).click();
    const pin = () =>
      figure.locator(".maplibregl-marker").first().evaluate((el) => (el as HTMLElement).style.transform);
    await page.waitForTimeout(800);
    const before = await pin();
    await page.evaluate(async () => {
      await document.querySelector("header")!.requestFullscreen();
      await document.exitFullscreen();
    });
    await page.waitForTimeout(500);
    expect(await pin()).toBe(before);
  });

  test("全画面のパネルは、詳しい表示から戻っても絞り込みとフォーカスを保つ", async ({ page }) => {
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map-at-limit");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    await figure.getByRole("button", { name: "全画面で表示", exact: true }).click();
    const panel = figure.getByTestId("basemap-panel");
    await panel.getByLabel("地点を絞り込む").fill("地点 4");
    await expect(panel).toContainText("11 / 50 か所");
    const row = panel.getByRole("button", { name: "地点 41" });
    await row.focus();
    await page.keyboard.press("Enter");
    await expect(panel).toHaveAttribute("data-view", "detail");
    await expect(panel.getByRole("button", { name: "一覧", exact: true })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(panel).toHaveAttribute("data-view", "list");
    await expect(panel).toContainText("11 / 50 か所");
    await expect(row).toBeFocused();
  });

  test("印刷では、読み込み前でも背景なしの図（名前つき）に入れ替わる", async ({ page }) => {
    await mockMapApi(page, true);
    // スタイルが返らない＝地図がいつまでも出ない状態でも、紙面には図が出る。
    await page.route("**/api/map/style.json*", () => {});
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "loading", { timeout: 30_000 });
    await expect(section.locator("[data-yui=map] svg")).toBeHidden();
    await page.emulateMedia({ media: "print" });
    await expect(figure).toBeHidden();
    const plain = section.getByTestId("basemap-print");
    await expect(plain.locator("svg").first()).toBeVisible();
    await expect(plain).toContainText("大阪駅");
    await page.emulateMedia({ media: "screen" });
    await expect(figure).toBeVisible();
    await expect(plain).toBeHidden();
  });

  test("地点を選んだ後にほかのカードを見て回っても、列が選んだカードへ戻らない", async ({ page }) => {
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map-at-limit");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    await figure.evaluate((el) => el.scrollIntoView({ block: "center" }));
    const legend = figure.getByTestId("basemap-legend");
    await legend.getByRole("button").first().click();
    await expect(legend.getByRole("button").first()).toHaveAttribute("aria-pressed", "true");
    // 列だけを送ってから、見えているカードに乗せて外す。
    await legend.evaluate((el) => el.scrollTo({ left: 3000, behavior: "instant" }));
    const box = (await legend.boundingBox())!;
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await expect(figure.getByTestId("basemap-card")).not.toContainText(/^地点 1$/);
    const before = await legend.evaluate((el) => el.scrollLeft);
    expect(before).toBeGreaterThan(1000);
    // 地図の外へ外す（地図の上だと、ほかの札を指すことがある）。
    await page.mouse.move(2, 2);
    await expect(figure.getByTestId("basemap-card")).toHaveText("地点 1");
    await page.waitForTimeout(1000);
    expect(Math.abs((await legend.evaluate((el) => el.scrollLeft)) - before)).toBeLessThan(5);
  });

  test("日付変更線をまたぐ地点も、両方の札が出て狭い範囲に収まる", async ({ page }) => {
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map-dateline");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    await expect(figure.getByTestId("basemap-tag").nth(0)).toBeVisible();
    await expect(figure.getByTestId("basemap-tag").nth(1)).toBeVisible();
    // 指した地点のカードが地図の中に出る（世界 1 周分ずれない）。
    await figure.getByTestId("basemap-tag").nth(1).hover();
    const map = (await figure.locator("canvas.maplibregl-canvas").boundingBox())!;
    const card = (await figure.getByTestId("basemap-card").boundingBox())!;
    expect(card.x).toBeGreaterThanOrEqual(map.x);
    expect(card.x + card.width).toBeLessThanOrEqual(map.x + map.width);
    // 狭い方（日付変更線の側）で囲む: 東の拠点（西経 172 度）が、西の拠点（東経 178 度）の右に来る。
    const xs = await figure
      .locator(".maplibregl-marker", { has: page.getByTestId("basemap-tag") })
      .evaluateAll((els) => els.map((e) => e.getBoundingClientRect().x));
    expect(xs).toHaveLength(2);
    expect(xs[1]! - xs[0]!).toBeGreaterThan(200);
  });

  test("地点が 1 つの図でも、全画面のパネルの下にピンが隠れない", async ({ page }) => {
    await page.setViewportSize({ width: 700, height: 800 });
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map-single");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    await figure.getByRole("button", { name: "全画面で表示", exact: true }).click();
    const panel = figure.getByTestId("basemap-panel");
    await expect(panel).toBeVisible();
    // パネル（左に浮く）の右端より右にピンが来る。「全地点を表示」を押しても同じ。
    const gap = async () => {
      const p = (await panel.boundingBox())!;
      const pin = (await figure.locator(".maplibregl-marker").first().boundingBox())!;
      return pin.x - (p.x + p.width);
    };
    await expect.poll(gap).toBeGreaterThan(20);
    await figure.getByRole("button", { name: "全地点を表示", exact: true }).click();
    await page.waitForTimeout(800);
    expect(await gap()).toBeGreaterThan(20);
  });

  test("図の注記は背景地図でも読め、長い説明の省略は「表示できなかった行」に数えない", async ({ page }) => {
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map-single");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    await expect(figure.getByTestId("basemap-note")).toHaveText("※ 位置は概算です");
    await expect(figure.getByTestId("basemap-note")).toBeVisible();
    const caption = section.locator("figcaption");
    await expect(caption).toContainText("長い名前・説明は途中まで表示しています");
    await expect(caption).not.toContainText("表示できませんでした");
    // 全画面では一覧のパネルに出る。
    await figure.getByRole("button", { name: "全画面で表示", exact: true }).click();
    await expect(figure.getByTestId("basemap-panel")).toContainText("※ 位置は概算です");
  });

  test("選んだカードへキーボードで戻ると、列もそのカードまで戻る", async ({ page }) => {
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map-at-limit");
    await section.scrollIntoViewIfNeeded();
    const figure = section.getByTestId("basemap-figure");
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    const legend = figure.getByTestId("basemap-legend");
    const first = legend.getByRole("button").first();
    await first.focus();
    await page.keyboard.press("Enter");
    await expect(first).toHaveAttribute("aria-pressed", "true");
    await page.keyboard.press("End");
    await expect.poll(() => legend.evaluate((el) => el.scrollLeft)).toBeGreaterThan(1000);
    await page.keyboard.press("Home");
    await expect(first).toBeFocused();
    await expect.poll(() => legend.evaluate((el) => el.scrollLeft)).toBeLessThan(5);

    // 末尾へ送り始める前に戻っても、列だけが末尾へ進まない。
    await first.evaluate((el) => {
      const press = (key: string) =>
        document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
      (el as HTMLElement).focus();
      press("End");
      return new Promise<void>((resolve) =>
        // React が移った先を描いてから戻る（同じ描画の中では、まだ先頭にいることになっている）。
        setTimeout(() => {
          press("Home");
          resolve();
        }, 0),
      );
    });
    await expect(first).toBeFocused();
    await page.waitForTimeout(1500);
    expect(await legend.evaluate((el) => el.scrollLeft)).toBeLessThan(5);
  });

  test("地図の札・カード・ボタンが、ページに重ねた入力欄より前に出ない", async ({ page }) => {
    await mockMapApi(page, true);
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map-at-limit");
    const figure = section.getByTestId("basemap-figure");
    await section.scrollIntoViewIfNeeded();
    await expect(figure).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
    await expect(figure.getByTestId("basemap-tag").first()).toBeVisible();
    // 地図の全体を、チャットで会話に重ねる物のうち一番低い重なりの順（z-10。入力欄は z-20）の箱で覆い、箱より前に出ている地図の部品を探す。
    const above = await figure.getByRole("region").first().evaluate((frame) => {
      frame.scrollIntoView({ block: "center" });
      const r = frame.getBoundingClientRect();
      const cover = document.createElement("div");
      cover.style.cssText = `position:fixed;z-index:10;left:${r.left}px;top:${r.top}px;width:${r.width}px;height:${r.height}px`;
      document.body.append(cover);
      const found = new Set<string>();
      for (let x = r.left + 4; x < r.right; x += 8)
        for (let y = Math.max(r.top, 0) + 4; y < Math.min(r.bottom, innerHeight); y += 8) {
          const el = document.elementFromPoint(x, y);
          if (el && frame.contains(el)) found.add((el.textContent || el.tagName).slice(0, 20));
        }
      cover.remove();
      return [...found];
    });
    expect(above).toEqual([]);
  });

  test("地図データの最初の取得が応答しなければ待つのをやめ、次に開いた図で取り直す", async ({ page }) => {
    await mockMapApi(page, true);
    let calls = 0;
    await page.route("**/api/map/basemap.pmtiles*", (route) => {
      calls += 1;
      // 1 回目は答えない。
      if (calls > 1) return route.fallback();
    });
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map");
    await section.scrollIntoViewIfNeeded();
    await expect.poll(() => calls, { timeout: 30_000 }).toBe(1);
    // 地図が出る前に図を閉じる（最初の取得を待つ地図は無くなる）。
    await section.getByRole("button", { name: "表で表示" }).click();
    await page.waitForTimeout(10_500);
    await section.getByRole("button", { name: "図で表示" }).click();
    await section.scrollIntoViewIfNeeded();
    await expect.poll(() => calls).toBeGreaterThan(1);
    await expect(section.getByTestId("basemap-figure")).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
  });

  test("地図の設定が応答しなければ待つのをやめ、次に開いた図で取り直す", async ({ page }) => {
    await mockMapApi(page, true);
    let calls = 0;
    await page.route("**/api/map/config", (route) => {
      calls += 1;
      // 1 回目は答えない。
      if (calls > 1) return route.fallback();
    });
    await page.goto("/reference/yui");
    const section = page.getByTestId("yui-map");
    await expect(section.locator("[data-yui=map]").first()).toBeVisible({ timeout: 30_000 });
    await expect.poll(() => calls).toBe(1);
    await page.waitForTimeout(10_500);
    // 図を描き直す（表 → 図）と、設定を読み直して背景地図が出る。
    await section.getByRole("button", { name: "表で表示" }).click();
    await section.getByRole("button", { name: "図で表示" }).click();
    await section.scrollIntoViewIfNeeded();
    await expect.poll(() => calls).toBe(2);
    await expect(section.getByTestId("basemap-figure")).toHaveAttribute("data-state", "ready", { timeout: 30_000 });
  });
});
