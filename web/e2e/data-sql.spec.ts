import { expect, test, type Locator, type Page } from "@playwright/test";

import { loginAs, loginViaKeycloak, uniqueName } from "./helpers";

/// SQL で問い合わせる画面（#978）: テーブルの画面・一覧から開いて、参照一覧から名前を入れ、結合・集計を実行する。
/// LIMIT はその件数で終わり、省くと下へスクロールするたびに続きを読む（無限スクロール）。拒否は理由と位置を出し、
/// 候補で誤った名前を置き換える。他人のテーブル（見えない）は存在しないテーブルと同じ表示になる。書きかけは再読込しても残る。
/// 結果の表は canvas（glide-data-grid）なので、値は glide が描く読み上げ用の表（見えている行）から読む。

async function csrf(page: Page): Promise<string> {
  return (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
}

async function post(page: Page, path: string, data: unknown): Promise<{ id: string }> {
  const res = await page.request.post(path, { headers: { "X-CSRF-Token": await csrf(page) }, data });
  expect(res.status(), await res.text()).toBe(201);
  return (await res.json()) as { id: string };
}

/// 参照一覧・拒否の候補のボタンは、値を置き換えてから次のフレームで入力欄へフォーカスを戻す（sql-console.tsx の
/// replaceRange）。戻る前に次の fill を始めると、fill の全選択の後に遅れたフォーカスが CodeMirror の選択（末尾）を
/// 書き戻し、全選択が解けて末尾に追記される（中身が二重になる・#1075）。押した後は、押したときに予約された
/// フレームの処理が済んだ（その後のフレームまで進んだ）ことと、フォーカスが入力欄に戻ったことの両方を待つ
/// （押してもフォーカスが入力欄に残る環境でも、予約されたフォーカスの前に次の入力を始めない）。
async function clickAndRefocus(button: Locator, editor: Locator): Promise<void> {
  await button.click();
  await button.page().evaluate(
    () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
  );
  await expect(editor).toBeFocused();
}

test("SQL の画面で結合・集計・続きの読み込みができ、拒否は理由と位置と候補を出す", async ({ page, browser }) => {
  // bob だけが見えるテーブル（alice からは存在しないテーブルと同じに見えるはず）。
  const bobCtx = await browser.newContext();
  const bob = await bobCtx.newPage();
  await loginAs(bob, "bob");
  const secret = uniqueName("e2e_bob専用");
  await post(bob, "/api/data/tables", {
    name: secret,
    schema: { fields: [{ key: "name", display_name: "名前", type: "text", indexed: true }] },
  });
  await bobCtx.close();

  await loginViaKeycloak(page); // alice
  const cust = uniqueName("e2e_顧客");
  const deal = uniqueName("e2e_案件");
  const c = await post(page, "/api/data/tables", {
    name: cust,
    schema: { fields: [{ key: "name", display_name: "会社名", type: "text", indexed: true }], aggregate_min_rows: 1 },
  });
  const d = await post(page, "/api/data/tables", {
    name: deal,
    schema: {
      fields: [
        { key: "title", display_name: "件名", type: "text", indexed: true },
        {
          key: "customer",
          display_name: "顧客",
          type: "record_ref",
          ref_table: c.id,
          indexed: true,
          link: { cardinality: "many_to_one", symmetric_key: "deals" },
        },
        { key: "amount", display_name: "金額", type: "number", indexed: true },
      ],
      aggregate_min_rows: 1,
    },
  });
  const yamada = await post(page, `/api/data/tables/${c.id}/records`, { data: { name: "山田精工" } });
  const sakura = await post(page, `/api/data/tables/${c.id}/records`, { data: { name: "さくらマート" } });
  for (const [title, custId, amount] of [
    ["刷新", yamada.id, 500],
    ["POS", sakura.id, 300],
    ["保守", yamada.id, 80],
  ] as const) {
    await post(page, `/api/data/tables/${d.id}/records`, { data: { title, customer: [custId], amount } });
  }
  // 続きの読み込み用に 1 ページ（50 件）を超える行を足す。
  for (let i = 0; i < 52; i += 13) {
    await Promise.all(
      Array.from({ length: Math.min(13, 52 - i) }, (_, k) =>
        post(page, `/api/data/tables/${d.id}/records`, { data: { title: `追加${i + k}`, amount: 1 } }),
      ),
    );
  }

  // テーブルの画面の「SQL」から開くと、そのテーブルの例が入る。
  await page.goto(`/data/${d.id}`);
  await page.getByTestId("open-sql-table").click();
  // 手元の next dev は初めて開く画面をその場でコンパイルする（5 秒を超える）ので、移った先の URL は長めに待つ。
  await expect(page).toHaveURL(new RegExp(`/data/sql\\?table=${d.id}$`), { timeout: 20_000 });
  // 入力欄は CodeMirror（contenteditable）。中身は .cm-content の文字で確かめる。
  const editor = page.getByTestId("sql-editor").locator(".cm-content");
  await expect(editor).toHaveText(`SELECT title, amount FROM "${deal}" LIMIT 50`);

  // 一覧の「SQL」からも開ける。
  await page.goto("/data");
  await page.getByTestId("open-sql").click();
  await expect(page).toHaveURL(/\/data\/sql$/, { timeout: 20_000 });
  await expect(editor).toBeVisible();

  // 参照一覧から列名を入れられる（押すとカーソル位置に入る）。
  await editor.fill("SELECT ");
  const ref = page.getByTestId("sql-reference");
  await ref.getByPlaceholder("テーブル・列を探す").fill(deal);
  await clickAndRefocus(ref.getByRole("button", { name: /^title/ }), editor);
  await expect(editor).toHaveText("SELECT title");

  // テーブル名は補完できる。日本語で打っても候補が出て、記号を含む名前は引用符で囲んで入る。
  await editor.fill("SELECT title FROM ");
  await page.keyboard.press("End");
  await page.keyboard.type("案件");
  const option = page.locator(".cm-tooltip-autocomplete li", { hasText: deal });
  await expect(option).toBeVisible();
  await option.click();
  await expect(editor).toHaveText(`SELECT title FROM "${deal}"`);

  // 結合と集計（Ctrl+Enter で実行）。名前に記号（-）を含むので二重引用符で囲む。
  await editor.fill(
    `SELECT c.name, SUM(d.amount) AS total FROM "${deal}" d JOIN "${cust}" c ON d.customer = c._id GROUP BY c.name ORDER BY total DESC`,
  );
  await editor.press("Control+Enter");
  const result = page.getByTestId("sql-result");
  const rows = result.locator("table[role=grid] tbody tr");
  await expect(result).toHaveAttribute("data-rows", "2", { timeout: 15_000 });
  await expect(rows.first()).toContainText("山田精工");
  await expect(rows.first()).toContainText("580");

  // LIMIT を書けばその件数で終わる（続きは出さない）。
  await editor.fill(`SELECT title FROM "${deal}" LIMIT 2`);
  await page.getByTestId("sql-run").click();
  await expect(page.getByTestId("sql-result-count")).toHaveText("2 行");
  await expect(result).toHaveAttribute("data-more", "0");

  // LIMIT を省くと 50 件ずつ読み、表を下へスクロールすると続きを読む。
  await editor.fill(`SELECT title, amount FROM "${deal}"`);
  await page.getByTestId("sql-run").click();
  await expect(page.getByTestId("sql-result-count")).toHaveText("50 行（続きあり）");
  await expect(result).toHaveAttribute("data-rows", "50");
  // 続きの読み込みが失敗したら、同じ位置を繰り返し読みに行かず、理由と「読み込み直す」を出す。
  let failedMore = 0;
  await page.route("**/api/data/sql", async (route) => {
    if (route.request().postDataJSON()?.cursor && failedMore === 0) {
      failedMore += 1;
      await route.fulfill({ status: 503, contentType: "application/json", body: JSON.stringify({ title: "unavailable", status: 503 }) });
      return;
    }
    await route.continue();
  });
  const box = await result.boundingBox();
  if (!box) throw new Error("結果の表が見えない");
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.wheel(0, 4000);
  const moreError = page.getByTestId("sql-more-error");
  await expect(moreError).toBeVisible();
  // 「同じ位置を繰り返し読みに行かない」は起きないことの確かめなので、待つべき状態が無い。読み込みの失敗を
  // 出した後の一定の間に、続きの読み込みが 1 回より増えないことを見る（この待ちは結果を待つためのものではない）。
  await page.waitForTimeout(800);
  expect(failedMore).toBe(1);
  await expect(result).toHaveAttribute("data-rows", "50");
  // 読み直しの応答を待つあいだも理由は残し、成功してから消す。
  let releaseRetry: () => void = () => {};
  const retryHeld = new Promise<void>((r) => (releaseRetry = r));
  await page.unroute("**/api/data/sql");
  await page.route("**/api/data/sql", async (route) => {
    if (route.request().postDataJSON()?.cursor) await retryHeld;
    await route.continue();
  });
  await moreError.getByRole("button", { name: "読み込み直す" }).click();
  await expect(page.getByTestId("sql-loading-more")).toBeVisible();
  await expect(moreError).toBeVisible();
  releaseRetry();
  await expect(moreError).toHaveCount(0);
  await expect(page.getByTestId("sql-result-count")).toHaveText("55 行");
  await expect(result).toHaveAttribute("data-rows", "55");
  await expect(result).toHaveAttribute("data-more", "0");
  await page.unroute("**/api/data/sql");

  // 名前の誤り: 理由・位置・候補。一番近い候補を押すと誤った名前を置き換える。
  await editor.fill(`SELECT titel FROM "${deal}"`);
  await page.getByTestId("sql-run").click();
  const err = page.getByTestId("sql-error");
  await expect(err).toContainText("名前が見つかりません");
  await expect(err.getByTestId("sql-error-location")).toContainText("SELECT titel");
  const first = err.getByTestId("sql-error-expected").getByRole("button").first();
  await expect(first).toHaveText("title");
  await clickAndRefocus(first, editor);
  await expect(editor).toHaveText(`SELECT title FROM "${deal}"`);

  // 結合では候補が `別名.列` になる。列の誤りは修飾名ごと、別名の誤りは別名だけを置き換える。
  const join = `FROM "${deal}" d JOIN "${cust}" c ON d.customer = c._id`;
  await editor.fill(`SELECT d.titel ${join}`);
  await page.getByTestId("sql-run").click();
  await expect(err.getByTestId("sql-error-expected").getByRole("button").first()).toHaveText("d.title");
  await clickAndRefocus(err.getByTestId("sql-error-expected").getByRole("button").first(), editor);
  await expect(editor).toHaveText(`SELECT d.title ${join}`);
  await editor.fill(`SELECT x.title ${join}`);
  await page.getByTestId("sql-run").click();
  await clickAndRefocus(err.getByTestId("sql-error-expected").getByRole("button", { name: "d", exact: true }), editor);
  await expect(editor).toHaveText(`SELECT d.title ${join}`);

  // 部分集合外（DML）: 理由。
  await editor.fill(`DELETE FROM "${deal}"`);
  await page.getByTestId("sql-run").click();
  await expect(err).toContainText("使えない書き方です");

  // 見えないテーブル（bob のもの）と存在しないテーブルは、名前以外が同じ表示。候補（見えるテーブル）も
  // 同じ集合。画面は候補を書いた名前に近い順に 40 件までしか出さないので（sql-result.tsx）、見えるテーブルが
  // 40 を超えると（先に走った spec・同じ DB での繰り返しのテーブルが積み上がる）画面の候補は名前で変わる。
  // 候補の集合はサーバの拒否（全件）で比べ、画面ではその一部であることと伏せた名前が無いことを確かめる。
  const shown = async (name: string) => {
    await editor.fill(`SELECT name FROM "${name}"`);
    const responded = page.waitForResponse(
      (r) => r.url().endsWith("/api/data/sql") && r.request().method() === "POST" && r.request().postDataJSON()?.sql?.includes(name),
    );
    await page.getByTestId("sql-run").click();
    const rejection = (await (await responded).json()) as { expected?: string[] } & Record<string, unknown>;
    await expect(err).toContainText(name);
    const message = (await err.locator("p").allInnerTexts()).join("\n").replaceAll(name, "X");
    const buttons = await err.getByTestId("sql-error-expected").getByRole("button").allInnerTexts();
    const expected = [...(rejection.expected ?? [])].sort();
    expect(expected.length).toBeGreaterThan(0);
    expect(expected).not.toContain(name);
    // 画面の候補は重複なく全件の一部で、件数は min(全件, 40)。全件が 40 以下なら全件と同じ集合になる。
    expect(new Set(buttons).size).toBe(buttons.length);
    for (const b of buttons) expect(expected).toContain(b);
    expect(buttons).toHaveLength(Math.min(expected.length, 40));
    if (expected.length <= 40) expect([...buttons].sort()).toEqual(expected);
    const server = JSON.stringify({ ...rejection, expected }).replaceAll(name, "X");
    return { message, server, buttons };
  };
  const hidden = await shown(secret);
  const absent = uniqueName("e2e_存在しない");
  const missing = await shown(absent);
  expect(missing.message).toEqual(hidden.message);
  expect(missing.server).toEqual(hidden.server);
  expect(hidden.buttons).not.toContain(secret);

  // 書きかけは再読込しても残る（ユーザー単位の保存）。保存（打ち終えて少し後）が済んだのを確かめてから読み直す。
  const draft = `SELECT name FROM "${absent}"`;
  await expect
    .poll(() =>
      page.evaluate(
        (want) => Object.entries(window.localStorage).some(([k, v]) => k.startsWith("shiki.sql-drafts.v1@") && v === want),
        draft,
      ),
    )
    .toBe(true);
  await page.reload();
  await expect(editor).toHaveText(draft);
});
