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
  await page.route("**/runs/*/approvals", async (route) => {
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

test("承認の対象を表示できるまで承認ボタンは押せず、却下はできる", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const folderId = await createFolder(page, uniqueName("対象の表示"));

  let release: () => void = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  await page.goto("/");
  await page.route(`**/api/nodes/${folderId}/**`, async (route) => {
    await held;
    await route.continue();
  });
  await ask(
    page,
    `calltool:csv.write ${JSON.stringify({ name: uniqueName("対象の表"), csv: "k,v\na,1\n", parent_id: folderId })}`,
  );
  const card = page.getByTestId("approval-card");
  await expect(card).toBeVisible({ timeout: 30_000 });
  await expect(card.getByText("ファイルの場所を確かめています…")).toBeVisible();
  await expect(card.getByRole("button", { name: "承認して続行" })).toBeDisabled();
  await expect(card.getByRole("button", { name: "却下" })).toBeEnabled();
  release();
  await expect(card.getByRole("button", { name: "承認して続行" })).toBeEnabled();

  await card.getByRole("button", { name: "却下" }).click();
  await expect(card).toHaveCount(0, { timeout: 30_000 });
});

test("承認要求が別の要求に替わったら、カードを作り直し、決定は表示中の要求の ID で送る", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const names = [uniqueName("移動先その1"), uniqueName("移動先その2")];
  const folders = [await createFolder(page, names[0]), await createFolder(page, names[1])];
  const ids = ["11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222"];

  // 1 本目の接続で 1 つ目の要求を、つなぎ直した 2 本目で 2 つ目の要求を届ける。
  let next: () => void = () => {};
  const second = new Promise<void>((resolve) => (next = resolve));
  let connects = 0;
  await page.goto("/");
  await page.route("**/api/threads/*/stream*", async (route) => {
    const n = connects++;
    if (n === 1) await second;
    if (n > 1) return; // 以後のつなぎ直しには答えない（要求を待ったままにする）。
    const event = {
      type: "approval_requested",
      approval_id: ids[n],
      tool_call_id: "tc",
      name: "drive.move",
      input: { node_id: folders[n], new_name: `改名${n + 1}` },
      reason: "",
    };
    await route.fulfill({
      headers: { "content-type": "text/event-stream" },
      body: `retry: 100\nid: ${n + 1}\ndata: ${JSON.stringify(event)}\n\n`,
    });
  });
  const sent: { approval_id: string }[] = [];
  await page.route("**/runs/*/approvals", async (route) => {
    sent.push(route.request().postDataJSON());
    await route.fulfill({ status: 204 });
  });
  await ask(page, "long:1");

  const card = page.getByTestId("approval-card");
  const approve = card.getByRole("button", { name: "承認して続行" });
  await expect(card).toContainText(names[0], { timeout: 30_000 });
  await expect(approve).toBeEnabled();

  // 2 つ目の対象の名前の取得を止めている間は、1 つ目の対象を出さず、承認もさせない。
  let release: () => void = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  await page.route(`**/${folders[1]}/**`, async (route) => {
    await held;
    await route.continue();
  });
  next();
  await expect(card.getByText("移動の内容を確認しています…")).toBeVisible({ timeout: 30_000 });
  await expect(card).not.toContainText(names[0]);
  await expect(approve).toBeDisabled();
  release();
  await expect(card).toContainText(names[1]);
  await approve.click();
  await expect.poll(() => sent.map((b) => b.approval_id)).toEqual([ids[1]]);
});

test("承認の対象を読めなかったら承認できず、確かめ直すと承認できる", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const folderName = uniqueName("読み直す保存先");
  const folderId = await createFolder(page, folderName);
  const reads = [
    { name: "csv.write", input: { name: uniqueName("読み直す表"), csv: "k,v\na,1\n", parent_id: folderId } },
    { name: "drive.move", input: { node_id: folderId, new_name: uniqueName("改名") } },
  ];
  for (const { name, input } of reads) {
    await page.goto("/");
    await page.route(`**/api/nodes/${folderId}/**`, (route) => route.fulfill({ status: 500, body: "boom" }));
    await ask(page, `calltool:${name} ${JSON.stringify(input)}`);
    const card = page.getByTestId("approval-card");
    await expect(card.getByTestId("approval-target-unread")).toBeVisible({ timeout: 30_000 });
    const approve = card.getByRole("button", { name: "承認して続行" });
    await expect(approve).toBeDisabled();
    await expect(card.getByRole("button", { name: "却下" })).toBeEnabled();

    await page.unrouteAll({ behavior: "ignoreErrors" });
    await card.getByRole("button", { name: "もう一度確かめる" }).click();
    await expect(card).toContainText(folderName);
    await expect(card.getByTestId("approval-target-unread")).toHaveCount(0);
    await expect(approve).toBeEnabled();
    await card.getByRole("button", { name: "却下" }).click();
    await expect(card).toHaveCount(0, { timeout: 30_000 });
  }
});

test("同じステップの決定は、呼び出しの順に 1 件ずつ対応付ける", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  await page.goto("/");
  const input = (name: string) => ({ name, csv: "k\n1\n" });
  const call = (name: string) => ({ type: "tool_call", id: "tc", name: "csv.write", input: input(name), step: 0 });
  // 承認の要らない呼び出しが同じステップの先頭に混じっても、決定はずれない。
  const read = { type: "tool_call", id: "tc", name: "doc_search", input: { query: "規程" }, step: 0 };
  const decided = (id: string, name: string, approved: boolean) => [
    { type: "approval_requested", approval_id: id, tool_call_id: "tc", name: "csv.write", input: input(name), reason: "" },
    { type: "approval_resolved", approval_id: id, tool_call_id: "tc", approved },
  ];
  const result = (ok: boolean, content: string) => ({ type: "tool_result", tool_call_id: "tc", ok, content });
  const events = [
    read,
    call("一つ目"),
    call("二つ目"),
    ...decided("11111111-1111-4111-8111-111111111111", "一つ目", true),
    ...decided("22222222-2222-4222-8222-222222222222", "二つ目", false),
    result(true, "1 件"),
    result(true, "作成しました"),
    result(false, "未実行"),
  ];
  let connects = 0;
  await page.route("**/api/threads/*/stream*", async (route) => {
    if (connects++ > 0) return; // つなぎ直しには答えない（生成中のままにする）。
    await route.fulfill({
      headers: { "content-type": "text/event-stream" },
      body: events.map((e, i) => `id: ${i + 1}\ndata: ${JSON.stringify(e)}\n\n`).join(""),
    });
  });
  await ask(page, "long:1");
  const activity = page.getByTestId("tool-activity");
  await activity.getByRole("button").first().click({ timeout: 30_000 });
  const rows = activity.getByTestId("tool-activity-expanded");
  await expect(rows).toContainText("「二つ目」を CSV で作成する操作を却下しました");
  await expect(rows).toContainText("「一つ目」を CSV で作成しました");
});
