import { test, expect, type Page } from "@playwright/test";

import { loginAs, loginViaKeycloak } from "./helpers";

/// AI 活用分析（#751）と回答の評価の E2E。
/// 前提: dev seed で alice が組織管理者、bob は一般メンバー。LLM=stub。
test.describe("AI 活用分析", () => {
  test("管理者は 4 画面を行き来でき、個人別は設定でオンにしたときだけ見られる", async ({ page }) => {
    await loginViaKeycloak(page);
    await page.goto("/admin/ai/insights");
    await expect(page.getByRole("heading", { name: "活用分析" })).toBeVisible();
    await expect(page.getByRole("region", { name: "指標" })).toContainText("利用率");

    // サブメニュー（AI のプロダクトメニュー）で移動しても期間の絞り込みは保たれる。
    const menu = page.getByRole("navigation", { name: "AI" });
    await page.getByRole("tab", { name: "90日" }).click();
    await menu.getByRole("link", { name: "利用者と部署" }).click();
    await expect(page.getByRole("heading", { name: "利用者と部署" })).toBeVisible();
    await expect(page.getByRole("tab", { name: "90日" })).toHaveAttribute("aria-selected", "true");
    await menu.getByRole("link", { name: "用途", exact: true }).click();
    await expect(page.getByRole("heading", { name: "用途", exact: true })).toBeVisible();
    await expect(page.getByText("使われている機能")).toBeVisible();
    await menu.getByRole("link", { name: "効果", exact: true }).click();
    await expect(page.getByRole("heading", { name: "効果", exact: true })).toBeVisible();
    await expect(page.getByText("削減時間の内訳")).toBeVisible();

    // 個人別はオフの間は案内だけ。設定でオンにすると「表示する」で一覧が開ける。
    await page.goto("/admin/ai/insights/adoption");
    await expect(page.getByText("個人単位の表示はオフです")).toBeVisible();
    await page.goto("/admin/ai/insights/settings");
    const individual = page.getByRole("switch", { name: "個人単位の表示" });
    await expect(individual).not.toBeChecked();
    await individual.click();
    await page.getByRole("button", { name: "変更を保存" }).click();
    await expect(page.getByText("分析の設定を保存しました", { exact: true })).toBeVisible();

    await page.goto("/admin/ai/insights/adoption");
    await page.getByRole("button", { name: "表示する" }).click();
    await expect(page.getByRole("table", { name: "個人別の利用" }).or(page.getByText("この期間に使った人はいません"))).toBeVisible();

    // 後片付け（再実行でも同じ前提にする）。
    await page.goto("/admin/ai/insights/settings");
    await page.getByRole("switch", { name: "個人単位の表示" }).click();
    await page.getByRole("button", { name: "変更を保存" }).click();
    await expect(page.getByText("分析の設定を保存しました", { exact: true })).toBeVisible();
  });

  test("検索の取りこぼしは件数の推移・原因の内訳・事例を出す", async ({ page }) => {
    // 画面を開くだけ（会話・評価は作らない。後続のテストに状態を残さないため）。
    // 検索語・本文・検索した人が応答に入らないことは Rust の結合テスト（insights_misses_it）が確かめている。
    await loginViaKeycloak(page);
    await page.goto("/admin/ai/insights");
    await page.getByRole("navigation", { name: "AI" }).getByRole("link", { name: "検索の取りこぼし" }).click();
    await expect(page.getByRole("heading", { name: "検索の取りこぼし" })).toBeVisible();
    const tiles = page.getByRole("region", { name: "取りこぼしの件数" });
    for (const label of ["ゼロ件", "引用されなかった", "検索し直し", "本人申告"]) {
      await expect(tiles).toContainText(label);
    }
    await expect(page.getByText("件数の推移")).toBeVisible();
    await expect(page.getByText("原因の内訳")).toBeVisible();
    // 事例は表・「事例はありません」・「5 人未満のため表示しません」のどれか（dev seed の人数による）。
    await expect(
      page
        .getByRole("table", { name: /取りこぼしの事例/ })
        .or(page.getByText("この期間に取りこぼしの事例はありません"))
        .or(page.getByText(/5 人未満のため、個人が分からないよう/)),
    ).toBeVisible();
  });

  test("前提の時間は範囲外だと保存できない", async ({ page }) => {
    await loginViaKeycloak(page);
    await page.goto("/admin/ai/insights/settings");
    await page.getByLabel("時給（円）").fill("0");
    await expect(page.getByText("時給は 1〜100,000 円の整数で入力してください")).toBeVisible();
    await expect(page.getByRole("button", { name: "変更を保存" })).toBeDisabled();
    await page.getByRole("button", { name: "取り消す" }).click();
  });

  test("一般メンバーには開かない", async ({ page }) => {
    await loginAs(page, "bob");
    await page.goto("/admin/ai/insights");
    await expect(page.getByText("組織の管理者だけが使えます")).toBeVisible();
  });
});

/// 回答の評価の保存（PUT / DELETE）が返るのを待つ。`match` で送った中身も絞れる。
function feedbackSaved(
  page: Page,
  method: "PUT" | "DELETE",
  match: (body: { rating?: string; category?: string | null }) => boolean = () => true,
) {
  return page.waitForResponse(
    (r) =>
      /\/messages\/[^/]+\/feedback$/.test(r.url()) &&
      r.request().method() === method &&
      r.ok() &&
      match((r.request().postDataJSON() ?? {}) as { rating?: string; category?: string | null }),
  );
}

/// 入力欄（Tiptap）のチャンクを止めたまま会話を開く。返す関数を呼ぶとチャンクを流し、入力欄が出る。
/// ルートを張るとブラウザのキャッシュは使われないので、開き直したときにチャンクを取り直す。
/// 入力欄のチャンクは、入力欄に付けるクラス名（composer-editor）で見分ける。
async function openWithComposerHeld(page: Page, url: string): Promise<() => void> {
  let release = () => {};
  const released = new Promise<void>((resolve) => (release = resolve));
  await page.route(/\/_next\/static\/chunks\/.+\.js$/, async (route) => {
    const res = await route.fetch();
    const body = await res.text();
    if (body.includes("composer-editor")) await released;
    await route.fulfill({ response: res, body });
  });
  // 止めたチャンクを読み込みの完了（load）まで待つことがあるので、goto は応答が返ったところで抜ける。
  await page.goto(url, { waitUntil: "commit" });
  return release;
}

/// ページの requestAnimationFrame を溜めて止める。返す関数を呼ぶと、溜めた分を流して元に戻す。
/// Playwright 自身の待ち（要素が動いていないかの確認）は別の世界の requestAnimationFrame を使うので止まらない。
async function holdAnimationFrames(page: Page): Promise<() => Promise<void>> {
  const held = await page.evaluateHandle(() => {
    const original = {
      request: window.requestAnimationFrame,
      cancel: window.cancelAnimationFrame,
    };
    const queue = new Map<number, FrameRequestCallback>();
    // 溜めた分の番号は、本物の番号と重ならない大きな数から振る。負の数は使わない: 吹き出しの位置を決める
    // floating-ui が「まだ頼んでいない」の印に -1 を使い、そのまま取り消すので、溜めた分が消える。
    let id = 1_000_000_000;
    window.requestAnimationFrame = (callback) => {
      queue.set(++id, callback);
      return id;
    };
    window.cancelAnimationFrame = (handle) => {
      if (!queue.delete(handle)) original.cancel.call(window, handle);
    };
    return {
      flush() {
        window.requestAnimationFrame = original.request;
        window.cancelAnimationFrame = original.cancel;
        for (const callback of queue.values()) callback(performance.now());
      },
    };
  });
  return () => held.evaluate((h) => h.flush());
}

test.describe("回答の評価", () => {
  test("👍/👎 を付け直せて、👎 には理由を選べ、再読込しても残る", async ({ page }) => {
    await loginViaKeycloak(page);
    await page.getByLabel("メッセージを入力").fill("評価の E2E");
    await page.getByRole("button", { name: "送信" }).click();
    await page.waitForURL(/\/c\//);
    const up = page.getByRole("button", { name: "役に立った" }).last();
    const down = page.getByRole("button", { name: "役に立たなかった" }).last();
    await expect(down).toBeVisible({ timeout: 30_000 });

    await up.click();
    await expect(up).toHaveAttribute("aria-pressed", "true");
    await down.click();
    await expect(up).toHaveAttribute("aria-pressed", "false");
    await expect(down).toHaveAttribute("aria-pressed", "true");
    // 表示は押した時点で変わるが、保存は後から順に送られる。保存が返る前に読み直すと、
    // 読み直した画面は保存前の値になる（CI の flaky）。最後の保存が返ってから読み直す。
    const reasonSaved = feedbackSaved(page, "PUT", (body) => body.category === "not_found");
    await page.getByRole("button", { name: "社内の情報が見つからない" }).click();
    await reasonSaved;

    await page.reload();
    await expect(page.getByRole("button", { name: "役に立たなかった" }).last()).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    // もう一度押すと取り消せる。
    const cleared = feedbackSaved(page, "DELETE");
    await page.getByRole("button", { name: "役に立たなかった" }).last().click();
    await cleared;
    await page.reload();
    await expect(page.getByRole("button", { name: "役に立たなかった" }).last()).toHaveAttribute(
      "aria-pressed",
      "false",
    );
  });
  test("入力欄を待つ間に、利用者でなくプログラムがフォーカスを動かしても、入力欄は自動でフォーカスを取る", async ({
    page,
  }) => {
    // 外での操作として数えるのは利用者の入力（押す・キー）だけ。画面の切り替えでルーターが移すフォーカス
    // などで自動フォーカスを止めないことを確かめる。
    await loginViaKeycloak(page);
    await page.getByLabel("メッセージを入力").fill("自動フォーカスの E2E");
    await page.getByRole("button", { name: "送信" }).click();
    await page.waitForURL(/\/c\//);
    const down = page.getByRole("button", { name: "役に立たなかった" }).last();
    await expect(down).toBeVisible({ timeout: 30_000 });

    const release = await openWithComposerHeld(page, page.url());
    const composer = page.getByLabel("メッセージを入力");
    await expect(down).toBeVisible({ timeout: 30_000 });
    await expect(composer).toHaveCount(0);
    await down.evaluate((el: HTMLElement) => el.focus());
    await expect(down).toBeFocused();
    release();
    await expect(composer).toBeFocused();
  });

  test("入力欄を待つ間に Tab で外へフォーカスを移したら、後から出る入力欄はフォーカスを奪わない", async ({
    page,
  }) => {
    // キーボードで操作する人が、入力欄が出る前に Tab で別の所へ移った場合（どこにもフォーカスが無い
    // 状態から Tab を押した場合を含む）。
    await loginViaKeycloak(page);
    await page.getByLabel("メッセージを入力").fill("Tab の E2E");
    await page.getByRole("button", { name: "送信" }).click();
    await page.waitForURL(/\/c\//);
    const down = page.getByRole("button", { name: "役に立たなかった" }).last();
    await expect(down).toBeVisible({ timeout: 30_000 });

    const release = await openWithComposerHeld(page, page.url());
    const composer = page.getByLabel("メッセージを入力");
    await expect(down).toBeVisible({ timeout: 30_000 });
    await expect(composer).toHaveCount(0);
    await expect.poll(() => page.evaluate(() => document.activeElement === document.body)).toBe(true);
    await page.keyboard.press("Tab");
    const moved = await page.evaluate(() => {
      const el = document.activeElement;
      return el && el !== document.body ? el.outerHTML.slice(0, 80) : null;
    });
    expect(moved).not.toBeNull();
    release();
    await expect(composer).toBeVisible();
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    await expect(composer).not.toBeFocused();
  });

  test("会話を開いてすぐ 👎 を押しても、後から出る入力欄に理由の吹き出しを閉じられない", async ({ page }) => {
    // 入力欄（Tiptap）は別チャンクで後から出て、出たときに自動でフォーカスを取る。回答が先に出て
    // 👎 を押した後に入力欄が出ると、フォーカスが移った吹き出しが「外へ出た」とみなして閉じ、理由を
    // 選べなかった（CI の遅い環境で、会話を開き直した直後に起きていた flaky）。入力欄のチャンクを
    // 止めて、その順を確実に作る。
    await loginViaKeycloak(page);
    await page.getByLabel("メッセージを入力").fill("評価の吹き出しの E2E");
    await page.getByRole("button", { name: "送信" }).click();
    await page.waitForURL(/\/c\//);
    await expect(page.getByRole("button", { name: "役に立たなかった" }).last()).toBeVisible({
      timeout: 30_000,
    });
    const threadUrl = page.url();

    const release = await openWithComposerHeld(page, threadUrl);
    const composer = page.getByLabel("メッセージを入力");
    const down = page.getByRole("button", { name: "役に立たなかった" }).last();
    await expect(down).toBeVisible({ timeout: 30_000 });
    await expect(composer).toHaveCount(0);

    await down.click();
    const reason = page.getByRole("button", { name: "社内の情報が見つからない" });
    await expect(reason).toBeVisible();
    release();
    await expect(composer).toBeVisible();
    // 自動フォーカスは次のフレームで移るので、2 フレーム流してから確かめる。
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    await expect(composer).not.toBeFocused();
    await expect(reason).toBeVisible();
    const saved = feedbackSaved(page, "PUT", (body) => body.category === "not_found");
    // 理由を選ぶと吹き出しは閉じる（検索が無効な CI の構成）。消えていくボタンは見ず、保存で確かめる。
    await reason.click();
    await saved;
  });

  test("入力欄が出てから自動フォーカスが動くまでの間に 👎 を押しても、理由の吹き出しを閉じられない", async ({
    page,
  }) => {
    // 自動フォーカスは、入力欄が出た次のフレームで移る。その 1 フレームの間に 👎 が押されると、
    // 押す前の判定のままフォーカスを取り、開いた吹き出しが閉じていた（CI の flaky・#1609）。
    // フレームを止めて、その順を確実に作る。
    await loginViaKeycloak(page);
    await page.getByLabel("メッセージを入力").fill("自動フォーカスの直前に押す E2E");
    await page.getByRole("button", { name: "送信" }).click();
    await page.waitForURL(/\/c\//);
    const down = page.getByRole("button", { name: "役に立たなかった" }).last();
    await expect(down).toBeVisible({ timeout: 30_000 });

    const release = await openWithComposerHeld(page, page.url());
    const composer = page.getByLabel("メッセージを入力");
    await expect(down).toBeVisible({ timeout: 30_000 });
    await expect(composer).toHaveCount(0);
    const flushFrames = await holdAnimationFrames(page);
    release();
    await expect(composer).toBeVisible();
    await expect(composer).not.toBeFocused();

    await down.click();
    const reason = page.getByRole("button", { name: "社内の情報が見つからない" });
    await expect(reason).toBeVisible();
    await flushFrames();
    await expect(composer).not.toBeFocused();
    await expect(reason).toBeVisible();
    const saved = feedbackSaved(page, "PUT", (body) => body.category === "not_found");
    // 理由を選ぶと吹き出しは閉じる（検索が無効な CI の構成）。消えていくボタンは見ず、保存で確かめる。
    await reason.click();
    await saved;
  });
});

test.describe("見つからなかった文書", () => {
  test("「見つからない」で出てほしかった文書を選ぶと、見落とした段階が出て、管理画面で数えられる", async ({
    page,
  }) => {
    await loginViaKeycloak(page);
    const name = `旅費規程-${Date.now()}.txt`;
    // 一覧を読み終えてから入れる（読み込み前だとアップロードの処理がまだ付いていない）。
    const listed = page.waitForResponse((r) => r.url().includes("/api/nodes?") && r.ok());
    await page.goto("/drive");
    await listed;
    const finalized = page.waitForResponse(
      (r) => /\/api\/files\/[^/]+\/finalize$/.test(r.url()) && r.ok(),
      { timeout: 60_000 },
    );
    await page
      .locator('input[type="file"]:not([webkitdirectory])')
      .first()
      .setInputFiles({
        name,
        mimeType: "text/plain",
        buffer: Buffer.from("出張の宿泊費の上限は 1 泊 1 万 2 千円です。"),
      });
    const fileId = ((await (await finalized).json()) as { id: string }).id;

    // CI の E2E は検索（RAG）を無効にして動かすので、サーバは「選べない」と返す（検索が無いと
    // 調べられないため）。そのときだけ、検索に依存する応答（選べるか・調べた結果・集計）を
    // 差し替えて画面の流れを確かめる。サーバ側の判定・保存・拒否は Rust の結合テスト
    // （chat_http・search_diagnose_it・insights_it）が実 DB で確かめている。
    let stubbed = false;
    await page.route(/\/api\/threads\/[^/]+\/feedback$/, async (route) => {
      const res = await route.fetch();
      const body = (await res.json()) as { expected_docs_enabled: boolean };
      if (!body.expected_docs_enabled) stubbed = true;
      await route.fulfill({ response: res, json: { ...body, expected_docs_enabled: true } });
    });
    await page.route(/\/feedback\/expected$/, async (route) => {
      if (!stubbed) return route.continue();
      await route.fulfill({
        json: {
          items: [
            {
              file_id: fileId,
              stage: "indexing",
              dense_rank: null,
              keyword_rank: null,
              rerank_rank: null,
              score: null,
            },
          ],
        },
      });
    });
    await page.route(/\/api\/org-admin\/insights\/missed-documents/, async (route) => {
      if (!stubbed) return route.continue();
      await route.fulfill({
        json: {
          items: [{ file_id: fileId, name, count: 1, stages: [{ stage: "indexing", count: 1 }] }],
          hidden: [],
          total: 1,
        },
      });
    });

    await page.goto("/");
    await page.getByLabel("メッセージを入力").fill("出張の宿泊費の上限は？");
    await page.getByRole("button", { name: "送信" }).click();
    await page.waitForURL(/\/c\//);
    const down = page.getByRole("button", { name: "役に立たなかった" }).last();
    await expect(down).toBeVisible({ timeout: 30_000 });
    await down.click();
    await page
      .getByRole("button", { name: "社内の情報が見つからない" })
      .click();
    await page
      .getByRole("button", { name: /出てほしかった文書を選ぶ/ })
      .click();

    const dialog = page.getByRole("dialog", {
      name: "出てほしかった文書を教えてください",
    });
    await expect(dialog).toBeVisible();
    await expect(dialog.getByRole("button", { name: "送信" })).toBeDisabled();
    await dialog.getByRole("button", { name: "ドライブから選ぶ" }).click();
    const picker = page.getByRole("dialog", {
      name: "出てほしかった文書を選ぶ",
    });
    await picker.getByRole("button", { name }).click();
    await expect(
      dialog.getByRole("list", { name: "選んだ文書" }),
    ).toContainText(name);
    await dialog.getByRole("button", { name: "送信" }).click();
    const result = dialog.getByRole("status");
    await expect(result).toContainText("ありがとうございます", {
      timeout: 30_000,
    });
    await expect(result).toContainText(name);
    await dialog.getByText("閉じる", { exact: true }).click();
    await expect(dialog).toBeHidden();

    // 管理者（alice）は文書ごとの回数を見られる（質問・選んだ人は出ない）。
    await page.goto("/admin/ai/insights/missed-documents");
    await expect(
      page.getByRole("heading", { name: "見つからなかった文書" }),
    ).toBeVisible();
    await expect(
      page.getByRole("row", { name: new RegExp(name) }),
    ).toBeVisible();
  });

  test("回答の後に入れた文書が再検索で見つかっても、回答時に見つかったとは表示しない", async ({
    page,
  }) => {
    await loginViaKeycloak(page);
    // 先に質問して回答を受け取る（この時点で次の文書はまだ無い＝回答時の検索の対象外）。
    await page.goto("/");
    await page.getByLabel("メッセージを入力").fill("出張の日当はいくら？");
    await page.getByRole("button", { name: "送信" }).click();
    await page.waitForURL(/\/c\//);
    const threadUrl = page.url();
    await expect(
      page.getByRole("button", { name: "役に立たなかった" }).last(),
    ).toBeVisible({ timeout: 30_000 });

    // 回答の後に文書を入れる。
    const name = `日当規程-${Date.now()}.txt`;
    const listed = page.waitForResponse((r) => r.url().includes("/api/nodes?") && r.ok());
    await page.goto("/drive");
    await listed;
    const finalized = page.waitForResponse(
      (r) => /\/api\/files\/[^/]+\/finalize$/.test(r.url()) && r.ok(),
      { timeout: 60_000 },
    );
    await page
      .locator('input[type="file"]:not([webkitdirectory])')
      .first()
      .setInputFiles({
        name,
        mimeType: "text/plain",
        buffer: Buffer.from("出張の日当は 1 日 2 千円です。"),
      });
    const fileId = ((await (await finalized).json()) as { id: string }).id;

    // 再検索で「見つかった（included）」になった場合の表示を確かめる。検索の有無に左右されないよう、
    // 調べた結果は常に included に差し替える（判定そのものは Rust の結合テストが確かめている）。
    await page.route(/\/api\/threads\/[^/]+\/feedback$/, async (route) => {
      const res = await route.fetch();
      const body = (await res.json()) as { expected_docs_enabled: boolean };
      await route.fulfill({ response: res, json: { ...body, expected_docs_enabled: true } });
    });
    await page.route(/\/feedback\/expected$/, (route) =>
      route.fulfill({
        json: {
          items: [
            {
              file_id: fileId,
              stage: "included",
              dense_rank: 1,
              keyword_rank: 1,
              rerank_rank: 1,
              score: 0.9,
            },
          ],
        },
      }),
    );

    await page.goto(threadUrl);
    const down = page.getByRole("button", { name: "役に立たなかった" }).last();
    await expect(down).toBeVisible({ timeout: 30_000 });
    await down.click();
    await page.getByRole("button", { name: "社内の情報が見つからない" }).click();
    await page.getByRole("button", { name: /出てほしかった文書を選ぶ/ }).click();
    const dialog = page.getByRole("dialog", { name: "出てほしかった文書を教えてください" });
    await dialog.getByRole("button", { name: "ドライブから選ぶ" }).click();
    await page
      .getByRole("dialog", { name: "出てほしかった文書を選ぶ" })
      .getByRole("button", { name })
      .click();
    await dialog.getByRole("button", { name: "送信" }).click();

    const result = dialog.getByRole("status");
    await expect(result).toContainText("ありがとうございます", { timeout: 30_000 });
    await expect(result).toContainText("現在の状態でもう一度検索した結果です");
    await expect(
      result.getByRole("list", { name: "再検索の結果" }).getByRole("listitem"),
    ).toContainText("今回の再検索では見つかりました。回答時に使われたかは分かりません。");
    // 回答時に見つかっていた・回答の作り方が原因、とは言わない。
    await expect(result).not.toContainText("見つかっていました");
    await expect(result).not.toContainText("回答の作り方");
  });

  test("組織の設定でオフにすると、出てほしかった文書を選べない", async ({
    page,
  }) => {
    await loginViaKeycloak(page);
    await page.goto("/admin/ai/insights/settings");
    const toggle = page.getByRole("switch", {
      name: "見つからなかった文書を教えてもらう",
    });
    await expect(toggle).toBeChecked();
    await toggle.click();
    await page.getByRole("button", { name: "変更を保存" }).click();
    await expect(
      page.getByText("分析の設定を保存しました", { exact: true }),
    ).toBeVisible();
    try {
      await page.goto("/");
      await page.getByLabel("メッセージを入力").fill("設定オフの確認");
      await page.getByRole("button", { name: "送信" }).click();
      await page.waitForURL(/\/c\//);
      const down = page
        .getByRole("button", { name: "役に立たなかった" })
        .last();
      await expect(down).toBeVisible({ timeout: 30_000 });
      await down.click();
      await page
        .getByRole("button", { name: "社内の情報が見つからない" })
        .click();
      await expect(
        page.getByRole("button", { name: /出てほしかった文書を選ぶ/ }),
      ).toHaveCount(0);
    } finally {
      // 後片付け（再実行でも同じ前提にする）。
      await page.goto("/admin/ai/insights/settings");
      await page
        .getByRole("switch", { name: "見つからなかった文書を教えてもらう" })
        .click();
      await page.getByRole("button", { name: "変更を保存" }).click();
      await expect(
        page.getByText("分析の設定を保存しました", { exact: true }),
      ).toBeVisible();
    }
  });
});
