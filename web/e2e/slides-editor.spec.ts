import { expect, test, type Frame, type Page } from "@playwright/test";
import * as decoding from "lib0/decoding";
import * as syncProtocol from "y-protocols/sync";
import * as Y from "yjs";

import {
  cleanupQueue,
  createFolderApi,
  loginViaKeycloak,
  trackCreatedResources,
  trashFolderApi,
  uniqueName,
} from "./helpers";

// 作ったスライド（ドライブのトップ）を片付ける（BUG-126）。別のコンテキストで作るテストは、コンテキストを閉じる前に
// 片付ける（閉じた後は片付けの要求を送れない）。落ちたテストの分はテストの後に片付ける。
const cleanup = cleanupQueue();
test.afterEach(() => cleanup.run());

/// スライドエディタ（Task 11.2）: GrapesJS 砂箱の起動・編集の Yjs 反映・2 コンテキスト収束。
/// エディタバンドル（app-gateway /builtin）が未配備の環境ではスキップする
/// （compose への同梱は Task 11.5 系のデプロイ PR で行う）。

const BUILTIN_URL = process.env.E2E_B1_ORIGIN
  ? `${process.env.E2E_B1_ORIGIN}/builtin/slide-editor`
  : "http://localhost:8091/builtin/slide-editor";

test.beforeAll(async () => {
  const res = await fetch(BUILTIN_URL).catch(() => null);
  test.skip(!res?.ok, `エディタバンドル未配備のためスキップ（${BUILTIN_URL}）`);
});

/// 共同編集へ送った更新を文書に当てて、保存される HTML を読む。本文は変わった所だけの差分で送るので、送った
/// バイト列に値の全体があるとは限らない（ファイルの id は端の文字が前の id と同じだと、その分が抜ける）。
function trackSaved(page: Page) {
  const doc = new Y.Doc();
  const frames: string[] = [];
  const apply = (payload: string | Buffer) => {
    if (typeof payload === "string") return;
    const dec = decoding.createDecoder(payload);
    // 種別 0 が同期のメッセージ（web/src/lib/collab.ts）。step1 は相手の版を尋ねるだけで、更新を持たない。
    if (decoding.readVarUint(dec) !== 0) return;
    if (decoding.readVarUint(dec) === syncProtocol.messageYjsSyncStep1) return;
    Y.applyUpdate(doc, decoding.readVarUint8Array(dec));
  };
  page.on("websocket", (ws) => {
    if (!ws.url().includes("/collab/docs/")) return;
    // 開いたときの本文はサーバーから届く。送った差分はその上に当たる。
    ws.on("framereceived", (f) => apply(f.payload));
    ws.on("framesent", (f) => {
      frames.push(typeof f.payload === "string" ? f.payload : f.payload.toString("latin1"));
      apply(f.payload);
    });
  });
  return {
    html: (index: number) => {
      const slide = doc.getArray<Y.Map<unknown>>("slides").toArray()[index];
      return String(slide?.get("html") ?? "");
    },
    /// 送ったバイト列のどこかに text があるか（中身を送っていないことを見る）。
    sentRaw: (text: string) => frames.some((f) => f.includes(text)),
  };
}

type PortHold = { types: string[]; queue: { type: string; send: () => void }[]; port: MessagePort | null };

/// 画面と砂箱の間のメッセージを、種類を決めて止められるようにする（届く順番を固定して競合を確かめる）。
async function installPortHold(page: Page) {
  await page.addInitScript(() => {
    const hold: PortHold = { types: [], queue: [], port: null };
    (window as unknown as { __portHold: PortHold }).__portHold = hold;
    const post = MessagePort.prototype.postMessage as (this: MessagePort, ...args: unknown[]) => void;
    MessagePort.prototype.postMessage = function (this: MessagePort, ...args: unknown[]) {
      const type = (args[0] as { type?: unknown } | null | undefined)?.type;
      if (type === "slide:load") hold.port = this;
      if (typeof type === "string" && hold.types.includes(type)) {
        hold.queue.push({ type, send: () => post.apply(this, args) });
      } else post.apply(this, args);
    };
  });
  const state = <T,>(frame: Frame, fn: (hold: PortHold) => T) =>
    frame.evaluate(`(${fn.toString()})(window.__portHold)`) as Promise<T>;
  return {
    hold: (frame: Frame, ...types: string[]) =>
      frame.evaluate((t) => {
        (window as unknown as { __portHold: PortHold }).__portHold.types = t;
      }, types),
    /// 止めているメッセージのうち、その種類の数。
    held: (frame: Frame, type: string) =>
      frame.evaluate(
        (t) => (window as unknown as { __portHold: PortHold }).__portHold.queue.filter((m) => m.type === t).length,
        type,
      ),
    /// 選択を保ったまま、砂箱に保存待ちの本文を送らせ、終わるまで待つ（保存待ちが無ければ何も送らない）。
    flush: () =>
      page.evaluate(
        () =>
          new Promise<void>((resolve) => {
            const port = (window as unknown as { __portHold: PortHold }).__portHold.port!;
            const done = (ev: MessageEvent) => {
              if ((ev.data as { type?: unknown }).type !== "flushed") return;
              port.removeEventListener("message", done);
              resolve();
            };
            port.addEventListener("message", done);
            port.postMessage({ type: "flush", keepSelection: true });
          }),
      ),
    release: (frame: Frame) =>
      state(frame, (h) => {
        h.types = [];
        for (const held of h.queue.splice(0)) held.send();
      }),
  };
}

test("編集がもう一方のユーザーの画面に収束する（共同編集）", async ({ browser }) => {
  // ユーザー A がスライドを作成して編集する。
  const ctxA = await browser.newContext();
  const pageA = await ctxA.newPage();
  trackCreatedResources(pageA, cleanup);
  await loginViaKeycloak(pageA);
  await pageA.goto("/drive");
  await pageA.getByRole("button", { name: "新規作成" }).click();
  await pageA.getByTestId("new-slide").click();
  await pageA.waitForURL(/\/slides\//, { timeout: 20_000 });
  const slideUrl = pageA.url();

  // エディタ iframe: 別オリジン隔離（allow-scripts allow-same-origin のみ・それ以上を許可しない）。
  const frame = pageA.getByTestId("slide-editor-frame");
  await expect(frame).toBeVisible({ timeout: 20_000 });
  expect(await frame.getAttribute("sandbox")).toBe("allow-scripts allow-same-origin");

  // キャンバスで見出しを編集する（RTE）。
  const canvas = pageA
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  const h1 = canvas.locator("h1").first();
  await h1.dblclick();
  await pageA.keyboard.press("ControlOrMeta+a");
  const typed = uniqueName("共同編集テスト");
  await pageA.keyboard.type(typed);
  // キャンバスの余白クリックで RTE を確定させる（実ユーザーの操作と同じ経路）。
  await canvas.locator("body").click({ position: { x: 10, y: 10 } });

  // 同一ユーザーの別セッション（別タブ相当）で同じスライドを開くと、編集が反映されている。
  const ctxB = await browser.newContext();
  const pageB = await ctxB.newPage();
  await loginViaKeycloak(pageB);
  await pageB.goto(slideUrl);
  const filmstripB = pageB.getByTestId("slide-filmstrip");
  await expect(filmstripB).toBeVisible({ timeout: 20_000 });
  // フィルムストリップのサムネイル（sandbox iframe）に編集後のテキストが出る。
  await expect(
    pageB.frameLocator('[data-testid="slide-frame"] iframe').first().getByText(typed),
  ).toBeVisible({ timeout: 20_000 });

  await cleanup.run();
  await ctxA.close();
  await ctxB.close();
});

test("スライドの追加が反映され、切替時に未確定編集が失われない", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  await page.getByRole("button", { name: "新規作成" }).click();
  await page.getByTestId("new-slide").click();
  await page.waitForURL(/\/slides\//, { timeout: 20_000 });
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 20_000 });

  // RTE で編集したまま（確定操作なしで）スライドを追加 → 切替前の編集が確定・保全される。
  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  await canvas.locator("h1").first().dblclick();
  await page.keyboard.press("ControlOrMeta+a");
  const typed = uniqueName("切替前の編集");
  await page.keyboard.type(typed);
  await page.getByTestId("slide-add").click();

  // フィルムストリップが 2 枚になり、1 枚目のサムネイルに編集内容が残る。
  const thumbs = page.getByTestId("slide-filmstrip").getByTestId("slide-frame");
  await expect(thumbs).toHaveCount(2, { timeout: 20_000 });
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').first().getByText(typed),
  ).toBeVisible({ timeout: 20_000 });
});

test("箇条書きは Enter で次の項目になり、先頭の Backspace で前の項目へつながる", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name,
        content: {
          version: 1,
          slides: [
            {
              id: crypto.randomUUID(),
              html: '<section class="layout-content"><h2>論点</h2><ul><li>一つ目</li><li>二つ目</li></ul></section>',
            },
          ],
        },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-list")}.slide`);
  await page.goto(`/slides/${id}`);

  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  const items = canvas.locator("ul > li");
  await expect(items).toHaveCount(2, { timeout: 20_000 });

  // 末尾で Enter → 次の項目に続けて書ける。空の項目で Enter → 空の黒丸を残さずに終わる。
  await items.nth(1).dblclick();
  await page.keyboard.press("End");
  await page.keyboard.press("Enter");
  await page.keyboard.type("三つ目");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Enter");
  await expect(items).toHaveText(["一つ目", "二つ目", "三つ目"]);

  // 途中で Enter → そこで分かれる。続けて先頭で Backspace → 元どおりつながり、継ぎ目から書ける。
  await items.nth(0).dblclick();
  await page.keyboard.press("Home");
  await page.keyboard.press("ArrowRight");
  await page.keyboard.press("Enter");
  await expect(items).toHaveText(["一", "つ目", "二つ目", "三つ目"]);
  await page.keyboard.press("Backspace");
  await page.keyboard.type("・");
  await expect(items).toHaveText(["一・つ目", "二つ目", "三つ目"]);

  // ツールバーのポップオーバーは、キャンバスでの Escape・クリックでも閉じる（iframe の中の操作は
  // 外側の操作として届かない）。
  const colors = page.getByRole("dialog").filter({ hasText: "既定の色に戻す" });
  await page.getByTestId("slide-text-color").click();
  await expect(colors).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(colors).toBeHidden();
  await page.getByTestId("slide-text-color").click();
  await expect(colors).toBeVisible();
  await items.nth(2).click();
  await expect(colors).toBeHidden();
  // スライドの外の余白（砂箱の文書）を押しても閉じる。
  await items.nth(2).dblclick();
  await page.getByTestId("slide-text-color").click();
  await expect(colors).toBeVisible();
  await page.frameLocator('[data-testid="slide-editor-frame"]').locator("body").click({ position: { x: 6, y: 6 } });
  await expect(colors).toBeHidden();

  // 確定するとフィルムストリップ（保存された内容）にも出る。
  await canvas.locator("body").click({ position: { x: 10, y: 10 } });
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').first().locator("ul > li"),
  ).toHaveText(["一・つ目", "二つ目", "三つ目"], { timeout: 20_000 });
});

test("表のセルを直接直せ、Tab でセルを移り、行と列を足して消せる", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name,
        content: {
          version: 1,
          slides: [
            {
              id: crypto.randomUUID(),
              html:
                '<section class="layout-content"><h2>比較</h2><table><thead><tr><th>項目</th><th>案 A</th></tr></thead>' +
                "<tbody><tr><td>費用</td><td>100</td></tr></tbody></table></section>",
            },
          ],
        },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-table")}.slide`);
  await page.goto(`/slides/${id}`);

  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  const rows = canvas.locator("tbody tr");
  await expect(rows).toHaveCount(1, { timeout: 20_000 });

  // セルをダブルクリックして書き足し、Tab で次のセルへ。最後のセルの Tab は行を足して移る。
  await canvas.locator("td").nth(1).dblclick();
  await page.keyboard.press("End");
  await page.keyboard.type(" 万円");
  await page.keyboard.press("Tab");
  await page.keyboard.type("期間");
  await page.keyboard.press("Tab");
  await page.keyboard.type("3 か月");
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0).locator("td")).toHaveText(["費用", "100 万円"]);
  await expect(rows.nth(1).locator("td")).toHaveText(["期間", "3 か月"]);

  // ツールバーの表メニューで、選んだセルの右に列を足し、その列を消す。見出しの行の上には足せない。
  await canvas.locator("th").nth(0).click();
  await page.getByTestId("slide-table").click();
  await expect(page.getByTestId("slide-table-row-above")).toBeDisabled();
  await page.getByTestId("slide-table-col-right").click();
  await expect(canvas.locator("thead th")).toHaveCount(3);
  await expect(rows.nth(1).locator("td")).toHaveText(["期間", "", "3 か月"]);
  // 閉じる途中（アニメーション中）のメニューは押しても開き直さないので、閉じ切ってから開く。
  await expect(page.getByRole("menu")).toHaveCount(0);
  await page.getByTestId("slide-table").click();
  await page.getByTestId("slide-table-col-delete").click();
  await expect(canvas.locator("thead th")).toHaveCount(2);

  // 本文の行を消すと残りの行が詰まり、フィルムストリップ（保存された内容）にも出る。
  await rows.nth(0).locator("td").nth(0).click();
  await expect(page.getByRole("menu")).toHaveCount(0);
  await page.getByTestId("slide-table").click();
  await page.getByTestId("slide-table-row-delete").click();
  await expect(rows).toHaveCount(1);
  await canvas.locator("body").click({ position: { x: 10, y: 10 } });
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').first().locator("tbody td"),
  ).toHaveText(["期間", "3 か月"], { timeout: 20_000 });
});

test("レイアウトの一覧は広い作業面で 5 列に並び、画面の高さでもスクロールせずに全部見え、画面の端からはみ出さない", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name,
        content: {
          version: 1,
          slides: [{ id: crypto.randomUUID(), html: '<section class="layout-content"><h2>一覧の見え方</h2><p>本文</p></section>' }],
        },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-gallery")}.slide`);
  await page.goto(`/slides/${id}`);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h2")).toHaveText("一覧の見え方", { timeout: 20_000 });

  // 開いた一覧を、置き場所が決まり開く動きが終わってから測る（動きの途中は縮んだ箱になり、端の判定が甘くなる）。
  const measure = async (trigger: string, gallery: string) => {
    await page.getByTestId(trigger).click();
    const list = page.getByTestId(gallery);
    await expect(list).toBeVisible();
    await expect(page.locator("[data-radix-popper-content-wrapper] > [data-state=open][data-side]")).toHaveCount(1);
    return list.evaluate(async (el) => {
      const pop = el.closest("[data-radix-popper-content-wrapper] > *") as HTMLElement;
      await Promise.all(pop.getAnimations({ subtree: true }).map((a) => a.finished));
      const box = pop.getBoundingClientRect();
      return {
        cols: getComputedStyle(el).gridTemplateColumns.split(" ").length,
        hidden: pop.scrollHeight - pop.clientHeight,
        sideways: pop.scrollWidth - pop.clientWidth,
        left: box.left,
        right: box.right,
        bottom: box.bottom,
        last: (el.lastElementChild as HTMLElement).getBoundingClientRect().bottom,
      };
    });
  };
  const close = async (gallery: string) => {
    await page.keyboard.press("Escape");
    await expect(page.getByTestId(gallery)).toBeHidden();
  };

  // レイアウトの変更（ツールバー）と、レイアウトを選んで追加（一覧の下）の両方で確かめる。4 列では 7 行になり、
  // 720〜900px の高さでは最後の行が画面の下端で切れて、一覧をスクロールしないと見えなかった。一覧の右に開く追加の
  // 一覧は、1024px の画面で広い幅のままだと右端が画面の外に出た。
  for (const [width, height] of [
    [1280, 720],
    [1024, 768],
  ] as const) {
    await page.setViewportSize({ width, height });
    for (const [trigger, gallery] of [
      ["slide-relayout", "slide-relayout-gallery"],
      ["slide-add-layout", "slide-layout-gallery"],
    ] as const) {
      const m = await measure(trigger, gallery);
      expect(m.cols, `${trigger} @${width}`).toBe(5);
      expect(m.hidden, `${trigger} @${width}`).toBeLessThanOrEqual(1);
      expect(m.right, `${trigger} @${width}`).toBeLessThanOrEqual(width - 12 + 0.5);
      expect(m.bottom, `${trigger} @${width}`).toBeLessThanOrEqual(height - 12 + 0.5);
      expect(m.last, `${trigger} @${width}`).toBeLessThanOrEqual(m.bottom);
      await close(gallery);
    }
  }

  // サイドバーを開いた作業面や、広い幅に届かない画面でも、一覧の右に開く追加の一覧は画面の端からはみ出さず、
  // 列を減らして横にスクロールさせない。
  await page.setViewportSize({ width: 800, height: 800 });
  {
    const m = await measure("slide-add-layout", "slide-layout-gallery");
    expect(m.right, "add @800").toBeLessThanOrEqual(800 - 12 + 0.5);
    expect(m.sideways, "add @800").toBeLessThanOrEqual(1);
    expect(m.cols, "add @800").toBeGreaterThanOrEqual(3);
    await close("slide-layout-gallery");
  }
  await page.setViewportSize({ width: 1100, height: 800 });
  await page.getByRole("button", { name: "サイドバーを開く" }).click();
  await expect(page.getByRole("button", { name: "サイドバーを折りたたむ" })).toBeVisible();
  {
    const m = await measure("slide-add-layout", "slide-layout-gallery");
    expect(m.right, "add @1100 sidebar").toBeLessThanOrEqual(1100 - 12 + 0.5);
    expect(m.sideways, "add @1100 sidebar").toBeLessThanOrEqual(1);
    expect(m.cols, "add @1100 sidebar").toBeGreaterThanOrEqual(3);
    await close("slide-layout-gallery");
  }
  await page.getByRole("button", { name: "サイドバーを折りたたむ" }).click();
});

test("レイアウトを変えると、見出し・項目・注記を保ったまま組み直し、元に戻せる", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name,
        content: {
          version: 1,
          slides: [
            {
              id: crypto.randomUUID(),
              html:
                '<section class="layout-content"><p class="eyebrow">現状</p><h2>三つの課題</h2><p class="lead">調査で見えたこと</p>' +
                "<ul><li>探す手間</li><li>集計の遅れ</li><li><strong>属人化</strong></li></ul>" +
                '<p class="footnote">出典: 社内調査</p></section>',
            },
          ],
        },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-relayout")}.slide`);
  await page.goto(`/slides/${id}`);

  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("ul > li")).toHaveCount(3, { timeout: 20_000 });

  // 一覧では、いまのレイアウト（見出しと箇条書き）にだけ印が付く。
  await page.getByTestId("slide-relayout").click();
  await expect(page.getByTestId("slide-relayout-content")).toHaveAttribute("aria-current", "true");
  await expect(page.locator('[data-testid="slide-relayout-gallery"] [aria-current]')).toHaveCount(1);

  // 3 つのカードへ: 箇条書きの各項目がカードの見出しになり、上見出し・見出し・リード・注記はそのまま残る。
  await page.getByTestId("slide-relayout-cards").click();
  await expect(canvas.locator(".card h3")).toHaveText(["探す手間", "集計の遅れ", "属人化"]);
  await expect(canvas.locator(".card h3 strong")).toHaveText("属人化");
  await expect(canvas.locator("h2")).toHaveText("三つの課題");
  await expect(canvas.locator(".eyebrow")).toHaveText("現状");
  await expect(canvas.locator(".lead")).toHaveText("調査で見えたこと");
  await expect(canvas.locator(".footnote")).toHaveText("出典: 社内調査");
  await expect(canvas.locator("ul")).toHaveCount(0);
  // 組み直した内容は保存される（フィルムストリップに出る）。
  await expect(page.frameLocator('[data-testid="slide-frame"] iframe').first().locator(".card")).toHaveCount(3, {
    timeout: 20_000,
  });
  // 組み直した後は、印もカードのレイアウトへ移る。
  await page.getByTestId("slide-relayout").click();
  await expect(page.getByTestId("slide-relayout-cards")).toHaveAttribute("aria-current", "true");
  await expect(page.getByTestId("slide-relayout-content")).not.toHaveAttribute("aria-current", "true");
  await page.keyboard.press("Escape");

  // 元に戻すで、1 回で元のレイアウトに戻る。
  await page.getByTestId("slide-undo").click();
  await expect(canvas.locator("ul > li")).toHaveText(["探す手間", "集計の遅れ", "属人化"]);
  await expect(canvas.locator(".card")).toHaveCount(0);

  // 項目を並べる場所の無いレイアウト（章扉）へ: 項目は消さず、箇条書きとして残す。
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-section").click();
  await expect(canvas.locator("section.layout-section h1")).toHaveText("三つの課題");
  await expect(canvas.locator("section.layout-section li")).toHaveText(["探す手間", "集計の遅れ", "属人化"]);

  // 白紙へ: 見出しと項目は持ち越すので HTML だけなら「見出しと箇条書き」に見えるが、印は選んだ白紙に付く
  // （組み直した HTML が届く前に開き直しても、届いた後でも同じ）。
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-blank").click();
  // 閉じきってから開き直す（閉じかけの一覧がフォーカスを動かすと、次の Escape で一覧が閉じないことがある）。
  await expect(page.getByTestId("slide-relayout-gallery")).toHaveCount(0);
  await page.getByTestId("slide-relayout").click();
  await expect(page.getByTestId("slide-relayout-blank")).toHaveAttribute("aria-current", "true");
  await page.keyboard.press("Escape");
  await expect(canvas.locator("section.layout-content li")).toHaveText(["探す手間", "集計の遅れ", "属人化"]);
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').first().locator("section.layout-content"),
  ).toHaveCount(1, { timeout: 20_000 });
  await page.getByTestId("slide-relayout").click();
  await expect(page.getByTestId("slide-relayout-blank")).toHaveAttribute("aria-current", "true");
  await expect(page.locator('[data-testid="slide-relayout-gallery"] [aria-current]')).toHaveCount(1);
});

/// 見出しと箇条書きの 1 枚を開き、レイアウトの一覧の印を見る道具と、砂箱とのメッセージを止める道具を返す。
async function openRelayoutDeck(page: Page) {
  trackCreatedResources(page, cleanup);
  const port = await installPortHold(page);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const html = '<section class="layout-content"><h2>三つの課題</h2><ul><li>探す手間</li><li>集計の遅れ</li></ul></section>';
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({ parent_id: null, name, content: { version: 1, slides: [{ id: crypto.randomUUID(), html }] } }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-relayout-order")}.slide`);
  await page.goto(`/slides/${id}`);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("ul > li")).toHaveCount(2, { timeout: 20_000 });
  const sandbox = (await (await page.getByTestId("slide-editor-frame").elementHandle())!.contentFrame())!;
  const gallery = page.getByTestId("slide-relayout");
  return {
    port,
    sandbox,
    canvas,
    /// フィルムストリップの n 枚目（保存された本文）。
    thumb: (n = 0) => page.frameLocator('[data-testid="slide-frame"] iframe').nth(n),
    pick: async (layout: string) => {
      await gallery.click();
      await page.getByTestId(`slide-relayout-${layout}`).click();
      // 閉じきる前に開き直すと、閉じる側がフォーカスをボタンへ戻し、次の Escape で一覧が閉じないことがある。
      await expect(page.getByTestId("slide-relayout-gallery")).toHaveCount(0);
    },
    expectMarked: async (layout: string) => {
      await gallery.click();
      const marked = page.locator('[data-testid="slide-relayout-gallery"] [aria-current]');
      await expect(marked).toHaveAttribute("data-testid", `slide-relayout-${layout}`);
      await page.keyboard.press("Escape");
      await expect(page.getByTestId("slide-relayout-gallery")).toHaveCount(0);
    },
  };
}

test("前の組み直しの保存が、次のレイアウトを選んだ後に届いても、選んだレイアウトに印が付く", async ({ page }) => {
  const { port, sandbox, canvas, thumb, pick, expectMarked } = await openRelayoutDeck(page);

  // 章扉へ組み直し、その結果の知らせを砂箱の出口で止める（一覧はまだ元のまま）。
  await port.hold(sandbox, "slide:changed", "state");
  await pick("section");
  await expect(canvas.locator("section.layout-section h1")).toHaveText("三つの課題");
  await expect.poll(() => port.held(sandbox, "slide:changed")).toBeGreaterThan(0);
  await expect(thumb().locator("section.layout-content")).toHaveCount(1);

  // 続けて白紙を選ぶ。砂箱が組み直す前に、章扉の結果が届く。
  await port.hold(page.mainFrame(), "relayout");
  await pick("blank");
  await port.release(sandbox);
  await expect(thumb().locator("section.layout-section")).toHaveCount(1);
  await expectMarked("blank");

  // 白紙の組み直しが届いても、印は白紙のまま（HTML だけなら「見出しと箇条書き」に見える）。
  await port.release(page.mainFrame());
  await expect(thumb().locator("section.layout-content")).toHaveCount(1);
  await expectMarked("blank");

  // 元に戻すと、印も章扉へ戻る。
  await page.getByTestId("slide-undo").click();
  await expect(thumb().locator("section.layout-section")).toHaveCount(1);
  await expectMarked("section");
});

test("同じレイアウトを選び直しても、前に選んだときの結果を今回の結果と取り違えない", async ({ page }) => {
  const { port, sandbox, canvas, thumb, pick, expectMarked } = await openRelayoutDeck(page);

  // 白紙の結果の知らせを止めたまま、章扉 → 白紙 と選ぶ。砂箱がその 2 つに取りかかる前に、最初の白紙の結果が届く。
  await port.hold(sandbox, "slide:changed", "state");
  await pick("blank");
  await expect.poll(() => port.held(sandbox, "slide:changed")).toBeGreaterThan(0);
  await port.hold(page.mainFrame(), "relayout");
  await pick("section");
  await pick("blank");
  await port.release(sandbox);
  await expectMarked("blank");

  await port.release(page.mainFrame());
  // 章扉を経たので、章の番号が付く（最後の組み直しまで届いた）。
  await expect(canvas.locator("section.layout-content .eyebrow")).toHaveCount(1);
  await expect(thumb().locator("section.layout-content .eyebrow")).toHaveCount(1);
  await expectMarked("blank");

  // 続けて届いた組み直しも、1 つずつ戻る。
  await page.getByTestId("slide-undo").click();
  await expect(thumb().locator("section.layout-section")).toHaveCount(1);
  await expectMarked("section");
});

test("組み直しに続く編集は、組み直しとは別に元に戻る", async ({ page }) => {
  const { port, canvas, pick, expectMarked } = await openRelayoutDeck(page);
  const added = canvas.locator("p", { hasText: "テキストを入力" });

  // 章扉への組み直しとテキストの挿入を、砂箱へ続けて届ける。
  await port.hold(page.mainFrame(), "relayout", "insert");
  await pick("section");
  await page.getByTestId("slide-insert").click();
  await page.getByTestId("slide-insert-text").click();
  await expect.poll(() => port.held(page.mainFrame(), "insert")).toBe(1);
  await port.release(page.mainFrame());
  await expect(canvas.locator("section.layout-section h1")).toHaveText("三つの課題");
  await expect(added).toHaveCount(1);

  await page.getByTestId("slide-undo").click();
  await expect(added).toHaveCount(0);
  await expect(canvas.locator("section.layout-section h1")).toHaveText("三つの課題");
  await expectMarked("section");
});

test("取り消して同じ HTML に戻っても、取り消したレイアウトの印は付かない", async ({ page }) => {
  const { thumb, pick, expectMarked } = await openRelayoutDeck(page);

  // 元の HTML のまま白紙を選ぶ（組み直しても HTML は変わらない）。印は選んだ白紙に付く。
  await pick("blank");
  await expect(page.getByTestId("slide-undo")).toBeEnabled();
  await expectMarked("blank");
  await page.getByTestId("slide-undo").click();
  await expect(page.getByTestId("slide-undo")).toBeDisabled();
  await expectMarked("content");

  // 表紙 → 白紙 の結果は、最初の HTML と同じになる。
  const before = await thumb().locator("section").evaluate((el) => el.outerHTML);
  await pick("title");
  await expect(thumb().locator("section.layout-title")).toHaveCount(1);
  await pick("blank");
  await expect(thumb().locator("section.layout-content")).toHaveCount(1);
  expect(await thumb().locator("section").evaluate((el) => el.outerHTML)).toBe(before);
  await expectMarked("blank");

  await page.getByTestId("slide-undo").click();
  await expect(thumb().locator("section.layout-title")).toHaveCount(1);
  await expectMarked("title");
  await page.getByTestId("slide-undo").click();
  await expect(thumb().locator("section.layout-content")).toHaveCount(1);
  await expectMarked("content");

  // やり直すと、選んだ印も戻る。
  await page.getByTestId("slide-redo").click();
  await expect(thumb().locator("section.layout-title")).toHaveCount(1);
  await page.getByTestId("slide-redo").click();
  await expect(thumb().locator("section.layout-content")).toHaveCount(1);
  await expectMarked("blank");
});

test("レイアウトを選んですぐ複製しても、組み直した後の本文が複製される", async ({ page }) => {
  // 砂箱の応えを待つ上限（FLUSH_TIMEOUT_MS = 400）で先へ進むと順番を確かめられないので、ここでは時間切れにしない。
  await page.addInitScript(() => {
    const original = window.setTimeout.bind(window);
    window.setTimeout = ((fn: TimerHandler, ms?: number, ...args: unknown[]) =>
      original(fn, ms === 400 ? 30_000 : ms, ...args)) as typeof window.setTimeout;
  });
  const { port, sandbox, canvas, thumb, pick } = await openRelayoutDeck(page);

  // 章扉の保存が届く前に、3 つのカードを選んで複製する。
  await port.hold(sandbox, "slide:changed");
  await pick("section");
  await expect(canvas.locator("section.layout-section")).toHaveCount(1);
  await expect.poll(() => port.held(sandbox, "slide:changed")).toBeGreaterThan(0);
  await port.hold(page.mainFrame(), "relayout", "flush");
  await pick("cards");
  await page.getByTestId("slide-filmstrip").getByRole("option").first().hover();
  await page.getByTestId("slide-thumb-menu").first().click();
  await page.getByTestId("slide-duplicate").click();
  await expect.poll(() => port.held(page.mainFrame(), "flush")).toBe(1);

  // 章扉の保存だけでは複製しない。
  await port.release(sandbox);
  await expect(thumb().locator("section.layout-section")).toHaveCount(1);
  await expect(page.getByTestId("slide-filmstrip").getByRole("option")).toHaveCount(1);

  await port.release(page.mainFrame());
  await expect(page.getByTestId("slide-filmstrip").getByRole("option")).toHaveCount(2);
  await expect(thumb(1).locator(".card h3")).toHaveText(["探す手間", "集計の遅れ"]);
});

test("レイアウトの保存が届く前に別のスライドへ行って戻っても、組み直した本文で開き、続く編集で失われない", async ({ page }) => {
  const { port, sandbox, canvas, thumb, pick } = await openRelayoutDeck(page);
  const strip = page.getByTestId("slide-filmstrip").getByRole("option");
  await page.getByTestId("slide-add").click();
  await expect(strip).toHaveCount(2);
  await expect(canvas.locator("h2")).not.toHaveText("三つの課題");
  await strip.first().click();
  await expect(canvas.locator("h2")).toHaveText("三つの課題");

  // 表紙の保存を砂箱の出口で止めたまま往復する（親は組み直す前の本文で開き直す）。
  await port.hold(sandbox, "slide:changed");
  await pick("title");
  await expect(canvas.locator("section.layout-title")).toHaveCount(1);
  await strip.nth(1).click();
  await expect.poll(() => port.held(sandbox, "slide:changed")).toBeGreaterThan(0);
  await expect(canvas.locator("section.layout-title")).toHaveCount(0);
  await strip.first().click();
  await expect(canvas.locator("h1, h2")).toHaveText("三つの課題");
  await port.release(sandbox);
  await expect(thumb().locator("section.layout-title")).toHaveCount(1);

  // 続けて編集しても、表紙のまま保存される。
  await page.getByTestId("slide-insert").click();
  await page.getByTestId("slide-insert-text").click();
  await expect(thumb().locator("section p")).not.toHaveCount(0);
  await expect(thumb().locator("section.layout-title h1")).toHaveText("三つの課題");
});

/// 砂箱の中のエディタ（e2e 用の限定フック）。
type SandboxEditor = {
  getHtml: (...args: unknown[]) => string;
  getWrapper: () => { find: (q: string) => { addStyle: (s: Record<string, string>) => void }[] };
  UndoManager: { getStack: () => { length: number; maximumStackLength: number } };
};

test("取り消し履歴が上限に達しても、選んだレイアウトの印は残る", async ({ page }) => {
  const { sandbox, pick, expectMarked } = await openRelayoutDeck(page);
  await pick("blank");
  await expect(page.getByTestId("slide-undo")).toBeEnabled();
  await expectMarked("blank");

  // 組み直しの項目が履歴から押し出されるまで、見出しの書式を変える。
  const [length, max] = await sandbox.evaluate(async () => {
    const editor = (window as unknown as { __shikiEditor: SandboxEditor }).__shikiEditor;
    const stack = editor.UndoManager.getStack();
    const heading = editor.getWrapper().find("h2")[0];
    for (let i = 0; i < stack.maximumStackLength + 20; i += 1) heading.addStyle({ color: i % 2 ? "#112233" : "#332211" });
    return [stack.length, stack.maximumStackLength];
  });
  expect(length).toBe(max);
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').first().locator("h2"),
  ).toHaveCSS("color", "rgb(17, 34, 51)");
  await expectMarked("blank");
});

test("レイアウトを選んだ後でも、要素を選ぶだけでは本文を書き出さない", async ({ page }) => {
  const { port, sandbox, canvas, pick } = await openRelayoutDeck(page);
  await port.hold(sandbox, "slide:changed");
  await pick("blank");
  await expect.poll(() => port.held(sandbox, "slide:changed")).toBeGreaterThan(0);
  await port.release(sandbox);

  await sandbox.evaluate(() => {
    const w = window as unknown as { __shikiEditor: SandboxEditor; __htmlReads: number };
    const getHtml = w.__shikiEditor.getHtml.bind(w.__shikiEditor);
    w.__htmlReads = 0;
    w.__shikiEditor.getHtml = (...args) => {
      w.__htmlReads += 1;
      return getHtml(...args);
    };
  });
  // 選んだ要素の種類がツールバーに出る（状態は知らせている）。
  const kind = page.getByTestId("slide-text-kind");
  await canvas.locator("h2").click();
  await expect(kind).toContainText("見出し");
  const heading = await kind.innerText();
  await canvas.locator("li").first().click();
  await expect(kind).not.toHaveText(heading);
  await canvas.locator("h2").click();
  await expect(kind).toHaveText(heading);
  // 選んだことで保存が予約されていれば、ここで本文を書き出す。
  await port.flush();
  expect(await sandbox.evaluate(() => (window as unknown as { __htmlReads: number }).__htmlReads)).toBe(0);
});

/// 160×120 の赤い PNG（画像の挿入に使う）。
const RED_PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAKAAAAB4CAIAAAD6wG44AAAAzklEQVR42u3RAQ0AAAjDsMtBBP6DLHw8TaZgze2ouFgAWIAFWIAFWIAFGLAAC7AAC7AACzBgARZgARZgARZgAQYswAIswAIswAIMWIAFWIAFWIAFGLAAC7AAC7AAC7AAAxZgARZgARZgAQYswAIswAIswAIM2AXAAizAAizAAizAgAVYgAVYgAVYgAELsAALsAALsAALMGABFmABFmABFmDAAizAAizAAizAgAVYgAVYgAVYgAUYsAALsAALsAALMGABFmABFmABFmDALjT35qnpGh2Y76UAAAAASUVORK5CYII=",
  "base64",
);
/// 160×120 の青い PNG（差し替えに使う。赤と中身が違うことで、絵が入れ替わったことを見る）。
const BLUE_PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAKAAAAB4CAIAAAD6wG44AAAAzklEQVR42u3RAQ0AAAjDsJtBGfIxgY+nyRSsmT0VFwsAC7AAC7AAC7AAAxZgARZgARZgAQYswAIswAIswAIswIAFWIAFWIAFWIABC7AAC7AAC7AAAxZgARZgARZgARZgwAIswAIswAIswIAFWIAFWIAFWIABuwBYgAVYgAVYgAUYsAALsAALsAALMGABFmABFmABFmABBizAAizAAizAAgxYgAVYgAVYgAUYsAALsAALsAALsAADFmABFmABFmABBizAAizAAizAAgzYheYe+QK3VeFk9p0AAAAASUVORK5CYII=",
  "base64",
);

test("画像はドライブのファイルを参照して入り、保存する HTML には中身を入れず、読めない画像は印で出す", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const missing = "0b8a4a1e-1111-4222-8333-944455556666";
  const id = await page.evaluate(
    async ({ name, missing }) => {
      const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
      const res = await fetch("/api/slides", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
        body: JSON.stringify({
          parent_id: null,
          name,
          content: {
            version: 1,
            slides: [
              { id: crypto.randomUUID(), html: '<section class="layout-content"><h2>現場の写真</h2><p>説明</p></section>' },
              // 読めない（無い・共有されていない）ファイルを参照する画像。保存に紛れた src は信じない。
              {
                id: crypto.randomUUID(),
                html: `<section class="layout-content"><h2>読めない画像</h2><img data-shiki-node="${missing}" src="data:image/png;base64,AAAA" alt="x"></section>`,
              },
            ],
          },
        }),
      });
      if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
      return ((await res.json()) as { id: string }).id;
    },
    { name: `${uniqueName("slides-image")}.slide`, missing },
  );
  // 共同編集へ送る更新（Yjs）に、画像の中身（data URL）が入らないことを見る。
  const saved = trackSaved(page);
  await page.goto(`/slides/${id}`);

  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("p")).toHaveText("説明", { timeout: 20_000 });
  await canvas.locator("p").click();

  // 挿入 → 画像 → コンピュータから: ドライブへ上げてから、そのファイルを参照して入る。
  await page.getByTestId("slide-insert").click();
  await page.getByTestId("slide-insert-image").click();
  const chooser = page.waitForEvent("filechooser");
  await page.getByTestId("slide-insert-image-upload").click();
  const declared = page.waitForRequest((r) => r.method() === "POST" && new URL(r.url()).pathname === "/api/files");
  await (await chooser).setFiles({ name: "現場の写真.png", mimeType: "image/png", buffer: RED_PNG });
  // スライドがドライブのトップにあるので、画像もトップを明示して上げる（「指定なし」にしない）。
  expect((await declared).postDataJSON().parent_id).toBe("root");

  const img = canvas.locator("img[data-shiki-node]");
  await expect(img).toHaveCount(1, { timeout: 20_000 });
  // 代替テキストにファイル名は入れない（画像を読めない人にも保存した HTML から名前が渡るため）。
  await expect(img).toHaveAttribute("alt", "");
  // 閲覧者本人の権限で読んだ中身が、キャンバスと一覧の両方に出る。
  await expect(img).toHaveAttribute("src", /^data:image\/png;base64,/, { timeout: 20_000 });
  const thumb = page.frameLocator('[data-testid="slide-frame"] iframe').first().locator("img[data-shiki-node]");
  await expect(thumb).toHaveAttribute("src", /^data:image\/png;base64,/, { timeout: 20_000 });
  const node = await img.getAttribute("data-shiki-node");
  expect(node).toMatch(/^[0-9a-f-]{36}$/);
  const redSrc = await img.getAttribute("src");

  // 保存（Yjs への書き込み）には参照だけが入り、中身は入らない。
  await expect.poll(() => saved.html(0), { timeout: 20_000 }).toContain(`data-shiki-node="${node}"`);
  expect(saved.html(0)).not.toContain("data:image");
  expect(saved.sentRaw("data:image")).toBe(false);

  // 選んだ画像を差し替える: 同じ位置の画像が新しいファイルを参照し、前の画像の説明は外れる。
  await img.click();
  await page.getByTestId("slide-image-alt").click();
  await page.getByTestId("slide-image-alt-input").fill("前の画像の説明");
  await page.getByTestId("slide-image-alt-input").press("Enter");
  await expect(img).toHaveAttribute("alt", "前の画像の説明");
  await page.getByTestId("slide-image-replace").click();
  const replacing = page.waitForEvent("filechooser");
  await page.getByTestId("slide-image-replace-upload").click();
  const replaceChooser = await replacing;
  // ファイルを選ぶ間に選択が移っても、選ぶ操作を始めたときの画像を差し替える（新しく入れない）。
  await canvas.locator("p").click();
  await replaceChooser.setFiles({ name: "差し替え.png", mimeType: "image/png", buffer: BLUE_PNG });
  await expect(img).not.toHaveAttribute("data-shiki-node", node!, { timeout: 20_000 });
  await expect(img).toHaveCount(1);
  await expect(img).toHaveAttribute("alt", "");
  // 絵も新しい画像に入れ替わる（キャンバス・一覧とも）。
  await expect.poll(() => img.getAttribute("src"), { timeout: 20_000 }).not.toBe(redSrc);
  await expect(img).toHaveAttribute("src", /^data:image\/png;base64,/);
  await expect.poll(() => thumb.getAttribute("src"), { timeout: 20_000 }).not.toBe(redSrc);
  const replaced = await img.getAttribute("data-shiki-node");
  const blueSrc = await img.getAttribute("src");
  await expect.poll(() => saved.html(0), { timeout: 20_000 }).toContain(`data-shiki-node="${replaced}"`);
  expect(saved.html(0)).not.toContain("data:image");
  expect(saved.sentRaw("data:image")).toBe(false);

  // 元に戻す・やり直すで、参照と絵がそろって戻る・進む。
  await page.getByTestId("slide-undo").click();
  await expect(img).toHaveAttribute("data-shiki-node", node!);
  await expect(img).toHaveAttribute("alt", "前の画像の説明");
  await expect.poll(() => img.getAttribute("src")).toBe(redSrc);
  await page.getByTestId("slide-redo").click();
  await expect(img).toHaveAttribute("data-shiki-node", replaced!);
  await expect.poll(() => img.getAttribute("src")).toBe(blueSrc);

  // 同じ画像を 2 か所に置いていても、選んだ方だけを差し替える（ファイルの参照では区別しない）。
  await img.click();
  await page.getByTestId("slide-element-duplicate").click();
  const both = canvas.locator("img[data-shiki-node]");
  await expect(both).toHaveCount(2);
  await expect(both.nth(1)).toHaveAttribute("data-shiki-node", replaced!);
  await both.nth(1).click();
  await page.getByTestId("slide-image-replace").click();
  const second = page.waitForEvent("filechooser");
  await page.getByTestId("slide-image-replace-upload").click();
  const secondChooser = await second;
  await canvas.locator("p").click();
  await secondChooser.setFiles({ name: "二つ目.png", mimeType: "image/png", buffer: RED_PNG });
  await expect(both.nth(1)).not.toHaveAttribute("data-shiki-node", replaced!, { timeout: 20_000 });
  await expect(both.nth(0)).toHaveAttribute("data-shiki-node", replaced!);
  await expect(both).toHaveCount(2);

  // 読めない画像は、保存に紛れた src ではなく「表示できません」の印で出る（キャンバス・一覧とも）。
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(canvas.locator("h2")).toHaveText("読めない画像");
  const blocked = canvas.locator("img[data-shiki-node]");
  await expect(blocked).toHaveAttribute("src", /^data:image\/svg\+xml/, { timeout: 20_000 });
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').nth(1).locator("img[data-shiki-node]"),
  ).toHaveAttribute("src", /^data:image\/svg\+xml/);
});

test("キャンバスへ画像を貼り付け・ドロップすると、ドライブへ上げてから参照で入る", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name,
        content: {
          version: 1,
          slides: [{ id: crypto.randomUUID(), html: '<section class="layout-content"><h2>見出し</h2><p>説明</p></section>' }],
        },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-paste")}.slide`);
  await page.goto(`/slides/${id}`);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("p")).toHaveText("説明", { timeout: 20_000 });
  await canvas.locator("p").click();

  // キャンバスの文書へ、画像ファイルを持つ貼り付け・ドロップを送る（OS のクリップボード・ドラッグの代わり）。
  const canvasFrame = async () => {
    for (const f of page.frames()) {
      if (f.parentFrame()?.url().includes("/builtin/slide-editor") && (await f.evaluate(() => !!document.querySelector("section")))) {
        return f;
      }
    }
    throw new Error("キャンバスが見つかりません");
  };
  const send = async (kind: "paste" | "drop", files: [Buffer, string][], at = "") =>
    (await canvasFrame()).evaluate(
      ({ kind, list, at }) => {
        const dt = new DataTransfer();
        for (const [b64, name] of list) {
          const bin = atob(b64);
          const u = new Uint8Array(bin.length);
          for (let i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
          dt.items.add(new File([u], name, { type: "image/png" }));
        }
        if (kind === "paste") {
          (document.activeElement ?? document.body).dispatchEvent(
            new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }),
          );
          return;
        }
        const el = document.querySelector(at);
        if (!el) throw new Error(at);
        const r = el.getBoundingClientRect();
        const init = { dataTransfer: dt, bubbles: true, cancelable: true, clientX: r.left + 4, clientY: r.top + r.height / 2 };
        el.dispatchEvent(new DragEvent("dragover", init));
        el.dispatchEvent(new DragEvent("drop", init));
      },
      { kind, list: files.map(([bytes, name]) => [bytes.toString("base64"), name] as const), at },
    );
  const fileName = (fid: string | null) =>
    page.evaluate(async (fid) => ((await (await fetch(`/api/files/${fid}`)).json()) as { name: string }).name, fid);

  // 貼り付け: 選んでいる段落の後ろに入る。名前の無いスクリーンショット（image.png）には日時の名前を付ける。
  await send("paste", [[RED_PNG, "image.png"]]);
  const imgs = canvas.locator("img[data-shiki-node]");
  await expect(imgs).toHaveCount(1, { timeout: 20_000 });
  await expect(imgs.first()).toHaveAttribute("src", /^data:image\/png;base64,/, { timeout: 20_000 });
  await expect(canvas.locator("section > *")).toHaveCount(3);
  await expect(canvas.locator("section > p + img[data-shiki-node]")).toHaveCount(1);
  const pasted = await imgs.first().getAttribute("data-shiki-node");
  // （同じ秒に別の実行が貼り付けていれば、ドライブが連番を付ける）
  expect(await fileName(pasted)).toMatch(/^貼り付けた画像 \d{4}-\d{2}-\d{2} \d{2}\.\d{2}\.\d{2}( \(\d+\))?\.png$/);

  // ドロップ: 落とした位置の要素（見出し）の後ろに、並べた順に入る。アップロードの間に選択が移っても
  // 落とした位置に入る。名前はファイルの名前のまま。
  // 名前は実行ごとに変える（ドライブの最上位に同じ名前があると連番が付く）。
  const first = `${uniqueName("現場の写真")}.png`;
  const second = `${uniqueName("二枚目")}.png`;
  await send("drop", [[BLUE_PNG, first], [RED_PNG, second]], "h2");
  await canvas.locator("p").click();
  await expect(imgs).toHaveCount(3, { timeout: 20_000 });
  await expect(canvas.locator("section > h2 + img + img + p")).toHaveCount(1);
  expect(await fileName(await canvas.locator("section > h2 + img").getAttribute("data-shiki-node"))).toBe(first);
  expect(await fileName(await canvas.locator("section > h2 + img + img").getAttribute("data-shiki-node"))).toBe(second);

  // キャンバスの外（スライドの一覧のサムネイル）へ落としても、タブで開かずに表示中のスライドへ入る。
  await page.getByTestId("slide-filmstrip").getByRole("option").first().evaluate((el, b64) => {
    const bin = atob(b64);
    const u = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
    const dt = new DataTransfer();
    dt.items.add(new File([u], "一覧へ.png", { type: "image/png" }));
    const init = { dataTransfer: dt, bubbles: true, cancelable: true };
    el.dispatchEvent(new DragEvent("dragover", init));
    const drop = new DragEvent("drop", init);
    el.dispatchEvent(drop);
    // 既定の動作（タブでファイルを開く）を止めていること。
    if (!drop.defaultPrevented) throw new Error("ドロップが受けられていない");
  }, RED_PNG.toString("base64"));
  await expect(imgs).toHaveCount(4, { timeout: 20_000 });

  // 画像でない中身は、画像を名乗っていても入れない。
  await send("paste", [[Buffer.from("<html>not an image</html>"), "fake.png"]]);
  // トーストは読み上げ用にも同じ文を一時的に置くので、最初の 1 つを見る。
  await expect(page.getByText("この形式の画像は入れられません").first()).toBeVisible();
  await expect(imgs).toHaveCount(4);

  // 大きすぎる画像は、黙って捨てずに知らせる。
  await (await canvasFrame()).evaluate(() => {
    const dt = new DataTransfer();
    dt.items.add(new File([new Uint8Array(26 * 1024 * 1024)], "big.png", { type: "image/png" }));
    document.body.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
  });
  await expect(page.getByText("画像が大きすぎます").first()).toBeVisible();
  await expect(imgs).toHaveCount(4);

  // 文字を書いている所へ、文字と絵の両方を載せた貼り付け（Office の表など）は文字として入る。
  await canvas.locator("p").dblclick();
  await page.keyboard.press("End");
  await (await canvasFrame()).evaluate((b64) => {
    const bin = atob(b64);
    const u = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
    const dt = new DataTransfer();
    dt.setData("text/plain", "（表の文字）");
    dt.items.add(new File([u], "image.png", { type: "image/png" }));
    (document.activeElement ?? document.body).dispatchEvent(
      new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }),
    );
  }, RED_PNG.toString("base64"));
  await expect(canvas.locator("p")).toContainText("（表の文字）");
  await expect(imgs).toHaveCount(4);
});

test("画像はハンドルで縦横比を保ったまま、置ける場所に収まる大きさまで変えられる", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name,
        content: {
          version: 1,
          slides: [{ id: crypto.randomUUID(), html: '<section class="layout-content"><h2>見出し</h2><p>説明</p></section>' }],
        },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-resize")}.slide`);
  await page.goto(`/slides/${id}`);
  const shell = page.frameLocator('[data-testid="slide-editor-frame"]');
  const canvas = shell.frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("p")).toHaveText("説明", { timeout: 20_000 });
  await canvas.locator("p").click();
  for (const f of page.frames()) {
    if (f.parentFrame()?.url().includes("/builtin/slide-editor") && (await f.evaluate(() => !!document.querySelector("section")))) {
      await f.evaluate((b64) => {
        const bin = atob(b64);
        const u = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
        const dt = new DataTransfer();
        dt.items.add(new File([u], "写真.png", { type: "image/png" }));
        (document.activeElement ?? document.body).dispatchEvent(
          new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }),
        );
      }, RED_PNG.toString("base64"));
    }
  }
  const img = canvas.locator("img[data-shiki-node]");
  await expect(img).toHaveAttribute("src", /^data:image\/png;base64,/, { timeout: 20_000 });
  await img.click();

  /// 画像の要素の大きさ（スライドの px）と、スライドの中身の下端・右端に収まっているか。
  const measure = () =>
    img.evaluate((el: HTMLImageElement) => {
      const s = el.closest("section") as HTMLElement;
      const sr = s.getBoundingClientRect();
      const r = el.getBoundingClientRect();
      return {
        width: el.offsetWidth,
        height: el.offsetHeight,
        inside: r.right <= sr.right + 1 && r.bottom <= sr.bottom + 1,
        styled: el.style.width !== "" && el.style.height !== "",
      };
    });
  const drag = async (handle: string, dx: number, dy: number) => {
    // 選んだ直後はハンドルがまだ描かれていないことがあるので、見えるまで待つ。
    const grip = shell.locator(`.gjs-resizer-h-${handle}`);
    await expect(grip).toBeVisible();
    const box = await grip.boundingBox();
    if (!box) throw new Error(`ハンドル ${handle} が無い`);
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width / 2 + dx, box.y + box.height / 2 + dy, { steps: 8 });
    await page.mouse.up();
  };

  // 角を大きく引きすぎても、スライドの外へ出ず、絵の縦横比（4:3）のまま止まる（枠と絵がずれない）。
  const before = await measure();
  await drag("br", 900, 600);
  await expect.poll(async () => (await measure()).width).toBeGreaterThan(before.width * 1.5);
  const big = await measure();
  expect(big.inside).toBe(true);
  expect(big.styled).toBe(true);
  expect(Math.abs(big.width / big.height - 4 / 3)).toBeLessThan(0.02);

  // 辺のハンドルで幅だけを縮めても、高さが比に合わせて付いてくる。
  await drag("cr", -200, 0);
  await expect.poll(async () => (await measure()).width).toBeLessThan(big.width - 100);
  const narrow = await measure();
  expect(Math.abs(narrow.width / narrow.height - 4 / 3)).toBeLessThan(0.02);

  // 元に戻すと、前の大きさに戻る。
  await page.keyboard.press("Control+z");
  await expect.poll(async () => (await measure()).width).toBe(big.width);

  // 極端に細長い画像（1×1920）でも、引いた後に幅が 0 になって消えない（入れた画像は選ばれている）。
  for (const f of page.frames()) {
    if (f.parentFrame()?.url().includes("/builtin/slide-editor") && (await f.evaluate(() => !!document.querySelector("section")))) {
      await f.evaluate(async () => {
        const c = document.createElement("canvas");
        c.width = 1;
        c.height = 1920;
        const g = c.getContext("2d")!;
        g.fillStyle = "#1d4ed8";
        g.fillRect(0, 0, 1, 1920);
        const blob = await new Promise<Blob>((ok) => c.toBlob((b) => ok(b!), "image/png"));
        const dt = new DataTransfer();
        dt.items.add(new File([blob], "細長い.png", { type: "image/png" }));
        document.body.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
      });
    }
  }
  const thin = canvas.locator("img[data-shiki-node]").nth(1);
  await expect(thin).toHaveAttribute("src", /^data:image\/png;base64,/, { timeout: 20_000 });
  await drag("br", 300, 600);
  await expect.poll(() => thin.evaluate((el: HTMLImageElement) => el.style.height !== "")).toBe(true);
  const kept = await thin.evaluate((el: HTMLImageElement) => {
    const sr = (el.closest("section") as HTMLElement).getBoundingClientRect();
    const r = el.getBoundingClientRect();
    return { width: el.offsetWidth, inside: r.bottom <= sr.bottom + 1 };
  });
  expect(kept.width).toBeGreaterThanOrEqual(1);
  expect(kept.inside).toBe(true);

  // ほかの画像と縦に並んでいても、置ける高さを取りすぎない（戻したときに縦だけ縮んで比がずれない）。
  // 細長い画像を消し、最初の画像を小さくして場所を空けてから、次の画像を大きく引く。
  await page.getByTestId("slide-element-delete").click();
  await expect(canvas.locator("img[data-shiki-node]")).toHaveCount(1);
  await img.click();
  await drag("br", -350, -260);
  await expect.poll(async () => (await measure()).width).toBeLessThan(big.width / 2);
  for (const f of page.frames()) {
    if (f.parentFrame()?.url().includes("/builtin/slide-editor") && (await f.evaluate(() => !!document.querySelector("section")))) {
      await f.evaluate((b64) => {
        const bin = atob(b64);
        const u = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
        const dt = new DataTransfer();
        dt.items.add(new File([u], "三枚目.png", { type: "image/png" }));
        document.body.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
      }, RED_PNG.toString("base64"));
    }
  }
  const second = canvas.locator("img[data-shiki-node]").nth(1);
  await expect(second).toHaveAttribute("src", /^data:image\/png;base64,/, { timeout: 20_000 });
  await drag("br", 900, 600);
  await expect.poll(() => second.evaluate((el: HTMLImageElement) => el.style.height !== "")).toBe(true);
  const shown = await canvas.locator("img[data-shiki-node]").evaluateAll((els) =>
    els.map((el) => {
      const sr = (el.closest("section") as HTMLElement).getBoundingClientRect();
      const r = el.getBoundingClientRect();
      return { ratio: (el as HTMLElement).offsetWidth / (el as HTMLElement).offsetHeight, inside: r.bottom <= sr.bottom + 1 };
    }),
  );
  for (const one of shown) {
    expect(Math.abs(one.ratio - 4 / 3)).toBeLessThan(0.03);
    expect(one.inside).toBe(true);
  }
});

test("ドライブから選ぶときは画像を中身の見えるタイルで並べ、選んだ画像が入る", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  // デッキを専用のフォルダに置く（スライドから上げた画像はデッキと同じフォルダに入る）。
  const folderName = uniqueName("slides-picker");
  const folder = await createFolderApi(page, folderName);
  cleanup.add(() => trashFolderApi(page, folder));
  const id = await page.evaluate(
    async ({ name, parent }) => {
      const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
      const res = await fetch("/api/slides", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
        body: JSON.stringify({
          parent_id: parent,
          name,
          content: {
            version: 1,
            slides: [{ id: crypto.randomUUID(), html: '<section class="layout-content"><h2>写真</h2><p>説明</p></section>' }],
          },
        }),
      });
      if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
      return ((await res.json()) as { id: string }).id;
    },
    { name: `${uniqueName("slides-picker")}.slide`, parent: folder },
  );
  await page.goto(`/slides/${id}`);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("p")).toHaveText("説明", { timeout: 20_000 });
  await canvas.locator("p").click();
  const chooser = page.waitForEvent("filechooser");
  await page.getByTestId("slide-insert").click();
  await page.getByTestId("slide-insert-image").click();
  await page.getByTestId("slide-insert-image-upload").click();
  await (await chooser).setFiles({ name: "選ぶ写真.png", mimeType: "image/png", buffer: RED_PNG });
  const imgs = canvas.locator("img[data-shiki-node]");
  await expect(imgs).toHaveCount(1, { timeout: 20_000 });

  // ドライブから選ぶ: フォルダはタイルで辿れ、画像は名前と一緒に中身（本人の権限で読んだ縮小画像）が見える。
  await page.getByTestId("slide-insert").click();
  await page.getByTestId("slide-insert-image").click();
  await page.getByTestId("slide-insert-image-drive").click();
  const picker = page.getByRole("dialog", { name: "画像を選ぶ" });
  await expect(picker.getByTestId("picker-grid")).toBeVisible();
  await picker.getByRole("button", { name: folderName }).click();
  const tile = picker.getByRole("button", { name: "選ぶ写真.png" });
  await expect(tile.locator("img")).toHaveAttribute("src", /^data:image\/png;base64,/, { timeout: 20_000 });
  // 絵として読めている（CSP で止められたり、壊れた画像になったりしていない）。
  await expect.poll(() => tile.locator("img").evaluate((el: HTMLImageElement) => el.naturalWidth)).toBeGreaterThan(0);
  await tile.click();
  await expect(picker).toBeHidden();
  await expect(imgs).toHaveCount(2, { timeout: 20_000 });
  await expect(imgs.nth(1)).toHaveAttribute("data-shiki-node", (await imgs.nth(0).getAttribute("data-shiki-node"))!);
});

test("写真のレイアウトは空の画像の枠を編集画面だけに見せ、枠へ入れた画像は枠を埋める", async ({ page }) => {
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  const id = await page.evaluate(async (name) => {
    const csrf = decodeURIComponent(/(?:^|;\s*)shiki_csrf=([^;]+)/.exec(document.cookie)?.[1] ?? "");
    const res = await fetch("/api/slides", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
      body: JSON.stringify({
        parent_id: null,
        name,
        content: {
          version: 1,
          slides: [{ id: crypto.randomUUID(), html: '<section class="layout-content"><h2>現場の様子</h2><p>説明</p></section>' }],
        },
      }),
    });
    if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
    return ((await res.json()) as { id: string }).id;
  }, `${uniqueName("slides-photo")}.slide`);
  await page.goto(`/slides/${id}`);
  const canvas = page.frameLocator('[data-testid="slide-editor-frame"]').frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("p")).toHaveText("説明", { timeout: 20_000 });

  // レイアウトの一覧から「写真と説明」を足す。空の枠は編集画面に「画像を入れる」と見える。
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-photo").click();
  const slot = canvas.locator("section.layout-photo > .image-slot");
  await expect(slot).toBeVisible({ timeout: 20_000 });
  // 閲覧の描画（一覧のサムネイル）には空の枠を出さない。
  const thumb = page.frameLocator('[data-testid="slide-frame"] iframe').nth(1);
  await expect(thumb.locator("section.layout-photo")).toHaveCount(1, { timeout: 20_000 });
  await expect(thumb.locator(".image-slot")).toBeHidden();

  // 枠をダブルクリックすると、ドライブから選ぶ入口が開く。
  await slot.dblclick();
  await expect(page.getByRole("dialog", { name: "画像を選ぶ" })).toBeVisible();
  await page.keyboard.press("Escape");

  // 枠を選ぶとツールバーに「画像を入れる」が出て、選んだ画像は枠の位置に入り、枠を埋める。
  // ファイルを選ぶ間に選択が移っても、始めたときの枠に入る。
  await slot.click();
  await page.getByTestId("slide-image-slot").click();
  const chooser = page.waitForEvent("filechooser");
  await page.getByTestId("slide-image-slot-upload").click();
  const fileChooser = await chooser;
  await canvas.locator("section.layout-photo h2").click();
  await fileChooser.setFiles({ name: "現場.png", mimeType: "image/png", buffer: RED_PNG });
  const img = canvas.locator("section.layout-photo > img[data-shiki-node]");
  await expect(img).toHaveAttribute("src", /^data:image\/png;base64,/, { timeout: 20_000 });
  await expect(slot).toHaveCount(0);
  await expect(canvas.locator("section.layout-photo > *")).toHaveCount(2);
  // 枠を埋める（4:3 の画像でも、縦長の枠いっぱいに切り抜いて描く）。大きさはレイアウトが決める。
  const fit = await img.evaluate((el: HTMLImageElement) => ({
    fit: getComputedStyle(el).objectFit,
    tall: el.offsetHeight > el.offsetWidth,
    style: el.getAttribute("style"),
  }));
  expect(fit).toEqual({ fit: "cover", tall: true, style: null });

  // 写真を複製しても写真の隣には並べず、文の段の末尾に入れる（文の段を潰さない）。
  await img.click();
  await page.getByTestId("slide-element-duplicate").click();
  await expect(canvas.locator("section.layout-photo > div > img[data-shiki-node]:last-child")).toHaveCount(1);
  await expect(canvas.locator("section.layout-photo > *")).toHaveCount(2);
  await page.getByTestId("slide-undo").click();
  await expect(canvas.locator("section.layout-photo img[data-shiki-node]")).toHaveCount(1);

  // 写真を選んだまま画像をもう 1 枚入れても、写真の隣には並べず文の段に入れる（文の段を潰さない）。
  await img.click();
  await page.getByTestId("slide-insert").click();
  await page.getByTestId("slide-insert-image").click();
  const more = page.waitForEvent("filechooser");
  await page.getByTestId("slide-insert-image-upload").click();
  await (await more).setFiles({ name: "二枚目.png", mimeType: "image/png", buffer: BLUE_PNG });
  await expect(canvas.locator("section.layout-photo > div > img[data-shiki-node]")).toHaveCount(1, { timeout: 20_000 });
  await expect(canvas.locator("section.layout-photo > *")).toHaveCount(2);
  await page.getByTestId("slide-undo").click();
  await expect(canvas.locator("section.layout-photo img[data-shiki-node]")).toHaveCount(1);

  // 写真のあるスライドを「見出しと箇条書き」へ変えると画像は本文に残り、「全面写真」へ変えると枠に入る。
  await page.getByTestId("slide-filmstrip").getByRole("option").first().click();
  await expect(canvas.locator("h2")).toHaveText("現場の様子");
  await page.getByTestId("slide-filmstrip").getByRole("option").nth(1).click();
  await expect(img).toBeVisible();
  const node = await img.getAttribute("data-shiki-node");
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-content").click();
  await expect(canvas.locator(`section.layout-content > img[data-shiki-node="${node}"]`)).toHaveCount(1);
  await expect(canvas.locator(".image-slot")).toHaveCount(0);
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-cover").click();
  await expect(canvas.locator(`section.layout-cover > img[data-shiki-node="${node}"]`)).toHaveCount(1);
  await expect(canvas.locator(".image-slot")).toHaveCount(0);
  await expect(canvas.locator("section.layout-cover h1")).toHaveText("写真で伝えたいことを1文で");

  // 空の枠へ 2 枚まとめて落とすと、1 枚目は枠を埋め、2 枚目は文の段に入る（写真の隣には並べない）。
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-photo").click();
  await expect(slot).toBeVisible({ timeout: 20_000 });
  let frame = null;
  for (const f of page.frames()) {
    if (f.parentFrame()?.url().includes("/builtin/slide-editor") && (await f.evaluate(() => !!document.querySelector(".image-slot")))) {
      frame = f;
    }
  }
  if (!frame) throw new Error("キャンバスが見つかりません");
  // 2 枚目のアップロードを止めておき、その間に選択を文の段の見出しへ移す。
  let release = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  await page.route("**/api/files", async (route) => {
    if (route.request().method() === "POST" && (route.request().postData() ?? "").includes("文の段へ")) await held;
    await route.fallback();
  });
  await frame.evaluate(
    (list) => {
      const dt = new DataTransfer();
      for (const [b64, name] of list) {
        const bin = atob(b64);
        const u = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
        dt.items.add(new File([u], name, { type: "image/png" }));
      }
      const el = document.querySelector(".image-slot")!;
      const r = el.getBoundingClientRect();
      const init = { dataTransfer: dt, bubbles: true, cancelable: true, clientX: r.left + r.width / 2, clientY: r.top + r.height / 2 };
      el.dispatchEvent(new DragEvent("dragover", init));
      el.dispatchEvent(new DragEvent("drop", init));
    },
    [
      [RED_PNG.toString("base64"), "枠へ.png"],
      [BLUE_PNG.toString("base64"), "文の段へ.png"],
    ],
  );
  await expect(img).toHaveCount(1, { timeout: 20_000 });
  await expect(slot).toHaveCount(0);
  // 枠に入った 1 枚目に続く画像は、選択が移っても文の段の末尾に入る（見出しの直後には入らない）。
  await canvas.locator("section.layout-photo h2").click();
  release();
  await expect(canvas.locator("section.layout-photo > div > img[data-shiki-node]:last-child")).toHaveCount(1, {
    timeout: 20_000,
  });
  await expect(canvas.locator("section.layout-photo h2 + img")).toHaveCount(0);
  await expect(canvas.locator("section.layout-photo > *")).toHaveCount(2);
});

test("挿入の子メニューは斜め移動を保護し、クリックとキー操作を優先する", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 1000 });
  trackCreatedResources(page, cleanup);
  await loginViaKeycloak(page);
  await page.goto("/drive");
  await page.getByRole("button", { name: "新規作成" }).click();
  await page.getByTestId("new-slide").click();
  await page.waitForURL(/\/slides\//, { timeout: 20_000 });
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 20_000 });

  const insert = page.getByTestId("slide-insert");
  const emphasis = page.getByTestId("slide-insert-emphasis");
  const figures = page.getByTestId("slide-insert-figures");
  const lastEmphasis = page.getByTestId("slide-insert-takeaway");
  const chart = page.getByTestId("slide-insert-chart");

  await page.clock.install();
  for (const action of ["diagonal", "dwell", "click", "keyboard", "dismiss"] as const) {
    await insert.click();
    await expect(insert).toHaveAttribute("aria-expanded", "true");
    await emphasis.hover();
    await expect(lastEmphasis).toBeVisible();
    const parent = await emphasis.boundingBox();
    const sibling = await figures.boundingBox();
    const target = await lastEmphasis.boundingBox();
    if (!parent || !sibling || !target) throw new Error("子メニューの位置が取れません");
    const x = parent.x + parent.width / 2;
    const y = parent.y + parent.height / 2;
    const targetX = target.x + target.width / 2;
    const targetY = target.y + target.height / 2;
    const crossY = sibling.y + 4;
    const crossX = x + (targetX - x) * ((crossY - y) / (targetY - y));
    expect(crossX).toBeGreaterThan(sibling.x);
    expect(crossX).toBeLessThan(sibling.x + sibling.width);
    expect(crossY).toBeGreaterThan(sibling.y);
    expect(crossY).toBeLessThan(sibling.y + sibling.height);
    const now = await page.evaluate(() => Date.now());
    await page.clock.pauseAt(new Date(now + 100));
    await page.mouse.move(crossX, crossY, { steps: 4 });
    await page.clock.runFor(160);
    expect(await figures.getAttribute("aria-expanded")).toBe("false");

    if (action === "diagonal") {
      await page.mouse.move(targetX, targetY, { steps: 4 });
      await expect(lastEmphasis).toBeVisible();
      await expect(figures).toHaveAttribute("aria-expanded", "false");
    } else if (action === "dismiss") {
      await page.keyboard.press("Escape");
      await page.clock.runFor(400);
      await expect(insert).toHaveAttribute("aria-expanded", "false");
      await expect(figures).toBeHidden();
    } else if (action === "keyboard") {
      await page.keyboard.press("ArrowRight");
      await page.clock.runFor(400);
      await expect(emphasis).toHaveAttribute("aria-expanded", "true");
      await expect(figures).toHaveAttribute("aria-expanded", "false");
      await expect(page.getByTestId("slide-insert-heading-bar")).toBeFocused();
    } else {
      if (action === "click") {
        // 同じ座標をクリック。locator.click() による中央へのマウス移動を挟まない。
        await page.mouse.down();
        await page.mouse.up();
        expect(await figures.getAttribute("aria-expanded")).toBe("true");
      }
      await page.clock.runFor(400);
      await expect(chart).toBeVisible();
      await expect(lastEmphasis).toBeHidden();
      if (action === "click") await expect(figures).toBeFocused();
    }
    if (action !== "dismiss") await page.keyboard.press("Escape");
    await page.clock.runFor(250);
    await expect(insert).toHaveAttribute("aria-expanded", "false");
    await page.clock.resume();
    // 退場アニメーションで残ったメニューがDOMから外れてから次の操作へ進む。
    await expect(emphasis).toHaveCount(0);
  }
});
