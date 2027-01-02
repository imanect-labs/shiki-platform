import { expect, test, type Page } from "@playwright/test";

import { loginViaKeycloak, uniqueName } from "./helpers";

/// 承認カードの中身（#1339・前提: LLM=stub）。
///
/// 生のツール名・共通の定型文・入力の JSON の代わりに、どのファイルに（名前と場所）・何をして（操作ごとに 1 行）・
/// 何が起きるか（副作用）を読める形で出す。生の JSON は「送る内容（JSON）」に畳む。
///
/// stub 駆動: `calltool:<ツール名> <入力 JSON>` でツールを決定的に呼ぶ。承認せず却下して、ファイルは変えない。

async function csrf(page: Page): Promise<string> {
  return (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
}

async function createFolder(page: Page, name: string): Promise<string> {
  const res = await page.request.post("/api/folders", {
    headers: { "X-CSRF-Token": await csrf(page) },
    data: { name, parent_id: null },
  });
  expect(res.status(), await res.text()).toBeLessThan(300);
  return ((await res.json()) as { id: string }).id;
}

async function createNote(page: Page, name: string, parentId: string): Promise<string> {
  const res = await page.request.post("/api/notes", {
    headers: { "X-CSRF-Token": await csrf(page) },
    data: { name, parent_id: parentId, markdown: `# ${name}\n\n## 概要\n\n旧社名の説明。\n` },
  });
  expect(res.status(), await res.text()).toBe(200);
  return ((await res.json()) as { id: string }).id;
}

async function ask(page: Page, text: string) {
  const input = page.getByLabel("メッセージを入力");
  await input.fill(text);
  await page.getByRole("button", { name: "送信" }).click();
}

test("ノートの編集の承認カードに、対象のノートと場所・操作ごとの内容・起きることを出す", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const folderName = uniqueName("承認カードのフォルダ");
  const folderId = await createFolder(page, folderName);
  const noteName = uniqueName("承認カードのメモ");
  const noteId = await createNote(page, noteName, folderId);

  await page.goto("/");
  await ask(
    page,
    `calltool:document.edit ${JSON.stringify({
      node_id: noteId,
      ops: [
        { op: "replace_text", find: "旧社名", replace: "新社名" },
        { op: "delete_section", heading: "概要" },
      ],
    })}`,
  );
  const card = page.getByTestId("approval-card");
  await expect(card).toBeVisible({ timeout: 30_000 });

  // どのファイルに: ノートの名前と今の場所。
  await expect(card.getByTestId("approval-headline")).toHaveText(new RegExp(`${noteName}.* を編集します`));
  await expect(card.getByTestId("approval-location")).toContainText(folderName);
  // 何をして: 操作ごとに 1 行。消す操作は印を付ける。
  const steps = card.getByTestId("approval-steps").getByRole("listitem");
  await expect(steps).toHaveCount(2);
  await expect(steps.nth(0)).toHaveText("「旧社名」を「新社名」に置き換え");
  await expect(steps.nth(1)).toHaveText("見出し「概要」の節を見出しごと削除");
  await expect(steps.nth(1)).toHaveAttribute("data-destructive", "true");
  // 何が起きるか。
  const effects = card.getByTestId("approval-effects");
  await expect(effects).toContainText("内容を消す操作が 1 件あります");
  await expect(effects).toContainText("開いている人の画面にもすぐ出ます");
  // 生のツール名・定型文・JSON は前に出さない（畳んだ中にだけある）。
  await expect(card.getByText("破壊的/権限/高コストな操作のため承認が必要です")).toHaveCount(0);
  const json = card.locator("details");
  await expect(json.locator("pre")).toBeHidden();
  await json.locator("summary").click();
  await expect(json.locator("pre")).toContainText(noteId);

  await card.getByRole("button", { name: "却下" }).click();
  await expect(card).toHaveCount(0, { timeout: 30_000 });
});

test("新しい CSV の承認カードに、ファイル名・保存先・行数と、新しいファイルができることを出す", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const folderName = uniqueName("承認カードの保存先");
  const folderId = await createFolder(page, folderName);
  const csvName = uniqueName("承認カードの表");

  await page.goto("/");
  await ask(
    page,
    `calltool:csv.write ${JSON.stringify({ name: csvName, csv: "key,value\na,1\nb,2\n", parent_id: folderId })}`,
  );
  const card = page.getByTestId("approval-card");
  await expect(card).toBeVisible({ timeout: 30_000 });

  await expect(card.getByTestId("approval-headline")).toHaveText(`「${csvName}」を CSV で作成します`);
  await expect(card.getByTestId("approval-folder")).toHaveText(`保存先: ${folderName}`);
  await expect(card.getByTestId("approval-steps")).toHaveText("見出しの行と 2 行のデータで CSV を作る");
  await expect(card.getByTestId("approval-effects")).toContainText("ドライブに新しいファイルを作ります");

  await card.getByRole("button", { name: "却下" }).click();
  await expect(card).toHaveCount(0, { timeout: 30_000 });
});

test("承認の送信が失敗したら、エラーを出して同じカードから送り直せる", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const folderName = uniqueName("承認の送り直し");
  const folderId = await createFolder(page, folderName);
  const csvName = uniqueName("送り直しの表");

  await page.goto("/");
  await ask(
    page,
    `calltool:csv.write ${JSON.stringify({ name: csvName, csv: "key,value\na,1\n", parent_id: folderId })}`,
  );
  const card = page.getByTestId("approval-card");
  await expect(card).toBeVisible({ timeout: 30_000 });

  // 1 回目だけ、監査の書き込みに失敗して決定ごと取り消されたときと同じ 500 を返す。
  let failed = 0;
  const sent: { input_sha256?: string | null }[] = [];
  await page.route("**/runs/*/approvals", async (route) => {
    sent.push(route.request().postDataJSON());
    if (failed === 0) {
      failed += 1;
      await route.fulfill({ status: 500, body: "internal" });
      return;
    }
    await route.continue();
  });

  const reject = card.getByRole("button", { name: "却下" });
  await reject.click();
  await expect(page.getByRole("alert").filter({ hasText: "承認の送信に失敗しました (500)" })).toBeVisible();
  // 送信中のまま固まらない（承認・却下とも押せる）。
  await expect(reject).toBeEnabled();
  await expect(card.getByRole("button", { name: "承認して続行" })).toBeEnabled();

  // 同じカードから送り直すと通り、カードが閉じる。
  await reject.click();
  await expect(card).toHaveCount(0, { timeout: 30_000 });
  expect(failed).toBe(1);
  // 見せた中身のハッシュを付けて送る（サーバは、いま承認を待つ中身と違えば受け付けない）。
  expect(sent.map((b) => b.input_sha256)).toEqual([sent[0].input_sha256, sent[0].input_sha256]);
  expect(sent[0].input_sha256).toMatch(/^[0-9a-f]{64}$/);
});

test("見せた中身と違う要求への承認は受け付けられず、確かめ直すよう伝える", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const folderId = await createFolder(page, uniqueName("変わった中身"));
  await page.goto("/");
  await ask(
    page,
    `calltool:csv.write ${JSON.stringify({ name: uniqueName("変わった表"), csv: "key,value\na,1\n", parent_id: folderId })}`,
  );
  const card = page.getByTestId("approval-card");
  await expect(card).toBeVisible({ timeout: 30_000 });

  // 古いカードから届いたときと同じく、違う中身のハッシュで 1 回だけ送る。
  let stale = true;
  await page.route("**/runs/*/approvals", async (route) => {
    const body = route.request().postDataJSON();
    if (stale) body.input_sha256 = "0".repeat(64);
    stale = false;
    await route.continue({ postData: JSON.stringify(body) });
  });
  await card.getByRole("button", { name: "承認して続行" }).click();
  await expect(page.getByRole("alert").filter({ hasText: "新しく表示された内容を確かめてください" })).toBeVisible();
  await expect(card).toBeVisible();

  await card.getByRole("button", { name: "却下" }).click();
  await expect(card).toHaveCount(0, { timeout: 30_000 });
});

test("承認要求が片付いた後に届いた古い送信の失敗は、エラーとして出さない", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const folderId = await createFolder(page, uniqueName("遅れた失敗"));

  await page.goto("/");
  await ask(
    page,
    `calltool:csv.write ${JSON.stringify({ name: uniqueName("遅れた失敗の表"), csv: "key,value\na,1\n", parent_id: folderId })}`,
  );
  const card = page.getByTestId("approval-card");
  await expect(card).toBeVisible({ timeout: 30_000 });

  // 決定はサーバに届けて受理させ、画面への応答だけを、カードが閉じた後に 500 で返す
  // （別タブで先に決まった・応答が遅れて届いた、と同じ順序）。
  let releaseResponse: () => void = () => {};
  const cardClosed = new Promise<void>((resolve) => (releaseResponse = resolve));
  let responded = false;
  await page.route("**/runs/*/approvals", async (route) => {
    await route.fetch();
    await cardClosed;
    await route.fulfill({ status: 500, body: "internal" });
    responded = true;
  });

  await card.getByRole("button", { name: "却下" }).click();
  await expect(card).toHaveCount(0, { timeout: 30_000 });
  releaseResponse();
  await expect.poll(() => responded).toBe(true);
  // 片付いた承認要求の失敗は表示しない。
  await page.waitForTimeout(500);
  await expect(page.getByText("承認の送信に失敗しました")).toHaveCount(0);
});
