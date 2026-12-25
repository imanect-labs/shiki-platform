import { expect, type Page, test } from "@playwright/test";

import { cleanupQueue, loginViaKeycloak, trackCreatedResources, uniqueName } from "./helpers";

// 画面から作ったスライドをテストの後に片付ける（BUG-126）。
const cleanup = cleanupQueue();
test.beforeEach(({ page }) => trackCreatedResources(page, cleanup));
test.afterEach(() => cleanup.run());

/// スライドの編集ワークスペース: レイアウトを選んで追加・複製・削除の取り消し・テーマ切替・
/// 要素の挿入・スピーカーノートの保存と、プレゼンモードのキーボード操作。
/// エディタバンドル（/builtin）未配備の環境ではスキップ。

const BUILTIN_URL = process.env.E2E_B1_ORIGIN
  ? `${process.env.E2E_B1_ORIGIN}/builtin/slide-editor`
  : "http://localhost:8091/builtin/slide-editor";

test.beforeAll(async () => {
  const res = await fetch(BUILTIN_URL).catch(() => null);
  test.skip(!res?.ok, `エディタバンドル未配備のためスキップ（${BUILTIN_URL}）`);
});

async function newDeck(page: Page, { login = true } = {}) {
  if (login) await loginViaKeycloak(page);
  await page.goto("/drive");
  await page.getByRole("button", { name: "新規作成" }).click();
  await page.getByTestId("new-slide").click();
  // 移った先は重い編集画面で、手元の next dev は初めての組み立てに 20 秒近くかかる。
  await page.waitForURL(/\/slides\/[0-9a-f-]{36}/i, { timeout: 60_000 });
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 20_000 });
  const canvas = page
    .frameLocator('[data-testid="slide-editor-frame"]')
    .frameLocator("iframe.gjs-frame");
  await expect(canvas.locator("h1").first()).toBeVisible({ timeout: 20_000 });
  return canvas;
}

const thumbs = (page: Page) => page.getByTestId("slide-filmstrip").getByRole("option");

test("レイアウト追加・複製・削除の取り消し・テーマ・挿入・ノート", async ({ page }) => {
  const canvas = await newDeck(page);
  await expect(thumbs(page)).toHaveCount(1);

  // レイアウトを選んで追加 → 追加したスライドが選ばれ、ひな形が編集キャンバスに出る。
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-stats").click();
  await expect(thumbs(page)).toHaveCount(2);
  await expect(thumbs(page).nth(1)).toHaveAttribute("aria-selected", "true");
  await expect(canvas.getByText("数字で見る成果")).toBeVisible({ timeout: 15_000 });

  // ⋯ メニューから複製 → 3 枚。
  await thumbs(page).nth(1).hover();
  await page.getByTestId("slide-thumb-menu").nth(1).click();
  await page.getByTestId("slide-duplicate").click();
  await expect(thumbs(page)).toHaveCount(3);

  // 削除 → トーストの「元に戻す」で同じ位置に戻る。
  await thumbs(page).nth(2).hover();
  await page.getByTestId("slide-thumb-menu").nth(2).click();
  await page.getByTestId("slide-remove").click();
  await expect(thumbs(page)).toHaveCount(2);
  await page.getByTestId("slide-undo-remove").click();
  await expect(thumbs(page)).toHaveCount(3);

  // ツールバーの中は ←→（端で折り返す）と Home / End でボタン間を移れる。
  await page.getByTestId("slide-relayout").focus();
  await page.keyboard.press("ArrowRight");
  await expect(page.getByTestId("slide-background")).toBeFocused();
  await page.keyboard.press("End");
  await expect(page.getByTestId("slide-theme")).toBeFocused();
  await page.keyboard.press("ArrowRight");
  await expect(
    page.getByTestId("slide-toolbar").locator("button:not(:disabled):not([tabindex='-1'])").first(),
  ).toBeFocused();
  await page.keyboard.press("ArrowLeft");
  await expect(page.getByTestId("slide-theme")).toBeFocused();

  // テーマ切替 → サムネイル（閲覧用の描画）の地がテーマ色になる。
  await page.getByTestId("slide-theme").click();
  await page.getByTestId("slide-theme-dark").click();
  await page.keyboard.press("Escape");
  const firstThumbBody = page
    .getByTestId("slide-filmstrip")
    .frameLocator('[data-testid="slide-frame"] iframe')
    .first()
    .locator("body");
  await expect
    .poll(() => firstThumbBody.evaluate((b) => getComputedStyle(b).backgroundColor), {
      timeout: 10_000,
    })
    .toBe("rgb(11, 17, 32)");

  // 要素の挿入（選択なし → レイアウトの末尾に入る）。
  await thumbs(page).nth(0).click();
  await page.getByTestId("slide-insert").click();
  await page.getByTestId("slide-insert-card").click();
  await expect(canvas.locator(".card h3", { hasText: "カードの見出し" })).toBeVisible({
    timeout: 10_000,
  });

  // スピーカーノートは保存され、再読込後も残る。
  const note = uniqueName("ノート");
  await page.getByTestId("slide-notes-input").fill(note);
  await page.getByTestId("slide-notes-input").blur();
  await page.waitForTimeout(1_500);
  await page.reload();
  await expect(page.getByTestId("slide-notes-input")).toHaveValue(note, { timeout: 20_000 });
});

test("サムネイルのキー操作: 複製・追加した側へフォーカスが移り、続けて消しても直前の削除が元の位置に戻る", async ({
  page,
}) => {
  await newDeck(page);
  const ids = () => thumbs(page).evaluateAll((els) => els.map((el) => (el as HTMLElement).dataset.slideId));
  await thumbs(page).nth(0).click();
  // 複製・追加したスライドが選ばれ、フォーカスもそこへ移る（続く Delete が元のスライドに掛からない）。
  await page.keyboard.press("ControlOrMeta+D");
  await expect(thumbs(page)).toHaveCount(2);
  await expect(thumbs(page).nth(1)).toHaveAttribute("aria-selected", "true");
  await expect(thumbs(page).nth(1)).toBeFocused();
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(thumbs(page)).toHaveCount(3);
  await expect(thumbs(page).nth(2)).toBeFocused();
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(thumbs(page)).toHaveCount(4);
  await expect(thumbs(page).nth(3)).toBeFocused();
  const before = await ids();

  // 先頭から続けて 3 枚消す → 「元に戻す」は最後に消したものを、消した位置（先頭）へ戻す。
  await thumbs(page).nth(0).click();
  for (let i = 0; i < 3; i++) await page.keyboard.press("Delete", { delay: 30 });
  await expect(thumbs(page)).toHaveCount(1);
  await expect.poll(ids).toEqual([before[3]]);
  // 削除の通知は最後の 1 つだけ残る（前のものは閉じる）。
  await expect(page.getByTestId("slide-undo-remove")).toHaveCount(1);
  await expect(page.getByTestId("slide-undo-remove").locator("..")).toContainText("スライド 1 を削除しました");
  await page.getByTestId("slide-undo-remove").click();
  await expect.poll(ids).toEqual([before[2], before[3]]);
  await expect(thumbs(page).nth(0)).toHaveAttribute("aria-selected", "true");
});

test("サムネイルの ⌘C / ⌘V で別のデッキへスライドを写せ、⌘X は写してから消す", async ({ page }) => {
  // デッキを 2 つ作る（新しいデッキの編集画面は、初回の組み立てに時間がかかる）。
  test.setTimeout(150_000);
  const source = await newDeck(page);
  // 見分けの付く見出しにしてから写す。
  await source.locator("h1").first().dblclick();
  await page.keyboard.press("End");
  await page.keyboard.type("（写す元）");
  await page.keyboard.press("Escape");
  await thumbs(page).nth(0).click();
  // キーはフォーカスのある所へ届く。サムネイルにフォーカスが移ってから押す（キャンバスに残っていると
  // ⌘C はエディタの中の操作になる）。
  await expect(thumbs(page).nth(0)).toBeFocused();
  await page.keyboard.press("ControlOrMeta+C");
  // 書いている途中だった文字も、確定を待って写る（書き直しの間に画面を離れない）。
  await expect(
    page.frameLocator('[data-testid="slide-frame"] iframe').first().locator("h1"),
  ).toContainText("（写す元）", { timeout: 20_000 });
  // 確定を待ってクリップボードを書き直し終えてから画面を移る（書き直しの途中で離れると書き込みが失われる）。
  await expect(page.getByTestId("slide-filmstrip").getByRole("listbox")).not.toHaveAttribute("data-copy-pending");

  // 別のデッキで貼り付けると、選んでいるスライドの後ろに入り、そこが選ばれる。
  const target = await newDeck(page, { login: false });
  await thumbs(page).nth(0).click();
  await expect(thumbs(page).nth(0)).toBeFocused();
  await page.keyboard.press("ControlOrMeta+V");
  await expect(thumbs(page)).toHaveCount(2);
  await expect(thumbs(page).nth(1)).toHaveAttribute("aria-selected", "true");
  await expect(thumbs(page).nth(1)).toBeFocused();
  await expect(target.locator("h1").first()).toContainText("（写す元）");

  // ⌘X は写してから消す（貼り直すと戻る）。先にクリップボードを別の中身にしておき、⌘X が自分で
  // 写したことを確かめる。消えるのは切り取ったスライドで、残るのは元のスライド。
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.evaluate(() => navigator.clipboard.writeText("無関係な文字"));
  await thumbs(page).nth(1).focus();
  await page.keyboard.press("ControlOrMeta+X");
  await expect(thumbs(page)).toHaveCount(1);
  await expect(thumbs(page).nth(0)).toHaveAttribute("aria-selected", "true");
  await expect(target.locator("h1").first()).not.toContainText("（写す元）");
  await thumbs(page).nth(0).focus();
  await page.keyboard.press("ControlOrMeta+V");
  await expect(thumbs(page)).toHaveCount(2);
  await expect(target.locator("h1").first()).toContainText("（写す元）");
  // 貼り付けたスライドへのフォーカスは描画を待って移る。移り終えてから次のキーを向け直す（先に向けると、
  // 後から届いたフォーカスがキーを貼り付けた側へ持っていく）。
  await expect(thumbs(page).nth(1)).toBeFocused();

  // 最後の 1 枚まで切り取っても、そのまま ⌘V で戻せる。
  await thumbs(page).nth(0).focus();
  await page.keyboard.press("ControlOrMeta+X");
  await expect(thumbs(page)).toHaveCount(1);
  // 切り取ると隣のスライドへフォーカスが移り、続く ⌘X はそのスライドに掛かる。
  await expect(thumbs(page).nth(0)).toBeFocused();
  await page.keyboard.press("ControlOrMeta+X");
  await expect(thumbs(page)).toHaveCount(0);
  await expect(page.getByTestId("slide-filmstrip").getByRole("listbox")).toBeFocused();
  await page.keyboard.press("ControlOrMeta+V");
  await expect(thumbs(page)).toHaveCount(1);
  await expect(target.locator("h1").first()).toContainText("（写す元）");
});

test("クリップボードから来たスライドは信用しない: スクリプトは動かず、形の違うものは入れずに知らせる", async ({
  page,
}) => {
  const canvas = await newDeck(page);
  await thumbs(page).nth(0).focus();
  // ほかのページやアプリもこの形式で書ける。合成した貼り付けで、敵対的な中身を流し込む。
  const paste = (raw: string) =>
    page.evaluate((data) => {
      const dt = new DataTransfer();
      dt.setData("application/x-shiki-slides+json", data);
      document.activeElement?.dispatchEvent(
        new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }),
      );
    }, raw);
  await paste(
    JSON.stringify({
      version: 1,
      slides: [
        {
          html:
            '<h1>敵対的</h1><img src="x" onerror="parent.__pwned=1;top.__pwned=1"><script>top.__pwned=1</script>' +
            '<a href="javascript:top.__pwned=1">x</a>',
          notes: "",
          bg: { color: "red;background:url(https://evil.invalid/x)" },
        },
      ],
    }),
  );
  await expect(thumbs(page)).toHaveCount(2);
  await expect(canvas.locator("h1").first()).toHaveText("敵対的");
  await expect(canvas.locator("script")).toHaveCount(0);
  await expect(canvas.locator("img[onerror]")).toHaveCount(0);
  const thumb = page.frameLocator('[data-testid="slide-frame"] iframe').nth(1);
  await expect(thumb.locator("h1")).toHaveText("敵対的");
  await expect(thumb.locator("script, img[onerror], a[href^='javascript']")).toHaveCount(0);
  expect(await page.evaluate(() => (window as unknown as { __pwned?: number }).__pwned)).toBeUndefined();

  // 形の違うもの・上限を超えるものは入れず、入れられなかったことを知らせる。
  for (const raw of [
    "{壊れた JSON",
    JSON.stringify({ version: 2, slides: [{ html: "<p>x</p>", notes: "" }] }),
    JSON.stringify({ version: 1, slides: Array.from({ length: 201 }, () => ({ html: "<p>x</p>", notes: "" })) }),
  ]) {
    await thumbs(page).nth(0).focus();
    await paste(raw);
    await expect(page.getByText("スライドを貼り付けられませんでした").first()).toBeVisible();
    await expect(thumbs(page)).toHaveCount(2);
  }
});

test("キャンバスのキー操作: Esc は編集の確定→選択の解除、⌘B は選んだ要素全体へ、PageDown で次のスライド", async ({
  page,
}) => {
  const canvas = await newDeck(page);
  await page.getByTestId("slide-add").click();
  await expect(thumbs(page)).toHaveCount(2);
  await thumbs(page).nth(0).click();
  const h1 = canvas.locator("h1").first();
  await h1.dblclick();
  await expect(h1).toHaveAttribute("contenteditable", "true");
  // 1 回目の Esc で文字の編集を終え（要素は選んだまま）、2 回目で選択を外す。
  await page.keyboard.press("Escape");
  await expect(h1).not.toHaveAttribute("contenteditable", "true");
  await expect(page.getByTestId("slide-element-delete")).toBeEnabled();
  // 選んだだけの見出しへの ⌘B は、要素全体の太さを切り替える（見出しは既定で太字なので細くなる）。
  await page.keyboard.press("ControlOrMeta+B");
  await expect(h1).toHaveCSS("font-weight", "400");
  await page.keyboard.press("ControlOrMeta+B");
  await expect(h1).toHaveCSS("font-weight", "700");
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("slide-element-delete")).toBeDisabled();
  // キャンバスにフォーカスがあっても PageDown / PageUp でスライドを送れる。
  await page.keyboard.press("PageDown");
  await expect(thumbs(page).nth(1)).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("PageUp");
  await expect(thumbs(page).nth(0)).toHaveAttribute("aria-selected", "true");
});

test("編集中（未確定）の文字も複製に写る", async ({ page }) => {
  const canvas = await newDeck(page);
  const title = uniqueName("編集中");
  // 見出しをダブルクリックで編集し、確定させずにそのまま複製する。
  const h1 = canvas.locator("h1").first();
  await h1.dblclick();
  await page.keyboard.press("ControlOrMeta+A");
  await page.keyboard.type(title);
  await thumbs(page).nth(0).hover();
  await page.getByTestId("slide-thumb-menu").nth(0).click();
  await page.getByTestId("slide-duplicate").click();
  await expect(thumbs(page)).toHaveCount(2);
  await expect(thumbs(page).nth(1)).toHaveAttribute("aria-selected", "true");
  await expect(canvas.locator("h1").first()).toHaveText(title, { timeout: 15_000 });
  // 元のスライドにも同じ内容が確定している。
  await thumbs(page).nth(0).click();
  await expect(canvas.locator("h1").first()).toHaveText(title, { timeout: 15_000 });
});

test("書いている途中の文字は、要素を離れなくても保存され、再読込しても残る", async ({ page }) => {
  const canvas = await newDeck(page);
  const title = uniqueName("途中");
  const h1 = canvas.locator("h1").first();
  await h1.dblclick();
  await page.keyboard.press("ControlOrMeta+A");
  await page.keyboard.type(title);
  // 手を止めて保存が走った後も、キャレットはそのままの位置で書き続けられる。
  await page.waitForTimeout(800);
  await page.keyboard.type("の続き");
  await expect(h1).toHaveText(`${title}の続き`);
  // 要素を離れる前から、一覧のサムネイルに出る（＝文書に入っている）。
  const thumbH1 = page
    .getByTestId("slide-filmstrip")
    .frameLocator('[data-testid="slide-frame"] iframe')
    .first()
    .locator("h1");
  await expect(thumbH1).toHaveText(`${title}の続き`, { timeout: 10_000 });
  await page.waitForTimeout(1_500);
  await page.reload();
  await expect(canvas.locator("h1").first()).toHaveText(`${title}の続き`, { timeout: 20_000 });

  // 書き終えた後の取り消し 1 回で、書く前に戻る（途中の保存が取り消しの記録を崩さない）。
  await canvas.locator("h1").first().dblclick();
  await page.keyboard.press("End");
  await page.keyboard.type("追記");
  await page.waitForTimeout(800);
  await page.keyboard.press("Escape");
  await expect(canvas.locator("h1").first()).toHaveText(`${title}の続き追記`);
  await canvas.locator("h1").first().click();
  await page.keyboard.press("ControlOrMeta+Z");
  await expect(canvas.locator("h1").first()).toHaveText(`${title}の続き`);
});

test("外から貼り付けた文字は強調と改行だけを残し、元の書式・表・画像を持ち込まない", async ({ page }) => {
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  const canvas = await newDeck(page);
  // 他の文書からのコピー（フォント・大きさ・色の付いた span、段落、表、画像、リンク）。
  const html =
    '<span style="font-family: Arial; font-size: 40px; color: rgb(255, 0, 0); background-color: yellow">貼り付け</span>' +
    '<span style="font-weight: 700">太字</span><div style="margin: 30px">二行目</div>' +
    '<img src="https://example.com/x.png"><table><tr><td>セル</td></tr></table>';
  await page.evaluate(async (h) => {
    await navigator.clipboard.write([
      new ClipboardItem({
        "text/html": new Blob([h], { type: "text/html" }),
        "text/plain": new Blob(["貼り付け太字\n二行目\nセル"], { type: "text/plain" }),
      }),
    ]);
  }, html);
  const h1 = canvas.locator("h1").first();
  await h1.dblclick();
  await page.keyboard.press("ControlOrMeta+A");
  await page.keyboard.press("ControlOrMeta+V");
  // 見出しは 1 行に収め、太字だけを残す（書式・表・画像は持ち込まない）。
  await expect(h1).toHaveText("貼り付け太字 二行目 セル");
  await expect(h1.locator("strong")).toHaveText("太字");
  await expect(h1.locator("span, div, table, img")).toHaveCount(0);
  await expect(h1).not.toHaveCSS("font-family", /Arial/);
  // 取り消し 1 回で貼り付け前に戻る。
  await page.keyboard.press("ControlOrMeta+Z");
  await expect(h1).not.toContainText("貼り付け");

  // 文字だけの貼り付けは、タグに見える文字も文字のまま 1 度だけ入る（マークアップにしない）。
  const plain = '<img src="x" onerror="window.__pasted = 1">\n二行目';
  await page.evaluate(async (t) => {
    await navigator.clipboard.write([new ClipboardItem({ "text/plain": new Blob([t], { type: "text/plain" }) })]);
  }, plain);
  await page.keyboard.press("ControlOrMeta+A");
  await page.keyboard.press("ControlOrMeta+V");
  await expect(h1).toHaveText('<img src="x" onerror="window.__pasted = 1"> 二行目');
  await expect(h1.locator("img")).toHaveCount(0);
});

test("箇条書きの項目へ複数行を貼り付けると、行ごとの項目に分かれて保存される", async ({ page }) => {
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  const canvas = await newDeck(page);
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-content").click();
  const items = canvas.locator("ul > li");
  await expect(items.first()).toBeVisible({ timeout: 15_000 });
  const before = await items.count();
  await page.evaluate(async () => {
    await navigator.clipboard.write([
      new ClipboardItem({ "text/plain": new Blob(["行その1\n行その2\n行その3"], { type: "text/plain" }) }),
    ]);
  });
  await items.first().dblclick();
  await page.keyboard.press("ControlOrMeta+A");
  await page.keyboard.press("ControlOrMeta+V");
  await expect(items).toHaveCount(before + 2);
  await expect(items.nth(0)).toHaveText("行その1");
  await expect(items.nth(1)).toHaveText("行その2");
  await expect(items.nth(2)).toHaveText("行その3");
  // 確定せずに再読込しても、分かれた項目のまま残る。
  await page.waitForTimeout(1_500);
  await page.reload();
  await thumbs(page).nth(1).click();
  await expect(canvas.locator("ul > li").nth(2)).toHaveText("行その3", { timeout: 20_000 });
  await expect(canvas.locator("ul > li").nth(1)).toHaveText("行その2");
});

test("外からのドロップは部品にせず、書いている文字の中へは書式を落として入れる", async ({ page }) => {
  const canvas = await newDeck(page);
  const drop = (target: string, editing: boolean) =>
    canvas.locator(target).first().evaluate(async (el, editing) => {
      const win = el.ownerDocument.defaultView as Window & typeof globalThis;
      const rect = el.getBoundingClientRect();
      const fire = (type: string) => {
        const dt = new win.DataTransfer();
        dt.setData("text/html", '<div style="font-size: 60px; color: red">外の<b>太字</b></div><img src="x">');
        dt.setData("text/plain", "外の太字");
        const at = editing
          ? { clientX: rect.left + 2, clientY: rect.top + rect.height / 2 }
          : { clientX: rect.left + 20, clientY: rect.bottom - 4 };
        el.dispatchEvent(new win.DragEvent(type, { dataTransfer: dt, bubbles: true, cancelable: true, ...at }));
      };
      for (const type of editing ? ["drop"] : ["dragenter", "dragover", "drop"]) {
        fire(type);
        await new Promise((r) => setTimeout(r, 100));
      }
    }, editing);
  // 文字を書いていない所（箇条書きの入れ物）へ落としても、何も入らない。
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-content").click();
  await expect(canvas.locator("ul").first()).toBeVisible({ timeout: 15_000 });
  await drop("ul", false);
  await page.waitForTimeout(500);
  await expect(canvas.getByText("外の")).toHaveCount(0);
  await expect(canvas.locator("img")).toHaveCount(0);
  // 書いている見出しへ落とすと、太字だけを残して 1 行で入る。
  await thumbs(page).nth(0).click();
  const h1 = canvas.locator("h1").first();
  await expect(h1).toBeVisible({ timeout: 15_000 });
  await h1.dblclick();
  await drop("h1", true);
  await expect(h1).toContainText("外の太字");
  await expect(h1.locator("strong")).toHaveText("太字");
  await expect(h1.locator("div, img")).toHaveCount(0);
});

test("要素を複製すると複製した側が選ばれ、続く書式は複製に掛かる", async ({ page }) => {
  const canvas = await newDeck(page);
  // 読み込み直後のクリックはエディタの初期化と競合して選択されないことがあるので、選択が
  // ツールバーに届く（複製が押せる）まで押し直す。
  const duplicate = page.getByTestId("slide-element-duplicate");
  await expect(async () => {
    await canvas.locator("h1").first().click();
    await expect(duplicate).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await duplicate.click();
  await expect(canvas.locator("h1")).toHaveCount(2, { timeout: 10_000 });
  const fontSize = (i: number) =>
    canvas.locator("h1").nth(i).evaluate((el) => getComputedStyle(el).fontSize);
  const before = await fontSize(0);
  await page.getByTestId("slide-font-size").click();
  await page.getByRole("menuitem", { name: "20", exact: true }).click();
  await expect.poll(() => fontSize(1), { timeout: 10_000 }).toBe("20px");
  expect(await fontSize(0)).toBe(before);
});

test("付けた文字色は、開き直してから他の要素を編集しても失われない", async ({ page }) => {
  const canvas = await newDeck(page);
  const red = "rgb(220, 38, 38)";
  const h1 = canvas.locator("h1").first();
  const color = page.getByTestId("slide-text-color");
  await expect(async () => {
    await h1.click();
    await expect(color).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await color.click();
  await page.getByRole("button", { name: "#dc2626" }).click();
  await expect(h1).toHaveCSS("color", red);
  const thumb = page.frameLocator('[data-testid="slide-frame"] iframe').first();
  await expect(thumb.locator("h1").first()).toHaveCSS("color", red, { timeout: 15_000 });

  // 開き直すと、保存した HTML（style 属性つき）からキャンバスを組み直す。その色がキャンバスに出る。
  await page.reload();
  await expect(h1).toHaveCSS("color", red, { timeout: 30_000 });

  // 同じスライドの別の要素を編集して保存させても、見出しの色は HTML に残る（見出しを複製し、
  // 複製の側の大きさを変える）。
  const duplicate = page.getByTestId("slide-element-duplicate");
  await expect(async () => {
    await h1.click();
    await expect(duplicate).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await duplicate.click();
  await expect(canvas.locator("h1")).toHaveCount(2, { timeout: 10_000 });
  await page.getByTestId("slide-font-size").click();
  await page.getByRole("menuitem", { name: "20", exact: true }).click();
  await expect(thumb.locator("h1").nth(1)).toHaveCSS("font-size", "20px", { timeout: 15_000 });
  await expect(thumb.locator("h1").first()).toHaveCSS("color", red);
  await expect(h1).toHaveCSS("color", red);
});

test("図の値: 棒の長さを変えて保存され、数値の比に戻せる。工程表の帯は 12 列に収まる", async ({ page }) => {
  const canvas = await newDeck(page);
  const figure = page.getByTestId("slide-figure");
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-chart").click();
  // 閉じかけの一覧の上をクリックすると別のレイアウトを足してしまう。
  await expect(page.getByTestId("slide-layout-gallery")).toBeHidden();
  const bar = canvas.locator(".chart-bar").first();
  await expect(bar).toHaveClass(/\bh-40\b/, { timeout: 10_000 });
  // 図の外（見出し）を選んでいる間は押せない。
  await canvas.locator("h2").first().click();
  await expect(figure).toBeDisabled();
  await expect(async () => {
    await bar.click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  // 要素の操作バーは、棒の真上の値の文字に被らない位置に出る（被ると値を読めず、押せない）。
  const sandbox = page.frameLocator('[data-testid="slide-editor-frame"]');
  const toolbar = sandbox.locator(".gjs-toolbar").filter({ has: sandbox.locator(".gjs-toolbar-item") });
  await expect(toolbar).toBeVisible();
  await expect
    .poll(async () => {
      const t = await toolbar.boundingBox();
      const v = await canvas.locator(".chart-value").first().boundingBox();
      if (!t || !v) return "no-box";
      const b = await bar.boundingBox();
      if (!b) return "no-box";
      const hit = t.x < v.x + v.width && t.x + t.width > v.x && t.y < v.y + v.height && t.y + t.height > v.y;
      // 棒の上は値、下は年の文字なので、棒の横（右）に出る。
      return hit ? "overlap" : t.x >= b.x + b.width ? "right" : "elsewhere";
    })
    .toBe("right");
  await figure.click();
  await expect(page.getByTestId("slide-figure-bar-value")).toHaveText("40%");
  await page.getByTestId("slide-figure-bar-up").click();
  await expect(bar).toHaveClass(/\bh-45\b/);
  await expect(page.getByTestId("slide-figure-bar-value")).toHaveText("45%");

  // 再読込後も残る（クラスとして保存される）。
  await page.waitForTimeout(1_500);
  await page.reload();
  await expect(page.getByTestId("slide-editor-frame")).toBeVisible({ timeout: 20_000 });
  await thumbs(page).nth(1).click();
  await expect(canvas.locator(".chart-bar").first()).toHaveClass(/\bh-45\b/, { timeout: 20_000 });

  // 数値（40・65・100）の比に戻す。
  await expect(async () => {
    await canvas.locator(".chart-bar").first().click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await page.getByTestId("slide-figure-fit").click();
  await expect(canvas.locator(".chart-bar").first()).toHaveClass(/\bh-40\b/);
  await page.keyboard.press("Escape");

  // 値を書き換えると、棒は数値の比に合わせ直される（40 → 100 で最大と並ぶ）。
  const value = canvas.locator(".chart-value").first();
  // テキスト編集（contenteditable）に入ってから打つ（入る前の打鍵は捨てられる）。
  await expect(async () => {
    await value.dblclick();
    await expect(value).toHaveAttribute("contenteditable", "true", { timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.type("100社");
  await canvas.locator("h2").first().click();
  await expect(value).toHaveText("100社");
  await expect(canvas.locator(".chart-bar").first()).toHaveClass(/\bh-100\b/);

  // 長さは 1% 刻みで値の比どおりに描く（72 は 70 に丸めない）。高さも最大の棒の 72% になる。
  await expect(async () => {
    await value.dblclick();
    await expect(value).toHaveAttribute("contenteditable", "true", { timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.type("72社");
  await canvas.locator("h2").first().click();
  const firstBar = canvas.locator(".chart-bar").first();
  await expect(firstBar).toHaveClass(/\bh-72\b/);
  const heights = async () =>
    Promise.all([firstBar, canvas.locator(".chart-bar").nth(2)].map(async (b) => (await b.boundingBox())?.height ?? 0));
  await expect.poll(async () => {
    const [h72, h100] = await heights();
    return Math.round((h72 / h100) * 100);
  }).toBe(72);
  // 図の操作のボタンは 5 の倍数へ送る（72 → 75 → 70）。1 ずつでは押しても見た目が変わらない。
  await expect(async () => {
    await firstBar.click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await expect(page.getByTestId("slide-figure-bar-value")).toHaveText("72%");
  await page.getByTestId("slide-figure-bar-up").click();
  await expect(firstBar).toHaveClass(/\bh-75\b/);
  await page.getByTestId("slide-figure-bar-down").click();
  await expect(firstBar).toHaveClass(/\bh-70\b/);
  await page.keyboard.press("Escape");

  // 工程表: 8 列目から 5 列の帯を 1 列後ろへ → 12 列に収まるよう期間が詰まる。
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-gantt").click();
  await expect(page.getByTestId("slide-layout-gallery")).toBeHidden();
  const last = canvas.locator(".gantt-bar").nth(2);
  await expect(last).toHaveClass(/\bfrom-8\b/, { timeout: 10_000 });
  await expect(async () => {
    await last.click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  // 列番号だけでは期間が分からないので、帯の両端の上にある目盛りの文字を添える。
  await expect(page.getByTestId("slide-figure-from-hint")).toHaveText("7〜9月");
  await expect(page.getByTestId("slide-figure-span-hint")).toHaveText("10〜12月 まで");
  await page.getByTestId("slide-figure-from-up").click();
  await expect(last).toHaveClass(/\bfrom-9\b/);
  await expect(last).toHaveClass(/\bspan-4\b/);
  await expect(page.getByTestId("slide-figure-span-up")).toBeDisabled();
});

test("グラフのデータ: 表で項目・値・強調・順を直すと、棒が値の比で組み直り、取り消し 1 回で戻る", async ({ page }) => {
  const canvas = await newDeck(page);
  const figure = page.getByTestId("slide-figure");
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-hbars").click();
  await expect(page.getByTestId("slide-layout-gallery")).toBeHidden();
  await expect(canvas.locator(".hbar")).toHaveCount(3, { timeout: 10_000 });
  await expect(async () => {
    await canvas.locator(".hbar-fill").first().click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await page.getByTestId("slide-figure-data").click();

  const sheet = page.getByTestId("slide-chart-data");
  await expect(sheet).toBeVisible();
  const labels = sheet.getByTestId("slide-chart-data-label");
  const values = sheet.getByTestId("slide-chart-data-value");
  const strong = sheet.getByTestId("slide-chart-data-strong");
  // グラフの今の行がそのまま出る（値は単位込みの見えるとおりの文字）。開くと最初の項目名に入る。
  await expect(labels).toHaveCount(3);
  await expect(labels.nth(0)).toBeFocused();
  await expect(labels.nth(0)).toHaveValue("項目A");
  await expect(values.nth(0)).toHaveValue("80%");
  await expect(strong.nth(0)).toHaveAttribute("aria-checked", "true");
  await expect(strong.nth(1)).toHaveAttribute("aria-checked", "false");
  // 変えるまでは反映できない。
  await expect(sheet.getByTestId("slide-chart-data-apply")).toBeDisabled();

  // 項目名と値を直し、最後の行で Enter → 行が増えて同じ列に移る（表計算と同じ動き）。
  await labels.nth(0).fill("東京");
  await values.nth(2).fill("40%");
  await values.nth(2).press("Enter");
  await expect(labels).toHaveCount(4);
  await expect(values.nth(3)).toBeFocused();
  await values.nth(3).fill("20%");
  await labels.nth(3).fill("福岡");
  await strong.nth(3).click();
  // 反映前に、値で決まる棒の長さを表の中に描く（値がすべて % で最大の 80 が 50 以上なので、100% を全長にして 20% は 20%）。
  await expect(sheet.getByTestId("slide-chart-data-bar").nth(3)).toHaveAttribute("style", /width: 20%/);
  // 単位が揃わない間は、棒の長さを変えないと伝える。
  await values.nth(1).fill("48件");
  await expect(sheet.getByTestId("slide-chart-data-unfit")).toBeVisible();
  await values.nth(1).fill("48%");
  await expect(sheet.getByTestId("slide-chart-data-unfit")).toBeHidden();
  // Alt+↑ で行を 1 つ上へ（福岡を 3 行目へ）。フォーカスは動かした行に付いていく。
  await labels.nth(3).press("Alt+ArrowUp");
  await expect(labels.nth(2)).toHaveValue("福岡");
  await expect(labels.nth(2)).toBeFocused();
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();

  // スライドの部品が表どおりの順に組み直り、棒は % の値のまま（80・48・20・40 → w-80・w-48・w-20・w-40）になる。
  await expect(canvas.locator(".hbar-label")).toHaveText(["東京", "項目B", "福岡", "項目C"]);
  await expect(canvas.locator(".hbar-value").nth(2)).toHaveText("20%");
  await expect(canvas.locator(".hbar-value").nth(2).locator(".unit")).toHaveText("%");
  await expect(canvas.locator(".hbar-fill").nth(2)).toHaveClass(/\bw-20\b/);
  await expect(canvas.locator(".hbar-fill").nth(3)).toHaveClass(/\bw-40\b/);
  await expect(canvas.locator(".hbar").nth(2)).not.toHaveClass(/\bdim\b/);
  await expect(
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(1).getByText("福岡"),
  ).toBeVisible({ timeout: 10_000 });

  // 取り消し 1 回で、組み直す前の 3 行に戻る。
  await page.getByTestId("slide-undo").click();
  await expect(canvas.locator(".hbar-label")).toHaveText(["項目A", "項目B", "項目C"]);
  await expect(canvas.locator(".hbar-fill").nth(2)).toHaveClass(/\bw-28\b/);
});

test("グラフの値の読み方: .5 は 0.5、全角の数字・小数点も読み、全角のマイナスは負の値として棒を変えない（表の見本と反映後が一致する）", async ({
  page,
}) => {
  const canvas = await newDeck(page);
  const figure = page.getByTestId("slide-figure");
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-hbars").click();
  await expect(page.getByTestId("slide-layout-gallery")).toBeHidden();
  await expect(canvas.locator(".hbar")).toHaveCount(3, { timeout: 10_000 });
  const sheet = page.getByTestId("slide-chart-data");
  const values = sheet.getByTestId("slide-chart-data-value");
  const previews = sheet.getByTestId("slide-chart-data-bar");
  const openSheet = async (part: string) => {
    await expect(async () => {
      await canvas.locator(part).first().click();
      await expect(figure).toBeEnabled({ timeout: 1_000 });
    }).toPass({ timeout: 15_000 });
    await figure.click();
    await page.getByTestId("slide-figure-data").click();
    await expect(sheet).toBeVisible();
  };

  // 横棒: `.5`・全角の `．２５`・`0.25` は 0.5 : 0.25 : 0.25 として、表の見本も反映後の棒も 100 : 50 : 50。
  // 値の文字は書いたとおりに残す。
  await openSheet(".hbar-fill");
  for (const [i, v] of [".5%", "．２５％", "0.25%"].entries()) await values.nth(i).fill(v);
  await expect(sheet.getByTestId("slide-chart-data-unfit")).toHaveCount(0);
  for (const [i, w] of [100, 50, 50].entries()) await expect(previews.nth(i)).toHaveAttribute("style", new RegExp(`width: ${w}%`));
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  for (const [i, w] of [100, 50, 50].entries()) await expect(canvas.locator(".hbar-fill").nth(i)).toHaveClass(new RegExp(`\\bw-${w}\\b`));
  await expect(canvas.locator(".hbar-value")).toHaveText([".5%", "．２５％", "0.25%"]);

  // 縦棒に組み替えても同じ比のまま。全角のマイナス（－）は半角の - と同じく負の値として扱い、棒の長さは
  // 決め直さない（表の見本も出さず、反映後の棒も今のまま）。
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-chart").click();
  const bars = canvas.locator(".chart-bar");
  await expect(bars).toHaveCount(3, { timeout: 10_000 });
  for (const [i, h] of [100, 50, 50].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
  await openSheet(".chart-bar");
  for (const [i, v] of ["－２０万円", "－１０万円", "5万円"].entries()) await values.nth(i).fill(v);
  await expect(sheet.getByTestId("slide-chart-data-unfit")).toBeVisible();
  await expect(previews).toHaveCount(0);
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  await expect(canvas.locator(".chart-value")).toHaveText(["－２０万円", "－１０万円", "5万円"]);
  for (const [i, h] of [100, 50, 50].entries()) await expect(bars.nth(i)).toHaveClass(new RegExp(`\\bh-${h}\\b`));
});

test("折れ線グラフ: 点を線で結び、表で値を直すと点の高さが比に合い、縦棒に組み替えても値が残る", async ({ page }) => {
  const canvas = await newDeck(page);
  const figure = page.getByTestId("slide-figure");
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-line-chart").click();
  await expect(page.getByTestId("slide-layout-gallery")).toBeHidden();
  const dots = canvas.locator(".line-dot");
  await expect(dots).toHaveCount(5, { timeout: 10_000 });
  await expect(page.getByTestId("slide-relayout")).toBeEnabled();

  // 各点から引いた線分の終わりが、次の点の中心に届く（最後の点からは引かない）。値の文字は、隣の点へ
  // 向かう線分の、文字の端での高さより上にある（谷の点でも線が文字に掛からない）。
  const geometry = () =>
    dots.evaluateAll((els) =>
      els.map((el) => {
        const r = el.getBoundingClientRect();
        const center = { x: r.left + r.width / 2, y: r.top };
        const seg = getComputedStyle(el, "::before");
        const v = el.parentElement!.querySelector(".line-value")!.getBoundingClientRect();
        const value = { left: v.left, right: v.right, bottom: v.bottom };
        if (seg.content === "none") return { center, end: null, value };
        const [a, b] = (/matrix\(([^)]+)\)/.exec(seg.transform)?.[1] ?? "1,0").split(",").map(Number);
        // 線分は点の縁（半径 9px）から次の点の縁まで。キャンバスは縮めて描くので、その比を掛ける。
        const k = el.closest("section")!.getBoundingClientRect().height / 720;
        const len = (parseFloat(seg.width) + 18) * k;
        return { center, end: { x: center.x + a * len, y: center.y + b * len }, value };
      }),
    );
  type Point = { x: number; y: number };
  // 2 点を結ぶ線の、x での高さ（x は 2 点の間に収める）。
  const lineY = (p: Point, q: Point, x: number) => {
    const t = Math.min(1, Math.max(0, (x - p.x) / (q.x - p.x)));
    return p.y + (q.y - p.y) * t;
  };
  const expectDrawn = async () =>
    expect(async () => {
      const g = await geometry();
      for (let i = 0; i < g.length; i++) {
        const { center, end, value } = g[i];
        if (i < g.length - 1) {
          const next = g[i + 1].center;
          expect(Math.abs(end!.x - next.x)).toBeLessThan(2);
          expect(Math.abs(end!.y - next.y)).toBeLessThan(2);
          expect(value.bottom).toBeLessThan(lineY(center, next, value.right));
        } else expect(end).toBeNull();
        if (i > 0) expect(value.bottom).toBeLessThan(lineY(g[i - 1].center, center, value.left));
        expect(value.bottom).toBeLessThan(center.y - 8);
      }
    }).toPass({ timeout: 10_000 });
  await expectDrawn();
  // 値が大きい点ほど上にある（2021年 120万人 → 2025年 470万人）。
  const first = await geometry();
  expect(first[0].center.y).toBeGreaterThan(first[4].center.y);

  // 値の文字を選んでも図の操作が開き、表で値を直すと点の高さが値の比（470 が最大）に合う。
  await expect(async () => {
    await canvas.locator(".line-value").nth(1).click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  const sheet = page.getByTestId("slide-chart-data");
  await expect(sheet.getByRole("columnheader", { name: "高さ" })).toBeVisible();
  const values = sheet.getByTestId("slide-chart-data-value");
  await expect(values).toHaveCount(5);
  await expect(values.nth(4)).toHaveValue("470万人");
  await values.nth(0).fill("47万人");
  // 真ん中を谷にする（180 → 47 → 330 の間で、点から上る線が両側にある）。
  await values.nth(2).fill("47万人");
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  await expect(dots.nth(0)).toHaveClass(/\bh-10\b/);
  await expect(dots.nth(2)).toHaveClass(/\bh-10\b/);
  await expect(canvas.locator(".line-value").nth(0)).toHaveText("47万人");
  await expectDrawn();

  // 縦棒に組み替えると、項目・値・長さ・強調の印がそのまま棒になる。
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-chart").click();
  await expect(canvas.locator(".chart-bar")).toHaveCount(5, { timeout: 10_000 });
  await expect(canvas.locator(".chart-bar").nth(0)).toHaveClass(/\bh-10\b/);
  await expect(canvas.locator(".chart-bar").nth(2)).toHaveClass(/\bh-10\b/);
  await expect(canvas.locator(".chart-value").nth(0)).toHaveText("47万人");
  await expect(canvas.locator(".chart-col").nth(4)).not.toHaveClass(/\bdim\b/);
  await expect(canvas.locator(".chart-col").nth(0)).toHaveClass(/\bdim\b/);

  // 折れ線に戻し、全点を 0 にすると、表の見本も反映後の点もどれも最も低い高さになり、線は水平になる
  // （高さを今のままにして、文字だけを 0 に書き換えない）。
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-line-chart").click();
  await expect(dots).toHaveCount(5, { timeout: 10_000 });
  await expect(async () => {
    await canvas.locator(".line-value").nth(1).click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  for (let i = 0; i < 5; i++) await values.nth(i).fill("0万人");
  await expect(sheet.getByTestId("slide-chart-data-unfit")).toHaveCount(0);
  const previews = sheet.getByTestId("slide-chart-data-bar");
  await expect(previews).toHaveCount(5);
  for (let i = 0; i < 5; i++) await expect(previews.nth(i)).toHaveAttribute("style", /width: 1%/);
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  for (let i = 0; i < 5; i++) await expect(dots.nth(i)).toHaveClass(/\bh-1\b/);
  await expect(canvas.locator(".line-value").nth(4)).toHaveText("0万人");
  await expect(async () => {
    const ys = (await geometry()).map((g) => g.center.y);
    for (const y of ys) expect(Math.abs(y - ys[0])).toBeLessThan(1);
  }).toPass({ timeout: 10_000 });
});

test("構成比: 片は値の割合で輪を分け、表で値を直すと割合と始まりが組み直り、横棒に組み替えても値が残る", async ({ page }) => {
  const canvas = await newDeck(page);
  const figure = page.getByTestId("slide-figure");
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-donut").click();
  await expect(page.getByTestId("slide-layout-gallery")).toBeHidden();
  const slices = canvas.locator(".donut-slice");
  await expect(slices).toHaveCount(4, { timeout: 10_000 });

  // 各片の割合（--p）と始まり（--at）。片はどれも同じ正方形の輪で、凡例より左に重なる。
  const read = () =>
    slices.evaluateAll((els) =>
      els.map((el) => {
        const cs = getComputedStyle(el);
        const r = el.getBoundingClientRect();
        const label = el.parentElement!.querySelector(".donut-label")!.getBoundingClientRect();
        return {
          p: Number(cs.getPropertyValue("--p")),
          at: Number(cs.getPropertyValue("--at")),
          box: { left: r.left, top: r.top, w: r.width, h: r.height },
          labelLeft: label.left,
        };
      }),
    );
  const expectRing = async (p: number[], at: number[]) =>
    expect(async () => {
      const g = await read();
      expect(g.map((s) => s.p)).toEqual(p);
      expect(g.map((s) => s.at)).toEqual(at);
      for (const s of g) {
        expect(Math.abs(s.box.w - s.box.h)).toBeLessThan(1);
        expect(Math.abs(s.box.left - g[0].box.left)).toBeLessThan(1);
        expect(Math.abs(s.box.top - g[0].box.top)).toBeLessThan(1);
        expect(s.box.left + s.box.w).toBeLessThan(s.labelLeft);
      }
    }).toPass({ timeout: 10_000 });
  await expectRing([42, 27, 18, 13], [0, 42, 69, 87]);

  // 片は 1 つだけ増減しない（合計が 100 に決まっている）ので、図の操作に長さの増減は出さない。
  await expect(async () => {
    await canvas.locator(".donut-value").nth(1).click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await expect(page.getByTestId("slide-figure-bar")).toHaveCount(0);
  await expect(page.getByTestId("slide-figure-fit")).toHaveText("割合を数値に合わせる");
  await page.getByTestId("slide-figure-data").click();
  const sheet = page.getByTestId("slide-chart-data");
  await expect(sheet.getByRole("columnheader", { name: "割合" })).toBeVisible();
  const values = sheet.getByTestId("slide-chart-data-value");
  await expect(values).toHaveCount(4);
  await expect(sheet.getByTestId("slide-chart-data-total")).toHaveCount(0);

  // % の合計が 100 でなければ知らせる（片は値の比で描く）。100 に揃えると消える。
  await values.nth(0).fill("60%");
  await expect(sheet.getByTestId("slide-chart-data-total")).toHaveText("値の合計が 118% です。割合は値の比で描きます");
  await values.nth(0).fill("50%");
  await values.nth(1).fill("25%");
  await values.nth(2).fill("15%");
  await values.nth(3).fill("10%");
  await expect(sheet.getByTestId("slide-chart-data-total")).toHaveCount(0);
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  await expectRing([50, 25, 15, 10], [0, 50, 75, 90]);
  await expect(slices.nth(0)).not.toHaveClass(/\bat-/);
  await expect(canvas.locator(".donut-value").nth(0)).toHaveText("50%");

  // 横棒に組み替えると、棒の長さは値で決め直し（値がすべて % で最大が 50% 以上なので % の値のまま）、値・項目名・強調の印は残る。
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-hbars").click();
  const fills = canvas.locator(".hbar-fill");
  await expect(fills).toHaveCount(4, { timeout: 10_000 });
  for (const [i, w] of [50, 25, 15, 10].entries()) await expect(fills.nth(i)).toHaveClass(new RegExp(`\\bw-${w}\\b`));
  await expect(canvas.locator(".hbar-value").nth(1)).toHaveText("25%");
  await expect(canvas.locator(".hbar").nth(0)).not.toHaveClass(/\bdim\b/);
  await expect(canvas.locator(".hbar").nth(1)).toHaveClass(/\bdim\b/);

  // 構成比に戻すと、割合と始まりを値から決め直す。
  await page.getByTestId("slide-relayout").click();
  await page.getByTestId("slide-relayout-donut").click();
  await expect(slices).toHaveCount(4, { timeout: 10_000 });
  await expectRing([50, 25, 15, 10], [0, 50, 75, 90]);

  // 小さい値は少なくとも 1% にし、丸めても値の大小と片の大小は入れ替わらない。0 の行は片を持たない。
  await expect(async () => {
    await canvas.locator(".donut-value").nth(1).click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  for (const [i, v] of ["97.5%", "1.6%", "0.9%", "0%"].entries()) await values.nth(i).fill(v);
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  await expectRing([97, 2, 1, 0], [0, 97, 99, 0]);
  await expect(slices.nth(3)).not.toHaveClass(/\b(p|at)-\d/);

  // `.5` は 0.5 と読む（% の合計は 1 なので知らせる）。全角のマイナスは負の値として割合を決め直さない。
  await expect(async () => {
    await canvas.locator(".donut-value").nth(1).click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  for (const [i, v] of [".5%", ".25%", ".125%", "－２０%"].entries()) await values.nth(i).fill(v);
  await expect(sheet.getByTestId("slide-chart-data-unfit")).toBeVisible();
  await values.nth(3).fill(".125%");
  await expect(sheet.getByTestId("slide-chart-data-unfit")).toHaveCount(0);
  await expect(sheet.getByTestId("slide-chart-data-total")).toHaveText("値の合計が 1% です。割合は値の比で描きます");
  await sheet.getByTestId("slide-chart-data-apply").click();
  await expect(sheet).toBeHidden();
  await expectRing([50, 25, 13, 12], [0, 50, 75, 88]);

  // 値をすべて 0 にすると割合を決められないので、理由を示して反映させない（文字だけを 0 にしない）。
  await expect(async () => {
    await canvas.locator(".donut-value").nth(1).click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await page.getByTestId("slide-figure-data").click();
  for (let i = 0; i < 4; i++) await values.nth(i).fill("0%");
  await expect(sheet.getByTestId("slide-chart-data-zero")).toBeVisible();
  await expect(sheet.getByTestId("slide-chart-data-unfit")).toHaveCount(0);
  await expect(sheet.getByTestId("slide-chart-data-apply")).toBeDisabled();
  // ⌘/Ctrl+Enter の反映も止める。
  await values.nth(3).press("Control+Enter");
  await expect(sheet).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(sheet).toBeHidden();
  await expect(canvas.locator(".donut-value").nth(0)).toHaveText(".5%");
  await expectRing([50, 25, 13, 12], [0, 50, 75, 88]);
});

test("タイムライン: 節目の点を線で結び、予定へは破線で向かい、図の操作で節目を済み・いま・予定に切り替えられる", async ({
  page,
}) => {
  const canvas = await newDeck(page);
  const figure = page.getByTestId("slide-figure");
  await page.getByTestId("slide-add-layout").click();
  await page.getByTestId("slide-layout-timeline").click();
  await expect(page.getByTestId("slide-layout-gallery")).toBeHidden();
  const milestones = canvas.locator(".milestone");
  await expect(milestones).toHaveCount(5, { timeout: 10_000 });

  // 各節目の点（::after）と、次の点へ向かう線分（::before）。線分は両端の点の縁（いまの節目は外側の淡い輪の縁）
  // から 7px 離して引き、最後の節目からは引かない。キャンバスは縮めて描くので、その比を掛ける。
  const geometry = () =>
    milestones.evaluateAll((els) =>
      els.map((el) => {
        const k = el.closest("section")!.getBoundingClientRect().height / 720;
        const r = el.getBoundingClientRect();
        const dot = getComputedStyle(el, "::after");
        const seg = getComputedStyle(el, "::before");
        const date = el.querySelector(".milestone-date")!.getBoundingClientRect();
        const title = el.querySelector("h3")!.getBoundingClientRect();
        const left = r.left + parseFloat(seg.marginLeft) * k;
        return {
          center: r.left + r.width / 2,
          dot: parseFloat(dot.width) * k,
          seg: seg.content === "none" ? null : { left, right: left + parseFloat(seg.width) * k },
          dashed: seg.backgroundImage.includes("repeating-linear-gradient"),
          hollow: dot.backgroundColor === "rgba(0, 0, 0, 0)",
          between: { dateBottom: date.bottom, titleTop: title.top },
          k,
        };
      }),
    );
  const expectDrawn = async (plans: boolean[], now: number) =>
    expect(async () => {
      const g = await geometry();
      for (let i = 0; i < g.length; i++) {
        const m = g[i];
        // 時期は線より上、見出しは線より下（点と線は 2 つの間の段に描く）。
        expect(m.between.dateBottom).toBeLessThan(m.between.titleTop);
        expect(m.hollow).toBe(plans[i]);
        expect(m.dot / m.k).toBeCloseTo(i === now ? 26 : 18, 1);
        if (i === g.length - 1) {
          expect(m.seg).toBeNull();
          continue;
        }
        const next = g[i + 1];
        // 点の中心から外側の縁まで（いまの節目は直径 26px ＋ 輪 6px、ほかは直径 18px）。
        const reach = (j: number) => (j === now ? 13 + 6 : 9);
        const gapStart = m.seg!.left - m.center;
        const gapEnd = next.center - m.seg!.right;
        expect(Math.abs(gapStart - (reach(i) + 7) * m.k)).toBeLessThan(1);
        expect(Math.abs(gapEnd - (reach(i + 1) + 7) * m.k)).toBeLessThan(1);
        // 予定の節目へ向かう線分だけ破線にする。
        expect(m.dashed).toBe(plans[i + 1]);
      }
    }).toPass({ timeout: 10_000 });
  // 見本は 済み・済み・いま・予定・予定。
  await expectDrawn([false, false, false, true, true], 2);

  // 節目の見出しを選ぶと図の操作に節目の印が出て、いまの印が付いている。予定の節目を「いま」に、
  // いまの節目を「済み」にすると、点と線が描き直る。
  const choose = async (index: number, from: string, to: string) => {
    await expect(async () => {
      await milestones.nth(index).locator("h3").click();
      await expect(figure).toBeEnabled({ timeout: 1_000 });
    }).toPass({ timeout: 15_000 });
    await figure.click();
    const choice = page.getByTestId("slide-figure-milestone");
    await expect(choice.getByRole("radio", { checked: true })).toHaveText(from);
    await choice.getByRole("radio", { name: to }).click();
    await expect(choice.getByRole("radio", { checked: true })).toHaveText(to);
    await page.keyboard.press("Escape");
  };
  await choose(3, "予定", "いま");
  await expect(milestones.nth(3)).not.toHaveClass(/\bplan\b/);
  await choose(2, "いま", "済み");
  await expect(milestones.nth(2)).toHaveClass(/\bdim\b/);
  await expectDrawn([false, false, false, false, true], 3);
  // いまの節目を予定に戻すと、点が白抜きになり、そこへ向かう線分が破線に戻る。
  await choose(3, "いま", "予定");
  await expect(milestones.nth(3)).toHaveClass(/\bplan\b/);
  await expectDrawn([false, false, false, true, true], -1);
  // 矢印キーでも隣の印へ移れる（ラジオの群と同じ動き）。
  await expect(async () => {
    await milestones.nth(4).locator("h3").click();
    await expect(figure).toBeEnabled({ timeout: 1_000 });
  }).toPass({ timeout: 15_000 });
  await figure.click();
  await page.getByTestId("slide-figure-milestone-plan").focus();
  await page.keyboard.press("ArrowLeft");
  await expect(page.getByTestId("slide-figure-milestone-now")).toBeFocused();
  await expect(page.getByTestId("slide-figure-milestone-now")).toHaveAttribute("aria-checked", "true");
  await expect(milestones.nth(4)).not.toHaveClass(/\bplan\b/);
  await page.keyboard.press("Escape");
  // 節目の外（見出し）を選ぶと、図の操作は押せない。
  await canvas.locator("h2").click();
  await expect(figure).toBeDisabled();
});

test("スライドの追加・並べ替え・削除・テーマは ⌘Z で戻り ⇧⌘Z でやり直せ、キャンバスの文字の編集と新しい順に戻る", async ({
  page,
}) => {
  const canvas = await newDeck(page);
  const ids = () => thumbs(page).evaluateAll((els) => els.map((el) => (el as HTMLElement).dataset.slideId));
  const undo = page.getByTestId("slide-undo");
  const redo = page.getByTestId("slide-redo");
  await thumbs(page).nth(0).click();
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(thumbs(page)).toHaveCount(2);
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(thumbs(page)).toHaveCount(3);
  const [title, first, second] = await ids();

  // ⌘↑ は選択を動かさずにスライドを動かす（続く Delete が別のスライドに掛からない）。
  await page.keyboard.press("ControlOrMeta+ArrowUp");
  await expect.poll(ids).toEqual([title, second, first]);
  await expect(thumbs(page).nth(1)).toBeFocused();
  await page.keyboard.press("Delete");
  await expect.poll(ids).toEqual([title, first]);
  await page.getByTestId("slide-theme").click();
  await page.getByTestId("slide-theme-dark").click();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("slide-theme-picker")).toBeHidden();

  const pressedTheme = async () => {
    await page.getByTestId("slide-theme").click();
    const pressed = await page
      .getByTestId("slide-theme-picker")
      .locator('[aria-pressed="true"]')
      .getAttribute("data-testid");
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("slide-theme-picker")).toBeHidden();
    return pressed;
  };
  // 新しい順に 1 つずつ戻る: テーマ → 削除（消した位置へ戻り、選ばれる）→ 並べ替え。
  await expect(undo).toBeEnabled();
  await page.keyboard.press("ControlOrMeta+z");
  expect(await pressedTheme()).toBe("slide-theme-plain");
  await page.keyboard.press("ControlOrMeta+z");
  await expect.poll(ids).toEqual([title, second, first]);
  await expect(thumbs(page).nth(1)).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("ControlOrMeta+z");
  await expect.poll(ids).toEqual([title, first, second]);
  // やり直しも同じ順で進む（ツールバーのボタンからも）。
  await expect(redo).toBeEnabled();
  await page.keyboard.press("ControlOrMeta+Shift+z");
  await expect.poll(ids).toEqual([title, second, first]);
  await redo.click();
  await expect.poll(ids).toEqual([title, first]);
  await undo.click();
  await expect.poll(ids).toEqual([title, second, first]);

  // キャンバスで文字を書いてから表紙を動かす → キャンバスの ⌘Z は、先に移動を、次に文字を戻す。
  await thumbs(page).nth(0).click();
  const h1 = canvas.locator("h1").first();
  await h1.dblclick();
  await page.keyboard.press("End");
  await page.keyboard.type("（改訂）");
  await page.keyboard.press("Escape");
  await page.keyboard.press("Escape");
  await expect(h1).toContainText("（改訂）");
  await thumbs(page).nth(0).focus();
  await page.keyboard.press("ControlOrMeta+ArrowDown");
  await expect.poll(ids).toEqual([second, title, first]);
  await h1.click();
  await page.keyboard.press("Escape");
  await page.keyboard.press("ControlOrMeta+z");
  await expect.poll(ids).toEqual([title, second, first]);
  await expect(h1).toContainText("（改訂）");
  await page.keyboard.press("ControlOrMeta+z");
  await expect(h1).not.toContainText("（改訂）");
  await expect.poll(ids).toEqual([title, second, first]);

  // 書いている途中にツールバーの「元に戻す」を押すと、確定させてからその文字を戻す（前のデッキの
  // 操作を先に戻さない）。
  await h1.dblclick();
  await page.keyboard.press("End");
  await page.keyboard.type("（途中）");
  await expect(h1).toContainText("（途中）");
  await undo.click();
  await expect(h1).not.toContainText("（途中）");
  await expect.poll(ids).toEqual([title, second, first]);
});

test("書いている途中にテーマを変えても ⌘Z は先にテーマを戻し、文字を戻した直後に続けてスライドの追加を戻しても本文は戻した後のまま", async ({
  page,
}) => {
  const canvas = await newDeck(page);
  const pressedTheme = async () => {
    await page.getByTestId("slide-theme").click();
    const pressed = await page
      .getByTestId("slide-theme-picker")
      .locator('[aria-pressed="true"]')
      .getAttribute("data-testid");
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("slide-theme-picker")).toBeHidden();
    return pressed;
  };

  // 文字を書いている途中（確定前）にテーマを変える → ⌘Z はテーマ、次に文字の順で戻る。
  const h1 = canvas.locator("h1").first();
  await h1.dblclick();
  await page.keyboard.press("End");
  await page.keyboard.type("（途中）");
  await expect(h1).toContainText("（途中）");
  await page.getByTestId("slide-theme").click();
  await page.getByTestId("slide-theme-dark").click();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("slide-theme-picker")).toBeHidden();
  await page.keyboard.press("ControlOrMeta+z");
  expect(await pressedTheme()).toBe("slide-theme-plain");
  await expect(h1).toContainText("（途中）");
  await page.keyboard.press("ControlOrMeta+z");
  await expect(h1).not.toContainText("（途中）");

  // 足したスライドに書いて確定・保存した後、キャンバスで ⌘Z を続けて押す（文字 → 追加の順に戻る）。
  // 文字を戻した本文が保存される前に追加を戻しても、やり直すと文字は戻した後のまま。
  await thumbs(page).nth(0).click();
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(thumbs(page)).toHaveCount(2);
  const heading = canvas.locator("h1, h2").first();
  await heading.dblclick();
  await page.keyboard.press("End");
  await page.keyboard.type("（追記）");
  await page.keyboard.press("Escape");
  await page.keyboard.press("Escape");
  await expect(
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(1).getByText("（追記）"),
  ).toBeVisible({ timeout: 10_000 });
  await heading.click();
  await page.keyboard.press("Escape");
  await page.keyboard.press("ControlOrMeta+z");
  await page.keyboard.press("ControlOrMeta+z");
  await expect(thumbs(page)).toHaveCount(1);
  await page.keyboard.press("ControlOrMeta+Shift+z");
  await expect(thumbs(page)).toHaveCount(2);
  await expect(thumbs(page).nth(1)).toHaveAttribute("aria-selected", "true");
  await expect(heading).toBeVisible();
  await expect(heading).not.toContainText("（追記）");
  await expect(
    page.getByTestId("slide-filmstrip").frameLocator('[data-testid="slide-frame"] iframe').nth(1).locator("h1, h2").first(),
  ).not.toContainText("（追記）");
});

test("バーのデッキ名を押すとその場で名前を変えられ、Escape で取り消せる", async ({ page }) => {
  await newDeck(page);
  const title = page.getByTestId("slide-title");
  const input = page.getByTestId("slide-title-input");
  const before = await title.innerText();
  // Escape は取り消し（名前は変わらず、ボタンへフォーカスが戻る）。
  await title.click();
  await expect(input).toBeFocused();
  await input.fill("取り消す名前");
  await page.keyboard.press("Escape");
  await expect(title).toHaveText(before);
  await expect(title).toBeFocused();
  // Enter で確定し、開き直しても残る。
  const name = uniqueName("e2e-スライド名");
  await title.click();
  await input.fill(name);
  await page.keyboard.press("Enter");
  await expect(title).toHaveText(name);
  await page.reload();
  await expect(page.getByTestId("slide-title")).toHaveText(name, { timeout: 30_000 });

  // 長い名前（拡張子込みで上限に近い）も付けられ、開いて何も変えずに外を押しても切り詰めない。
  const long = uniqueName("e2e-長い名前").padEnd(220, "あ");
  await title.click();
  await input.fill(long);
  await page.keyboard.press("Enter");
  await expect(title).toHaveText(long);
  await title.click();
  await expect(input).toHaveValue(long);
  await page.getByTestId("slide-filmstrip").click({ position: { x: 4, y: 4 } });
  await expect(title).toHaveText(long);
  await page.reload();
  await expect(page.getByTestId("slide-title")).toHaveText(long, { timeout: 30_000 });
});

test("アシスタントを開いて作業面が狭くなると、フィルムストリップは細くなりスライドを広く取る", async ({ page }) => {
  await page.setViewportSize({ width: 1100, height: 860 });
  await newDeck(page);
  const strip = page.getByTestId("slide-filmstrip");
  const width = async () => (await strip.boundingBox())?.width ?? 0;
  expect(await width()).toBeGreaterThan(200);
  await expect(page.getByTestId("slide-add")).toContainText("新しいスライド");
  await expect(page.getByTestId("slide-thumb-number").first()).toBeHidden();
  await page.getByTestId("slide-ask-ai").click();
  // 細い形: 幅を詰め、番号はサムネイルの上に重ね、追加ボタンは記号だけ（名前は読み上げと吹き出しに残す）。
  await expect.poll(width).toBeLessThan(130);
  await expect(page.getByTestId("slide-thumb-number").first()).toBeVisible();
  await expect(page.getByTestId("slide-add")).toHaveAccessibleName("新しいスライド");
  expect((await page.getByTestId("slide-add").boundingBox())?.width ?? 999).toBeLessThan(70);
  await page.getByTestId("slide-add").hover();
  await expect(page.getByRole("tooltip")).toHaveText("新しいスライド");
  await page.getByTestId("slide-add").click();
  await expect(thumbs(page)).toHaveCount(2);
});

test("全画面に入れないときも、発表画面は作業面ではなく窓いっぱいに出る", async ({ page }) => {
  await page.setViewportSize({ width: 1100, height: 860 });
  await newDeck(page);
  // 全画面を断るブラウザ（iPhone の Safari など）や、全画面を抜けて窓で発表を続けるときと同じ状態にする。
  await page.evaluate(() => {
    Element.prototype.requestFullscreen = () => Promise.reject(new Error("denied"));
  });
  await page.getByTestId("slide-present").click();
  const box = await page.getByTestId("present-mode").boundingBox();
  expect(box).toMatchObject({ x: 0, y: 0, width: 1100, height: 860 });
});

test("中身がスライドの外にはみ出すと警告し、収まると消える", async ({ page }) => {
  await newDeck(page);
  const warning = page.getByTestId("slide-overflow-warning");
  await expect(page.getByTestId("slide-insert")).toBeEnabled({ timeout: 20_000 });
  await expect(warning).toBeHidden();
  // 箇条書き（3 項目）を重ねて、表紙の下端を越えさせる。
  for (let i = 0; i < 6; i++) {
    await page.getByTestId("slide-insert").click();
    await page.getByTestId("slide-insert-list").click();
    await expect(page.getByTestId("slide-insert-list")).toBeHidden();
  }
  await expect(warning).toBeVisible({ timeout: 10_000 });
  // 元に戻して収めると消える。
  const undo = page.getByTestId("slide-undo");
  for (let i = 0; i < 6 && (await warning.isVisible()); i++) {
    await undo.click();
    await page.waitForTimeout(300);
  }
  await expect(warning).toBeHidden({ timeout: 10_000 });
});

test("プレゼンモード: 送り・一覧・発表者ビュー・終了", async ({ page }) => {
  await newDeck(page);
  await page.getByTestId("slide-add").click();
  await page.getByTestId("slide-add").click();
  await expect(thumbs(page)).toHaveCount(3);

  // 2 枚目を選んでいる状態からも、プレゼンは先頭から始まる（ヘッダのボタン）。
  await page.getByTestId("slide-present").click();
  const counter = page.getByTestId("present-counter");
  await expect(page.getByTestId("present-mode")).toBeVisible();
  await page.keyboard.press("Home");
  await expect(counter).toHaveText("1 / 3");
  await page.keyboard.press("ArrowRight");
  await expect(counter).toHaveText("2 / 3");
  await page.keyboard.press("End");
  await expect(counter).toHaveText("3 / 3");
  // 番号を打って Enter でジャンプ。
  await page.keyboard.press("1");
  await page.keyboard.press("Enter");
  await expect(counter).toHaveText("1 / 3");

  // 一覧（G）からスライドを選ぶと、そこへ移って一覧が閉じる。
  await page.keyboard.press("g");
  const grid = page.getByTestId("present-grid-view");
  await expect(grid).toBeVisible();
  await grid.getByRole("button").nth(2).click();
  await expect(grid).toBeHidden();
  await expect(counter).toHaveText("3 / 3");

  // 一覧の上にも操作バーが出ていて、そこから一覧を閉じられる（Esc だけにしない）。
  await page.keyboard.press("g");
  await expect(grid).toBeVisible();
  await page.getByTestId("present-grid").click();
  await expect(grid).toBeHidden();

  // 一覧はキーボードでも選べる（開くと表示中のスライドにフォーカスがあり、矢印で動かして
  // Enter は送りではなくそのサムネイルの押下になる）。
  await page.keyboard.press("g");
  await expect(grid).toBeVisible();
  await expect(grid.getByRole("button", { name: "スライド 3" })).toBeFocused();
  // Home/End も矢印と同じくフォーカスを端へ動かす（裏で表示中のスライドを切り替えない）。
  await page.keyboard.press("Home");
  await expect(grid.getByRole("button", { name: "スライド 1" })).toBeFocused();
  await expect(counter).toHaveText("3 / 3");
  await page.keyboard.press("End");
  await expect(grid.getByRole("button", { name: "スライド 3" })).toBeFocused();
  await page.keyboard.press("ArrowLeft");
  await expect(grid.getByRole("button", { name: "スライド 2" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(grid).toBeHidden();
  await expect(counter).toHaveText("2 / 3");

  // 発表者ビュー（P）: 次のスライドとノート欄が出て、操作バーが隠れていても位置が読める。
  await page.keyboard.press("p");
  await expect(page.getByTestId("present-presenter-view")).toBeVisible();
  await expect(page.getByTestId("present-presenter-counter")).toHaveText("2 / 3");
  // 手元の画面のボタンでも送れる（最後では次へを押せない）。経過時間は止めると進まない。
  await page.getByTestId("present-presenter-next").click();
  await expect(page.getByTestId("present-presenter-counter")).toHaveText("3 / 3");
  await expect(page.getByTestId("present-presenter-next")).toHaveAttribute("aria-disabled", "true");
  await page.getByTestId("present-presenter-prev").click();
  await expect(page.getByTestId("present-presenter-counter")).toHaveText("2 / 3");
  await page.getByTestId("present-timer-toggle").click();
  const paused = await page.getByTestId("present-elapsed").textContent();
  await page.waitForTimeout(1_500);
  await expect(page.getByTestId("present-elapsed")).toHaveText(paused ?? "");
  await page.keyboard.press("p");
  await expect(page.getByTestId("present-presenter-view")).toBeHidden();

  // 閉じるボタンで終了する。
  await page.mouse.move(400, 400);
  await page.getByTestId("present-close").click();
  await expect(page.getByTestId("present-mode")).toBeHidden();
});

test("発表者ビューを別ウィンドウに出すと発表画面からは消え、そのウィンドウのキーやボタンでも送れ、終了で閉じる", async ({
  page,
}) => {
  await newDeck(page);
  await page.getByTestId("slide-add").click();
  await page.getByTestId("slide-add").click();
  await expect(thumbs(page)).toHaveCount(3);
  await page.getByTestId("slide-present").click();
  const counter = page.getByTestId("present-counter");
  await page.keyboard.press("Home");
  await expect(counter).toHaveText("1 / 3");
  await page.keyboard.press("p");
  await expect(page.getByTestId("present-presenter-view")).toBeVisible();

  const [popup] = await Promise.all([
    page.context().waitForEvent("page"),
    page.getByTestId("present-presenter-popout").click(),
  ]);
  const panel = popup.getByTestId("present-presenter-window");
  await expect(panel).toBeVisible();
  // 映している画面には手元のメモを出さない（スライドだけになる）。
  await expect(page.getByTestId("present-presenter-view")).toBeHidden();
  await expect(popup.getByTestId("present-presenter-counter")).toHaveText("1 / 3");
  // 映しているスライドと次のスライドが描かれる。
  await expect(panel.getByTestId("slide-frame")).toHaveCount(2);

  // 別ウィンドウのキー・ボタンで送ると、発表画面も同じ位置になる。
  await popup.keyboard.press("ArrowRight");
  await expect(counter).toHaveText("2 / 3");
  await expect(popup.getByTestId("present-presenter-counter")).toHaveText("2 / 3");
  await popup.getByTestId("present-presenter-next").click();
  await expect(counter).toHaveText("3 / 3");
  await expect(popup.getByTestId("present-presenter-next")).toHaveAttribute("aria-disabled", "true");
  // キーボードでボタンへ移って Enter を押すと、送りではなくそのボタンが押される（前へ）。
  await popup.keyboard.press("Shift+Tab");
  await expect(popup.getByTestId("present-presenter-prev")).toBeFocused();
  await popup.keyboard.press("Enter");
  await expect(counter).toHaveText("2 / 3");

  // 手元のウィンドウを閉じても発表は続き、発表画面にメモは出し直さない（閉じたことが発表画面に
  // 伝わると、操作バーの発表者ビューのボタンも押されていない状態に戻る）。
  await popup.close();
  await expect(page.getByTestId("present-presenter")).toHaveAttribute("aria-pressed", "false");
  await expect(page.getByTestId("present-mode")).toBeVisible();
  await expect(page.getByTestId("present-presenter-view")).toBeHidden();

  // P で隣の欄に出し直し、そこからもう一度別ウィンドウに出せる。
  await page.keyboard.press("p");
  await expect(page.getByTestId("present-presenter-view")).toBeVisible();
  const [again] = await Promise.all([
    page.context().waitForEvent("page"),
    page.getByTestId("present-presenter-popout").click(),
  ]);
  await expect(again.getByTestId("present-presenter-window")).toBeVisible();

  // 閉じた知らせ（pagehide）が発表画面に届く前に P を押しても空振りしない（#1653 の flaky の原因）。
  // 届く前の状態を確実に作るため、発表画面の同じタスクの中で、ウィンドウを閉じてすぐ P を押す
  // （close() の直後から closed は true だが、pagehide はその後のタスクで届く）。
  await page.evaluate(() => {
    window.open("", "shiki-presenter")?.close();
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "p" }));
  });
  await expect.poll(() => again.isClosed()).toBe(true);
  await expect(page.getByTestId("present-presenter-view")).toBeVisible();
  await expect(page.getByTestId("present-presenter")).toHaveAttribute("aria-pressed", "true");

  // 開き直して発表を終えると、ウィンドウも閉じる。
  const [third] = await Promise.all([
    page.context().waitForEvent("page"),
    page.getByTestId("present-presenter-popout").click(),
  ]);
  await expect(third.getByTestId("present-presenter-window")).toBeVisible();
  await page.mouse.move(400, 400);
  await page.getByTestId("present-close").click();
  await expect(page.getByTestId("present-mode")).toBeHidden();
  await expect.poll(() => third.isClosed()).toBe(true);
});

test("発表でスキップしたスライドは一覧で薄く示し、プレゼンでは飛ばす", async ({ page }) => {
  await newDeck(page);
  await page.getByTestId("slide-add").click();
  await page.getByTestId("slide-add").click();
  await expect(thumbs(page)).toHaveCount(3);

  // ⋯ メニューから 2 枚目を発表でスキップにする（サムネイルに印が付き、読み上げにも出る）。
  await thumbs(page).nth(1).hover();
  await page.getByTestId("slide-thumb-menu").nth(1).click();
  await page.getByTestId("slide-toggle-hidden").click();
  await expect(thumbs(page).nth(1)).toHaveAccessibleName("スライド 2（発表でスキップ）");
  await expect(page.getByTestId("slide-thumb-hidden")).toHaveCount(1);

  // プレゼンでは 2 枚目を飛ばす。番号はスライドに出るページ番号で数える（飛ばしたものも番号を取る）。
  await page.getByTestId("slide-present").click();
  const counter = page.getByTestId("present-counter");
  await expect(page.getByTestId("present-mode")).toBeVisible();
  await page.keyboard.press("Home");
  await expect(counter).toHaveText("1 / 3");
  await page.keyboard.press("ArrowRight");
  await expect(counter).toHaveText("3 / 3");
  // 発表者ビューの番号と「次のスライド」も同じ数え方。
  await page.keyboard.press("Home");
  await page.keyboard.press("p");
  await expect(page.getByTestId("present-presenter-counter")).toHaveText("1 / 3");
  await expect(page.getByTestId("present-presenter-view")).toContainText("次のスライド（3）");
  await page.keyboard.press("p");
  // 打った番号もページ番号で読む（飛ばした 2 を打てば、次に発表する 3 へ）。
  for (const typed of ["3", "2"]) {
    await page.keyboard.press("Home");
    await expect(counter).toHaveText("1 / 3");
    await page.keyboard.type(typed);
    await page.keyboard.press("Enter");
    await expect(counter).toHaveText("3 / 3");
  }
  // 終えると、最後に映していたスライド（デッキの 3 枚目）が選ばれている。
  await page.mouse.move(400, 400);
  await page.getByTestId("present-close").click();
  await expect(page.getByTestId("present-mode")).toBeHidden();
  await expect(thumbs(page).nth(2)).toHaveAttribute("aria-selected", "true");

  // 再読込後も残り、メニューから戻せる。
  await page.waitForTimeout(1_500);
  await page.reload();
  await expect(thumbs(page)).toHaveCount(3, { timeout: 20_000 });
  await expect(thumbs(page).nth(1)).toHaveAccessibleName("スライド 2（発表でスキップ）");
  await thumbs(page).nth(1).hover();
  await page.getByTestId("slide-thumb-menu").nth(1).click();
  await expect(page.getByTestId("slide-toggle-hidden")).toHaveText("発表で表示する");
  await page.getByTestId("slide-toggle-hidden").click();
  await expect(thumbs(page).nth(1)).toHaveAccessibleName("スライド 2");
  await expect(page.getByTestId("slide-thumb-hidden")).toHaveCount(0);
});

test("スライドが 0 枚のときはプレゼン・エクスポート・挿入を押せず、レイアウト選択から始められる", async ({
  page,
}) => {
  await newDeck(page);
  await thumbs(page).nth(0).hover();
  await page.getByTestId("slide-thumb-menu").nth(0).click();
  await page.getByTestId("slide-remove").click();
  await expect(thumbs(page)).toHaveCount(0);

  await expect(page.getByTestId("slide-layout-gallery")).toBeVisible();
  await expect(page.getByTestId("slide-present")).toBeDisabled();
  await expect(page.getByTestId("slide-export")).toBeDisabled();
  await expect(page.getByTestId("slide-insert")).toBeDisabled();

  await page.getByTestId("slide-layout-quote").click();
  await expect(thumbs(page)).toHaveCount(1);
  await expect(page.getByTestId("slide-present")).toBeEnabled();
  await expect(page.getByTestId("slide-insert")).toBeEnabled();
});

test.describe("スマホ", () => {
  test.use({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });

  test("閲覧表示からそのままプレゼンを始められ、発表者ビューの切替は出さない", async ({ page }) => {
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
            slides: ["<h1>一枚目</h1>", "<h1>二枚目</h1>"].map((html) => ({ id: crypto.randomUUID(), html })),
          },
        }),
      });
      if (!res.ok) throw new Error(`スライドの作成に失敗 (${res.status})`);
      return ((await res.json()) as { id: string }).id;
    }, `${uniqueName("slides-mobile")}.slide`);
    await page.goto(`/slides/${id}`);

    await page.getByTestId("slide-present-mobile").click();
    await expect(page.getByTestId("present-mode")).toBeVisible();
    await expect(page.getByTestId("present-counter")).toHaveText("1 / 2");
    await expect(page.getByTestId("present-presenter")).toBeHidden();
    // 操作バーは止まると隠れるので、触れて出してから閉じる。
    await page.mouse.move(200, 400);
    await page.getByTestId("present-close").click();
    await expect(page.getByTestId("present-mode")).toBeHidden();
  });
});
