import { expect, test, type Locator, type Page, type Route } from "@playwright/test";

import { cleanupQueue, createFolderApi, loginViaKeycloak, trashFolderApi, uniqueName } from "./helpers";

/// ドライブの一覧が共有の状態を出し分ける: 自分に共有があれば「共有」、上のフォルダの共有を受け継いでいれば
/// 「フォルダで共有」、どちらも無ければ「プライベート」、状態が分からなければ空欄。
///
/// ドライブのトップに作業用のフォルダーを 1 つ作り、その中で確かめる（トップにほかのものがたまって、名前の順の
/// 最初の 50 件に入らなくても左右されない）。`E2E_SHOTS_DIR` があれば、PC（1440px）とスマホ（390px）の画面を撮る。

const SHOTS = process.env.E2E_SHOTS_DIR;
const PC = { width: 1440, height: 900 };
const PHONE = { width: 390, height: 844 };
/// 更新日時・サイズの列は出るが、共有の列は出ない幅。
const MIDDLE = { width: 1024, height: 768 };
const cleanup = cleanupQueue();
test.afterEach(() => cleanup.run());

async function shot(page: Page, name: string): Promise<void> {
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/drive-share-state-${name}.png` });
}

/// 名前の行（カード表示ではカード）。
const nodeOf = (page: Page, name: string) =>
  page.locator("[data-node-id]").filter({ has: page.getByText(name, { exact: true }) });
/// 一覧の「共有」列（カード表示では共有の状態の行）。
const shareStateOf = (page: Page, name: string) => nodeOf(page, name).getByTestId("node-share-state");

async function openShare(page: Page, name: string) {
  await page.getByRole("button", { name: `「${name}」の操作` }).click();
  await page.getByRole("menuitem", { name: "共有", exact: true }).click();
  const dialog = page.getByRole("dialog").filter({ hasText: `「${name}」を共有` });
  await expect(dialog).toBeVisible();
  return dialog;
}

/// 閉じるボタンで閉じる（Esc は、直前の操作のトーストが出ている間はトーストを閉じるのに使われる）。
async function closeShare(dialog: Locator): Promise<void> {
  await dialog.getByRole("button", { name: "閉じる", exact: true }).click();
  await expect(dialog).toBeHidden();
}

/// 共有ダイアログから bob に閲覧で共有して閉じる。
async function shareWithBob(page: Page, name: string): Promise<void> {
  const dialog = await openShare(page, name);
  await dialog.getByPlaceholder("名前や部署で検索").fill("bob");
  await dialog
    .locator("li", { hasText: "bob@a-corp.example.com" })
    .getByRole("button", { name: "共有", exact: true })
    .click();
  await expect(dialog.getByTestId("share-entry")).toHaveCount(1, { timeout: 10_000 });
  await closeShare(dialog);
}

/// 共有ダイアログから、ただ 1 人の共有を解除して閉じる。
async function unshare(page: Page, name: string): Promise<void> {
  const dialog = await openShare(page, name);
  const entry = dialog.getByTestId("share-entry");
  await expect(entry).toHaveCount(1, { timeout: 10_000 });
  await entry.getByRole("button", { name: /の共有を解除$/ }).click();
  await expect(entry).toHaveCount(0, { timeout: 10_000 });
  await closeShare(dialog);
}

async function upload(page: Page, name: string): Promise<void> {
  await page.locator('input[type="file"][multiple]').setInputFiles({
    name,
    mimeType: "text/plain",
    buffer: Buffer.from("share state e2e\n"),
  });
  await expect(nodeOf(page, name)).toBeVisible({ timeout: 20_000 });
}

/// 作業用のフォルダーに、フォルダとファイルを 1 つずつ置いて開く。
async function openWork(page: Page) {
  await page.setViewportSize(PC);
  await loginViaKeycloak(page);
  const work = await createFolderApi(page, uniqueName("e2e-share-state"));
  cleanup.add(() => trashFolderApi(page, work));
  const folder = uniqueName("フォルダ");
  const folderId = await createFolderApi(page, folder, work);
  const file = `${uniqueName("メモ")}.txt`;
  await page.goto(`/drive?folder=${work}`);
  await upload(page, file);
  return { work, folder, folderId, file };
}

test("ドライブの一覧: 共有すると「共有」、解除すると「プライベート」に戻る（フォルダ・ファイル）", async ({ page }) => {
  test.setTimeout(120_000);
  const { folder, file } = await openWork(page);
  await expect(shareStateOf(page, folder)).toHaveText("プライベート");
  await expect(shareStateOf(page, file)).toHaveText("プライベート");
  await shot(page, "private-pc");

  // 共有して閉じると、画面を読み直さなくても変わる。
  await shareWithBob(page, folder);
  await expect(shareStateOf(page, folder)).toHaveText("共有");
  // 隣のファイルは変わらない。
  await expect(shareStateOf(page, file)).toHaveText("プライベート");
  await shareWithBob(page, file);
  await expect(shareStateOf(page, file)).toHaveText("共有");
  await shot(page, "shared-pc");

  await unshare(page, folder);
  await expect(shareStateOf(page, folder)).toHaveText("プライベート");
  await expect(shareStateOf(page, file)).toHaveText("共有");
  await unshare(page, file);
  await expect(shareStateOf(page, file)).toHaveText("プライベート");
});

test("ドライブの一覧: 共有リンクを発行すると「共有」、失効すると「プライベート」に戻る", async ({ page }) => {
  test.setTimeout(120_000);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  const { file } = await openWork(page);

  let dialog = await openShare(page, file);
  await dialog.getByTestId("share-tab-links").click();
  await dialog.getByTestId("link-audience-organization").click();
  await dialog.getByTestId("link-create").click();
  await expect(dialog.getByTestId("link-item")).toHaveCount(1, { timeout: 10_000 });
  await closeShare(dialog);
  await expect(shareStateOf(page, file)).toHaveText("共有");

  dialog = await openShare(page, file);
  await dialog.getByTestId("share-tab-links").click();
  await dialog.getByTestId("link-revoke").click();
  await page.getByRole("dialog").last().getByRole("button", { name: "解除する" }).click();
  // 確認のダイアログが閉じる（失効が終わる）と、共有ダイアログがまた操作できるようになる。
  await expect(dialog).toBeVisible();
  await expect(dialog.getByTestId("link-item")).toHaveCount(0, { timeout: 10_000 });
  await closeShare(dialog);
  await expect(shareStateOf(page, file)).toHaveText("プライベート");
});

test("ドライブの一覧: 共有したフォルダの中は「フォルダで共有」（列・カード・スマホの行）", async ({ page }) => {
  test.setTimeout(120_000);
  const { work, folder, folderId, file } = await openWork(page);
  await shareWithBob(page, folder);
  await expect(shareStateOf(page, folder)).toHaveText("共有");

  await page.goto(`/drive?folder=${folderId}`);
  const inner = `${uniqueName("中のメモ")}.txt`;
  await upload(page, inner);
  const sub = uniqueName("中のフォルダ");
  await createFolderApi(page, sub, folderId);
  await page.reload();
  const label = shareStateOf(page, inner);
  await expect(label).toHaveText("フォルダで共有");
  await expect(shareStateOf(page, sub)).toHaveText("フォルダで共有");
  // 列の幅で切れない。
  expect(await label.locator("span").evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  await shot(page, "inherited-pc");

  // 共有の列が出ない中くらいの幅では、名前の下に共有の状態だけを出す。
  await page.setViewportSize(MIDDLE);
  const meta = nodeOf(page, inner).getByTestId("node-meta");
  await expect(label).toBeHidden();
  await expect(page.getByRole("button", { name: "サイズ" })).toBeVisible();
  await expect(meta).toBeVisible();
  expect(await meta.evaluate((el) => (el as HTMLElement).innerText.trim())).toBe("フォルダで共有");
  await shot(page, "inherited-1024");

  // スマホの幅では、名前の下のメタ情報に出る。
  await page.setViewportSize(PHONE);
  await expect(meta).toHaveText(/・フォルダで共有$/);
  // 幅が足りないときも、共有の状態は切れない（種類・更新日・サイズの側を省略する）。
  expect(await meta.locator("span").last().evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  expect(await meta.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  await shot(page, "inherited-390");
  await page.goto(`/drive?folder=${work}`);
  await expect(nodeOf(page, folder).getByTestId("node-meta")).toHaveText(/・共有$/);
  await expect(nodeOf(page, file).getByTestId("node-meta")).toHaveText(/・プライベート$/);
  await shot(page, "list-390");

  // カード表示。
  await page.evaluate(() => window.localStorage.setItem("drive:view", "grid"));
  await page.reload();
  await expect(shareStateOf(page, folder)).toHaveText("共有");
  await expect(shareStateOf(page, file)).toHaveText("プライベート");
  await shot(page, "grid-390");
  await page.setViewportSize(PC);
  await shot(page, "grid-pc");
  await page.goto(`/drive?folder=${folderId}`);
  await expect(shareStateOf(page, inner)).toHaveText("フォルダで共有");
});

test("ドライブの一覧: 共有の状態が分からないとき（名前の検索の結果）は「プライベート」と断定しない", async ({ page }) => {
  const { file } = await openWork(page);
  await expect(shareStateOf(page, file)).toHaveText("プライベート");
  await page.goto(`/drive?q=${encodeURIComponent(file)}`);
  await expect(nodeOf(page, file)).toBeVisible({ timeout: 15_000 });
  await expect(shareStateOf(page, file)).toHaveText("");
  await expect(nodeOf(page, file)).not.toContainText("プライベート");
});

test("ドライブの一覧: 共有を変えた後の状態を取り直せないときは空欄にする（変える前の状態を出し続けない）", async ({ page }) => {
  const { file } = await openWork(page);
  await expect(shareStateOf(page, file)).toHaveText("プライベート");
  const fail = (route: Route) => route.fulfill({ status: 500, contentType: "application/json", body: "{}" });
  await page.route(/\/api\/nodes\?/, fail);
  await shareWithBob(page, file);
  await expect(shareStateOf(page, file)).toHaveText("");
  // 一覧の行は残る。
  await expect(nodeOf(page, file)).toBeVisible();
  await page.unroute(/\/api\/nodes\?/, fail);
  await page.reload();
  await expect(shareStateOf(page, file)).toHaveText("共有");
});

/// 一覧の続きの読み込みが終わらないうちに、2 ページ目の行の共有・名前を変える。
test("ドライブの一覧: 続きの読み込み中に共有を変えても、行と表示位置を保ったまま状態が変わる", async ({ page }) => {
  test.setTimeout(180_000);
  await page.setViewportSize(PC);
  await loginViaKeycloak(page);
  const work = await createFolderApi(page, uniqueName("e2e-share-paging"));
  cleanup.add(() => trashFolderApi(page, work));
  // 3 ページ（1 ページ 50 件）になる数を置く。
  const names = Array.from({ length: 110 }, (_, i) => `a-${String(i + 1).padStart(3, "0")}`);
  for (let i = 0; i < names.length; i += 10) {
    await Promise.all(names.slice(i, i + 10).map((n) => createFolderApi(page, n, work)));
  }

  // 一覧の頼みを残し、3 ページ目（位置の付いた頼みで、初めて見る 2 つ目の位置）の応答だけを止めておく。
  const asked: string[] = [];
  let release = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  const cursors: string[] = [];
  const hold = async (route: Route) => {
    const cursor = new URL(route.request().url()).searchParams.get("cursor") ?? "";
    asked.push(cursor);
    if (cursor && !cursors.includes(cursor)) cursors.push(cursor);
    if (cursor && cursors.indexOf(cursor) === 1) await held;
    await route.continue().catch(() => undefined); // 画面が止めた頼みは続けられない。
  };
  await page.route(/\/api\/nodes\?/, hold);
  cleanup.add(async () => release());

  await page.goto(`/drive?folder=${work}`);
  await nodeOf(page, "a-050").scrollIntoViewIfNeeded();
  await nodeOf(page, "a-100").scrollIntoViewIfNeeded();
  await expect.poll(() => cursors.length).toBe(2);

  const target = "a-075";
  await nodeOf(page, target).scrollIntoViewIfNeeded();
  const before = asked.length;
  await shareWithBob(page, target);
  await expect(shareStateOf(page, target)).toHaveText("共有");
  await expect(nodeOf(page, target)).toBeInViewport();
  await expect(shareStateOf(page, "a-074")).toHaveText("プライベート");
  // 先頭から読み直さず、その行のページだけを取り直す。
  expect(asked.slice(before)).toEqual([cursors[0]]);

  // 名前の変更（一覧を読み直す）も、止まっている続きの読み込みに引きずられず、変えた行へ戻る。
  const renamed = "a-075-改名";
  await page.getByRole("button", { name: `「${target}」の操作` }).click();
  await page.getByRole("menuitem", { name: "名前を変更" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox").fill(renamed);
  await dialog.getByRole("button", { name: "変更" }).click();
  await expect(nodeOf(page, renamed)).toBeInViewport({ timeout: 15_000 });
  await expect(shareStateOf(page, renamed)).toHaveText("共有");

  // 続きは、止めていた応答を返すと最後まで読める。
  release();
  await nodeOf(page, "a-100").scrollIntoViewIfNeeded();
  await expect(nodeOf(page, "a-110")).toBeVisible({ timeout: 15_000 });
  await expect(nodeOf(page, "a-110")).toHaveCount(1);
});

/// 一覧の頼み（`GET /nodes`）だけを数える。
function countListRequests(page: Page): { count: () => number } {
  let n = 0;
  page.on("request", (r) => {
    if (r.method() === "GET" && new URL(r.url()).pathname === "/api/nodes") n += 1;
  });
  return { count: () => n };
}

/// 外から解ける約束。
function gate(): { opened: Promise<void>; open: () => void } {
  let open = () => {};
  const opened = new Promise<void>((resolve) => (open = resolve));
  return { opened, open };
}

for (const how of ["並べ替え", "名前の検索の解除", "共有したフォルダを開く"] as const) {
  test(`ドライブの一覧: 共有の応答を待つ間に一覧を読み直しても（${how}）、変える前の状態が残らない`, async ({ page }) => {
    test.setTimeout(120_000);
    const { work, folder, folderId, file } = await openWork(page);
    // 共有する対象と、共有の状態を見る行（フォルダを開くときは、その中のもの）。
    const opens = how === "共有したフォルダを開く";
    const target = opens ? folder : file;
    const inner = uniqueName("中のフォルダ");
    if (opens) await createFolderApi(page, inner, folderId);
    if (how === "名前の検索の解除") {
      await page.goto(`/drive?folder=${work}&q=${encodeURIComponent(file)}`);
      await expect(nodeOf(page, file)).toBeVisible({ timeout: 15_000 });
    }

    // 共有の要求を、サーバーに届く前で止める。
    const share = gate();
    const list = gate();
    cleanup.add(async () => {
      share.open();
      list.open();
    });
    await page.route(/\/api\/nodes\/[^/]+\/shares$/, async (route) => {
      if (route.request().method() !== "PUT") return route.fallback();
      await share.opened;
      await route.continue();
    });
    const dialog = await openShare(page, target);
    await dialog.getByPlaceholder("名前や部署で検索").fill("bob");
    const asked = page.waitForRequest((r) => r.method() === "PUT" && r.url().endsWith("/shares"));
    await dialog
      .locator("li", { hasText: "bob@a-corp.example.com" })
      .getByRole("button", { name: "共有", exact: true })
      .click();
    await asked;
    await closeShare(dialog);

    // 読み直しの 1 回目は、共有する前の状態を読ませたうえで、応答を止める。
    let stale: string | null = null;
    await page.route(/\/api\/nodes\?.*parent_id=/, async (route) => {
      if (stale !== null) return route.fallback();
      stale = "";
      const res = await route.fetch();
      stale = await res.text();
      await list.opened;
      await route.fulfill({ response: res, body: stale });
    });
    if (how === "並べ替え") await page.getByRole("button", { name: "サイズ" }).click();
    else if (opens) await nodeOf(page, folder).locator("[data-node-primary]").click();
    else await page.getByLabel("ドライブを検索").fill("");
    await expect.poll(() => stale ?? "").toContain('"share_state":"none"');

    // 共有が済んでから、古い一覧を届ける。
    const shared = page.waitForResponse((r) => r.request().method() === "PUT" && r.url().endsWith("/shares"));
    share.open();
    expect((await shared).status()).toBe(204);
    await expect(page.getByText(/と共有しました$/).first()).toBeVisible();
    list.open();
    if (opens) await expect(shareStateOf(page, inner)).toHaveText("フォルダで共有");
    else await expect(shareStateOf(page, file)).toHaveText("共有");
  });
}

test("ドライブの一覧: 権限を変える操作 1 回で、状態の取り直しは 1 回（途中で失敗したときも）", async ({ page }) => {
  test.setTimeout(120_000);
  const { file } = await openWork(page);
  await shareWithBob(page, file);
  await expect(shareStateOf(page, file)).toHaveText("共有");
  const lists = countListRequests(page);
  const dialog = await openShare(page, file);
  const role = dialog.getByTestId("share-entry").getByRole("combobox");
  const change = async (to: string) => {
    await role.click();
    await page.getByRole("option", { name: to, exact: true }).click();
  };

  for (const [i, to] of ["編集", "閲覧"].entries()) {
    await change(to);
    await expect(role).toHaveText(new RegExp(to), { timeout: 10_000 });
    await expect(role).toBeEnabled();
    await expect.poll(() => lists.count()).toBe(i + 1);
  }

  // 編集への引き上げの後半（閲覧の解除）だけが失敗しても、1 回だけ取り直して、残った共有を映す。
  await page.route(/\/api\/nodes\/[^/]+\/shares/, (route) =>
    route.request().method() === "DELETE"
      ? route.fulfill({ status: 500, contentType: "application/json", body: "{}" })
      : route.fallback(),
  );
  await change("編集");
  await expect(page.getByText("権限を変更できませんでした", { exact: true }).first()).toBeVisible();
  await expect.poll(() => lists.count()).toBe(3);
  await page.waitForTimeout(1_000);
  expect(lists.count(), "取り直しが遅れて増えない").toBe(3);
  await closeShare(dialog);
  await expect(shareStateOf(page, file)).toHaveText("共有");
});

test("ドライブの一覧: 共有の応答だけが失われても、サーバーで通った共有が一覧に出る", async ({ page }) => {
  const { file } = await openWork(page);
  await page.route(/\/api\/nodes\/[^/]+\/shares$/, async (route) => {
    if (route.request().method() !== "PUT") return route.fallback();
    await route.fetch();
    await route.fulfill({ status: 504, contentType: "application/json", body: "{}" });
  });
  const dialog = await openShare(page, file);
  await dialog.getByPlaceholder("名前や部署で検索").fill("bob");
  await dialog
    .locator("li", { hasText: "bob@a-corp.example.com" })
    .getByRole("button", { name: "共有", exact: true })
    .click();
  await closeShare(dialog);
  await expect(shareStateOf(page, file)).toHaveText("共有", { timeout: 10_000 });
});

test("ドライブの一覧: 権限の変更が途中で失敗したら、共有相手の読み直しを待たずに状態を取り直す", async ({ page }) => {
  test.setTimeout(120_000);
  const { file } = await openWork(page);
  await shareWithBob(page, file);
  const dialog = await openShare(page, file);
  const role = dialog.getByTestId("share-entry").getByRole("combobox");
  await role.click();
  await page.getByRole("option", { name: "編集", exact: true }).click();
  await expect(role).toHaveText(/編集/, { timeout: 10_000 });
  await expect(role).toBeEnabled();
  await expect(shareStateOf(page, file)).toHaveText("共有");

  // 閲覧への引き下げは、編集の解除が通り、閲覧の付与が失敗する。その後の共有相手の読み直しは止めておく。
  const people = gate();
  cleanup.add(async () => people.open());
  await page.route(/\/api\/nodes\/[^/]+\/shares$/, async (route) => {
    const method = route.request().method();
    if (method === "PUT") return route.fulfill({ status: 500, contentType: "application/json", body: "{}" });
    if (method === "GET") await people.opened;
    await route.fallback().catch(() => undefined);
  });
  await role.click();
  await page.getByRole("option", { name: "閲覧", exact: true }).click();
  await expect(page.getByText("権限を変更できませんでした", { exact: true }).first()).toBeVisible();
  await closeShare(dialog);
  await expect(shareStateOf(page, file)).toHaveText("プライベート");
});

test("ドライブの一覧: ファイルの共有が終わっても、移った先の無関係なフォルダの一覧は読み直さない", async ({ page }) => {
  test.setTimeout(120_000);
  const { folder, folderId, file } = await openWork(page);
  const inner = uniqueName("中のフォルダ");
  await createFolderApi(page, inner, folderId);

  const share = gate();
  const crumbs = gate();
  cleanup.add(async () => {
    share.open();
    crumbs.open();
  });
  await page.route(/\/api\/nodes\/[^/]+\/shares$/, async (route) => {
    if (route.request().method() === "PUT") await share.opened;
    await route.continue();
  });
  // 移った先のパンくずは届かないままにする（中かどうかを、パンくずからは見分けられない）。
  await page.route(/\/api\/nodes\/[^/]+\/breadcrumb$/, async (route) => {
    await crumbs.opened;
    await route.continue().catch(() => undefined);
  });
  const dialog = await openShare(page, file);
  await dialog.getByPlaceholder("名前や部署で検索").fill("bob");
  const asked = page.waitForRequest((r) => r.method() === "PUT" && r.url().endsWith("/shares"));
  await dialog
    .locator("li", { hasText: "bob@a-corp.example.com" })
    .getByRole("button", { name: "共有", exact: true })
    .click();
  await asked;
  await closeShare(dialog);
  await nodeOf(page, folder).locator("[data-node-primary]").click();
  await expect(shareStateOf(page, inner)).toHaveText("プライベート");

  const lists = countListRequests(page);
  share.open();
  await expect(page.getByText(/と共有しました$/).first()).toBeVisible();
  await page.waitForTimeout(1_000);
  expect(lists.count(), "無関係な一覧を読み直さない").toBe(0);
  await expect(nodeOf(page, inner)).toBeVisible();
});
