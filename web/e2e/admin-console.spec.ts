import { test, expect, type Page } from "@playwright/test";

import { loginAs, loginViaKeycloak, stubChatModel } from "./helpers";

/// 管理コンソール（AI）とチャットのモデル選択（#553）の E2E。
/// 前提: dev seed で alice が組織管理者（organization#admin）、bob は一般メンバー。LLM=stub。
test.describe("管理コンソール", () => {
  test("管理者はアカウントメニューから入り、AI の画面を開ける", async ({ page }) => {
    await loginViaKeycloak(page);
    await page.getByRole("button", { name: "アカウントメニューを開く" }).click();
    await page.getByRole("menuitem", { name: "管理コンソール" }).click();
    await page.waitForURL(/\/admin$/);
    await expect(page.getByRole("heading", { name: "ホーム" })).toBeVisible();

    // レールから AI へ（利用量が入口）。
    await page.getByRole("link", { name: "AI" }).click();
    await page.waitForURL(/\/admin\/ai\/usage$/);
    await expect(page.getByRole("heading", { name: "利用量" })).toBeVisible();
    await expect(page.getByRole("region", { name: "指標" })).toContainText("呼び出し");

    // モデル: カタログ表と Auto 行が出る。
    await page.getByRole("link", { name: "モデル" }).click();
    // 完全一致で引く。部分一致だと、データ読込後に出る「モデルカタログ」パネルの見出しにも当たり、
    // 読込が先に終わると strict mode violation で落ちる（タイミング依存のフレーキー）。
    await expect(page.getByRole("heading", { name: "モデル", exact: true })).toBeVisible();
    await expect(page.getByRole("radio", { name: "Auto を既定にする" })).toBeChecked();

    // 円換算レートを入れて保存できる（保存後は読み直した値が入っている）。
    // 再実行でも差分が出るよう、いまの値と違う値を入れる。
    const rate = page.getByLabel("円換算レート");
    const next = (await rate.inputValue()) === "150" ? "151" : "150";
    await rate.fill(next);
    await page.getByRole("button", { name: "変更を保存" }).click();
    await expect(page.getByText("AI の設定を保存しました", { exact: true })).toBeVisible();
    await expect(rate).toHaveValue(next);

    // 範囲外は保存ボタンが無効で理由が出る。
    await rate.fill("5000");
    await expect(page.getByText("円換算レートは 1〜1000 円で入力してください")).toBeVisible();
    await expect(page.getByRole("button", { name: "変更を保存" })).toBeDisabled();
    await page.getByRole("button", { name: "取り消す" }).click();

    // プロバイダ: 接続先が 1 つ以上出る（秘密は出さない）。稼働状況のまとめも出る（#1338）。
    await page.getByRole("link", { name: "プロバイダ" }).click();
    await expect(page.getByRole("heading", { name: "プロバイダ" })).toBeVisible();
    await expect(page.getByText("API キー").first()).toBeVisible();
    await expect(page.getByRole("status").filter({ hasText: "秒ごとに更新" })).toBeVisible();
  });

  test("一般メンバーには管理コンソールが開かない", async ({ page }) => {
    await loginAs(page, "bob");
    await page.getByRole("button", { name: "アカウントメニューを開く" }).click();
    await expect(page.getByRole("menuitem", { name: "管理コンソール" })).toHaveCount(0);
    await page.keyboard.press("Escape");
    await page.goto("/admin/ai/models");
    await expect(page.getByText("組織の管理者だけが使えます")).toBeVisible();
  });
});

test.describe("チャットのモデル選択", () => {
  test("送信の左に常に出て、選ぶと「モデル名・思考の深さ」になり、Auto に戻せる", async ({ page }) => {
    await loginViaKeycloak(page);
    await page.goto("/");
    const button = page.getByTestId("model-button");
    await expect(button).toHaveText(/Auto/);
    // 送信まで流すので、実 LLM を呼ばない stub のモデルを選ぶ（手元の設定では一覧の先頭が実 LLM・BUG-85）。
    const stub = await stubChatModel(page);
    test.skip(!stub, "組織で使える stub のモデルが無い（実 LLM を呼ばないよう止める）");

    // 一覧（#583）から stub のモデルを選ぶ。
    await button.click();
    await expect(page.getByTestId("model-picker")).toBeVisible();
    const option = page.getByTestId(`model-option-${stub!.id}`);
    const label = (await option.locator("[data-label]").innerText()).trim();
    await option.click();
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("model-picker")).toHaveCount(0);
    await expect(button).toContainText(label);

    // 送信すると新しいスレッドへ選択が引き継がれる。
    await page.getByLabel("メッセージを入力").fill("こんにちは");
    await page.getByRole("button", { name: "送信" }).click();
    await page.waitForURL(/\/c\/[0-9a-f-]+/i, { timeout: 20_000 });
    await expect(page.getByTestId("model-button")).toContainText(label);

    // 一覧から Auto に戻せる。
    await page.getByTestId("model-button").click();
    await page.getByRole("option", { name: /Auto（おまかせ）/ }).click();
    await expect(page.getByTestId("model-button")).toHaveText(/Auto/);
  });
});

/// Radix のメニュー・ダイアログが閉じきった後のフォーカス処理（`onCloseAutoFocus`）が済んだ回数を数える。
///
/// Radix は中身を DOM から外した後の `setTimeout(0)` で `focusScope.autoFocusOnUnmount` を送り、同じ処理の中で
/// （止められていなければ）トリガへフォーカスを戻す。送った時点で積んだマイクロタスクはその処理の後に走るので、
/// 数が増えた時点でフォーカスの移動は済んでいる。メニューが消えたこと（`role=menu` が 0 件）だけでは、この処理の
/// 前に検査を通ってしまう（#1461）。Radix がこの名前を変えたら数が増えず、待つ所で落ちる（黙って通らない）。
async function countCloseAutoFocus(page: Page) {
  await page.addInitScript(() => {
    const w = window as unknown as { __closeAutoFocus: number };
    w.__closeAutoFocus = 0;
    const dispatch = EventTarget.prototype.dispatchEvent;
    EventTarget.prototype.dispatchEvent = function (event: Event) {
      const result = dispatch.call(this, event);
      if (event.type === "focusScope.autoFocusOnUnmount") queueMicrotask(() => (w.__closeAutoFocus += 1));
      return result;
    };
  });
  return () => page.evaluate(() => (window as unknown as { __closeAutoFocus: number }).__closeAutoFocus);
}

test.describe("チャットのツール", () => {
  test("選んだツールは本文の先頭に入り、押すか先頭で Backspace を押すと外れる", async ({ page }) => {
    const closeAutoFocusDone = await countCloseAutoFocus(page);
    await loginViaKeycloak(page);
    await page.goto("/");
    const input = page.getByLabel("メッセージを入力");

    const plus = page.getByRole("button", { name: "追加メニューを開く" });
    // PC のメニューになってから押す（サーバ描画の直後はスマホのシートのボタンで、押しても開かない）。
    await expect(plus).toHaveAttribute("aria-haspopup", "menu");
    await plus.click();
    await page.getByTestId("composer-tool-web_search").click();
    await page.getByTestId("composer-tool-code_interpreter").click();
    // 閉じるアニメーションを止めておく。止めている間はメニューが閉じきらないので、入力欄へ移るのが
    // 必ず閉じきる前になる（移るのが閉じきった後だと、直す前のアプリでも検査が通ってしまう）。
    await page.addStyleTag({
      content: '[role="menu"][data-state="closed"] { animation-duration: 3600s !important; }',
    });
    const closedBefore = await closeAutoFocusDone();
    await page.keyboard.press("Escape");
    const tokens = page.getByTestId("composer-tool-chip");
    await expect(tokens).toHaveCount(2);

    // 続けて打った文字は語の右から始まる（1 行目だけ字下げ）。入力欄は Markdown の WYSIWYG
    // （contenteditable）なので、fill ではなく打鍵で入れる（カーソルの同期を実際の操作に揃える）。
    // 閉じるアニメーションの途中に入力欄へ移って打つ。
    await input.click();
    await input.pressSequentially("集計して");
    await expect(input).toBeFocused();
    await expect(page.getByRole("menu")).toHaveAttribute("data-state", "closed");
    expect(await closeAutoFocusDone()).toBe(closedBefore);
    // 閉じるアニメーションを終わらせ、閉じた後のフォーカス処理が済んでも、フォーカスは入力欄に残る。
    // ここで「+」へ戻すと続きの打鍵が入力欄に入らない（#1461）。
    await page.getByRole("menu").evaluate((el) => el.getAnimations().forEach((a) => a.finish()));
    await expect(page.getByRole("menu")).toHaveCount(0);
    await expect.poll(closeAutoFocusDone).toBe(closedBefore + 1);
    await expect(input).toBeFocused();
    await expect(input).toHaveText("集計して");
    // 入力欄は Markdown の WYSIWYG（contenteditable）なので、字下げは先頭の段落に付く。
    const indent = await input
      .locator(":scope > :first-child")
      .evaluate((el) => parseFloat(getComputedStyle(el).textIndent));
    expect(indent).toBeGreaterThan(40);

    // 本文の先頭で Backspace → 最後の語（コード実行）が外れる。本文は消えない。キーは今のフォーカス先へ
    // 送る（`input.press` は入力欄へフォーカスし直すので、フォーカスが外れていたことを隠してしまう）。
    await page.keyboard.press("Home");
    await page.keyboard.press("Backspace");
    await expect(tokens).toHaveCount(1);
    await expect(input).toHaveText("集計して");

    // 語を押しても外れる。
    await page.getByRole("button", { name: "Web 検索を外す" }).click();
    await expect(tokens).toHaveCount(0);
    expect(
      await input
        .locator(":scope > :first-child")
        .evaluate((el) => getComputedStyle(el).textIndent),
    ).toBe("0px");
  });

  test("メニューの中から Esc で閉じると、フォーカスは「+」に戻る（PC）", async ({ page }) => {
    const closeAutoFocusDone = await countCloseAutoFocus(page);
    await loginViaKeycloak(page);
    await page.goto("/");
    const plus = page.getByRole("button", { name: "追加メニューを開く" });
    // PC のメニューになってから開く（サーバ描画の直後はスマホのシートのボタン）。入力欄（後から読み込む）が
    // 開いた瞬間のフォーカスを取り終えてから「+」へ移る（先に移ると、そのフォーカスで「+」から外される）。
    await expect(plus).toHaveAttribute("aria-haspopup", "menu");
    await expect(page.getByLabel("メッセージを入力")).toBeFocused();

    // キーボードだけで開く。開くとフォーカスはメニューの中へ移る。そこから Esc で閉じる（入力欄へは移らない）。
    await plus.focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("menu")).toBeVisible();
    await expect
      .poll(() => page.evaluate(() => document.activeElement?.closest('[role="menu"]') != null))
      .toBe(true);
    const closedBefore = await closeAutoFocusDone();
    await page.keyboard.press("Escape");
    await expect.poll(closeAutoFocusDone).toBe(closedBefore + 1);
    await expect(plus).toBeFocused();
  });
});
