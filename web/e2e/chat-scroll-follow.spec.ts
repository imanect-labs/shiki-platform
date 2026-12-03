import { expect, test, type Browser, type Locator, type Page } from "@playwright/test";

import { loginViaKeycloak } from "./helpers";

/// 生成中のスクロール: 回答の先頭（生成開始地点）が画面の上端に来るまでだけ追い、そこで止める。
/// 以降は生成が続いても動かさない（上から読み進める）。「最新へ」は下端へ一度動かすだけ。
/// 前提: LLM=stub。`long:<段落数>` は番号付き段落の長文を、`longthink:<段落数>` は思考を流してから
/// 長文を、数文字ずつ流す（生成中に読める長さ）。

const PHONE = { width: 390, height: 844 };

type Metrics = { top: number; bottomGap: number; textLength: number; answerOffset: number | null };

/// スクロール位置と、生成中の回答の先頭が上端（本文の上の余白の位置）からどれだけ下にあるか。
function metrics(page: Page): Promise<Metrics> {
  return page.getByTestId("conversation-scroller").evaluate((el) => {
    const row = el.querySelector('[data-testid="streaming-row"]');
    const inset = parseFloat(getComputedStyle(el.firstElementChild!).paddingTop) || 0;
    return {
      top: el.scrollTop,
      bottomGap: el.scrollHeight - el.scrollTop - el.clientHeight,
      textLength: el.textContent?.length ?? 0,
      answerOffset: row
        ? row.getBoundingClientRect().top - el.getBoundingClientRect().top - inset
        : null,
    };
  });
}

/// 生成中の会話の中のボタンを、利用者と同じく「見えている位置をそのまま押す」。
///
/// `locator.click()` は押す前にボタンを画面に出すため会話の領域をスクロールすることがあり（当たり判定が
/// 一度外れると位置を変えて出し直す）、そのスクロールは「上へ読み返し始めた」として追従を止めてしまう
/// （CI で 2 回目のクリックの直前に入力なしで 178px 上へ動き、先頭まで追わずに止まっていた・#1153）。
/// ここでは、ボタンの中心が会話の領域の中に見えていて、その点を押すとボタンに届く状態になるのを待って
/// から、その座標をマウスで押す（スクロールさせない）。
async function pressInPlace(page: Page, button: Locator) {
  await expect(button).toBeVisible();
  const scroller = await page.getByTestId("conversation-scroller").elementHandle();
  type Aim = { x: number; y: number; top: number };
  let aim: Aim | null = null;
  // 押す座標と、その時点の位置を 1 回の呼び出しで取る（押す直前の位置と比べられるように）。
  // 押した pointerdown がボタンに届いたかも、同じ呼び出しで見張り始める。
  await expect
    .poll(
      async () => {
        aim = await button.evaluate((el, s): Aim | null => {
          const r = el.getBoundingClientRect();
          const v = s!.getBoundingClientRect();
          const x = r.left + r.width / 2;
          const y = r.top + r.height / 2;
          if (y < v.top || y > v.bottom) return null;
          const hit = document.elementFromPoint(x, y);
          if (!hit || !el.contains(hit)) return null;
          const w = window as unknown as { pressedOn?: boolean };
          w.pressedOn = undefined;
          document.addEventListener("pointerdown", (e) => (w.pressedOn = el.contains(e.target as Node)), {
            capture: true,
            once: true,
          });
          return { x, y, top: s!.scrollTop };
        }, scroller);
        return aim !== null;
      },
      { timeout: 10_000 },
    )
    .toBe(true);
  const { x, y, top } = aim!;
  // 座標を取ってから押すまでの間に他の await を挟まない（その間にボタンが動くと別の場所を押す）。
  await page.mouse.click(x, y);
  // 押したのがそのボタンだった（生成で動いて別の要素を押したなら、ここで分かる形で落とす）。
  expect(await page.evaluate(() => (window as unknown as { pressedOn?: boolean }).pressedOn)).toBe(true);
  // 押しただけで会話の領域は上へ動かない（動けば追従が止まり、このテストの前提が崩れる）。
  expect((await metrics(page)).top).toBeGreaterThanOrEqual(top);
}

const generating = (page: Page) => page.getByRole("button", { name: "生成を停止" });

/// 1 往復済みの会話にする（2 通目の回答は画面の下の方から始まり、上端まで追う区間ができる）。
async function startConversation(page: Page, send: (text: string) => Promise<void>) {
  await send("long:12");
  await page.waitForURL(/\/c\/[0-9a-f-]+/i, { timeout: 20_000 });
  await expect(page.getByText(/^段落12。/)).toBeVisible({ timeout: 30_000 });
  await expect(generating(page)).toHaveCount(0, { timeout: 30_000 });
}

/// 長文を送り、回答の先頭が上端に来るまで下へ追っていることを確かめる。
async function sendLongAnswer(page: Page, send: (text: string) => Promise<void>, text = "long:150") {
  const sentAt = (await metrics(page)).top;
  await send(text);
  await expect(generating(page)).toBeVisible({ timeout: 30_000 });
  await expect.poll(async () => (await metrics(page)).top, { timeout: 30_000 }).toBeGreaterThan(sentAt);
}

/// 回答の先頭が上端で止まり、生成が続いても動かないことを確かめる。
async function expectStoppedAtAnswerStart(page: Page) {
  await expect
    .poll(async () => Math.abs((await metrics(page)).answerOffset ?? Number.NaN), { timeout: 30_000 })
    .toBeLessThanOrEqual(2);
  await expectPositionHeld(page);
}

/// 生成が進んでも読んでいる位置が動かないことを確かめる。
async function expectPositionHeld(page: Page) {
  // スクロールの慣性が落ち着くのを待ってから位置を取る。
  await page.waitForTimeout(600);
  const before = await metrics(page);
  expect(before.bottomGap).toBeGreaterThan(30);
  await page.waitForTimeout(1_500);
  const after = await metrics(page);
  // 生成はまだ続いている（止まっていたら位置が動かないのは当然で、確かめたことにならない）。
  expect(after.textLength).toBeGreaterThan(before.textLength);
  await expect(generating(page)).toBeVisible();
  expect(Math.abs(after.top - before.top)).toBeLessThanOrEqual(1);
  await expect(page.getByTestId("jump-to-latest")).toBeVisible();
}

/// 「最新へ」は下端へ一度動かすだけで、生成中でも追わない。
async function expectJumpWithoutFollow(page: Page) {
  // 追わないので、下端に着いた直後から本文の伸びたぶん離れていく。着いた瞬間をスクロールの
  // たびに測って拾う（一定間隔で見ると取りこぼす）。測るのは位置を変えた次の描画なので、その間に
  // 伸びた 1〜2 行は許す（「最新へ」が消える距離＝下端付近の内側に着けばよい）。
  const scroller = page.getByTestId("conversation-scroller");
  await scroller.evaluate((el) => {
    const w = window as unknown as { minGap: number };
    w.minGap = Infinity;
    el.addEventListener("scroll", () => {
      w.minGap = Math.min(w.minGap, el.scrollHeight - el.scrollTop - el.clientHeight);
    });
  });
  await page.getByTestId("jump-to-latest").click();
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { minGap: number }).minGap), {
      timeout: 5_000,
    })
    .toBeLessThanOrEqual(60);
  await page.waitForTimeout(400);
  const before = await metrics(page);
  await page.waitForTimeout(1_500);
  const after = await metrics(page);
  expect(after.textLength).toBeGreaterThan(before.textLength);
  expect(Math.abs(after.top - before.top)).toBeLessThanOrEqual(1);
  expect(after.bottomGap).toBeGreaterThan(before.bottomGap);
}

async function phonePage(browser: Browser, page: Page): Promise<Page> {
  await loginViaKeycloak(page);
  const ctx = await browser.newContext({
    storageState: await page.context().storageState(),
    viewport: PHONE,
    hasTouch: true,
    isMobile: true,
    deviceScaleFactor: 3,
    ignoreHTTPSErrors: true,
  });
  return ctx.newPage();
}

const pcSend = (page: Page) => async (text: string) => {
  await page.getByLabel("メッセージを入力").fill(text);
  await page.getByLabel("メッセージを入力").press("Enter");
};
const phoneSend = (page: Page) => async (text: string) => {
  await page.getByLabel("メッセージを入力").fill(text);
  await page.getByRole("button", { name: "送信" }).click();
};

test.describe("生成中のスクロール", () => {
  test.setTimeout(120_000);

  test("PC: 回答の先頭が上端に来るまで追ってそこで止まり、「最新へ」は追わない", async ({ page }) => {
    await loginViaKeycloak(page);
    await page.goto("/");
    await startConversation(page, pcSend(page));
    await sendLongAnswer(page, pcSend(page));
    await expectStoppedAtAnswerStart(page);
    await expectJumpWithoutFollow(page);
  });

  test("スマホ: 回答の先頭が上端（浮いたボタンの下）に来るまで追ってそこで止まる", async ({
    browser,
    page,
  }) => {
    const phone = await phonePage(browser, page);
    await phone.goto("/");
    await startConversation(phone, phoneSend(phone));
    await sendLongAnswer(phone, phoneSend(phone));
    await expectStoppedAtAnswerStart(phone);
    await expectJumpWithoutFollow(phone);
  });

  test("PC: 先頭に着く前でも、上へ少し動かしたらそこで止まる", async ({ page }) => {
    await loginViaKeycloak(page);
    await page.goto("/");
    await startConversation(page, pcSend(page));
    await sendLongAnswer(page, pcSend(page));
    const box = await page.getByTestId("conversation-scroller").boundingBox();
    await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 3);
    // トラックパッドのような 2px ずつの動き。
    for (let i = 0; i < 20; i += 1) {
      await page.mouse.wheel(0, -2);
      await page.waitForTimeout(16);
    }
    await expectPositionHeld(page);
    // 先頭までは追っていない（止まり位置まで動かされていない）。
    expect((await metrics(page)).answerOffset ?? 0).toBeGreaterThan(20);
  });

  test("思考を開いたままでも先頭で止まり、生成が終わって思考が閉じたり位置が飛んだりしない", async ({
    page,
  }) => {
    await loginViaKeycloak(page);
    await page.goto("/");
    await startConversation(page, pcSend(page));
    await sendLongAnswer(page, pcSend(page), "longthink:25");
    // 思考が流れている間に、思考パネルと詳細な思考を開く。
    await pressInPlace(page, page.getByRole("button", { name: /考えています/ }));
    await pressInPlace(page, page.getByRole("button", { name: "詳細な思考を表示" }));
    await expectStoppedAtAnswerStart(page);

    // 読んでいる詳細な思考の位置（画面上の y）。
    const detail = page.getByText(/^思考1。/);
    const where = async () => ({
      top: (await metrics(page)).top,
      y: Math.round((await detail.boundingBox())?.y ?? Number.NaN),
    });
    const before = await where();
    await expect(generating(page)).toHaveCount(0, { timeout: 60_000 });
    // 確定（生成中の行 → 確定した行）と、その後の読み直し（→ サーバの行）を待つ。
    await page.waitForTimeout(3_000);
    await expect(page.getByRole("button", { name: "詳細な思考を隠す" })).toBeVisible();
    expect(await where()).toEqual(before);
  });
});
