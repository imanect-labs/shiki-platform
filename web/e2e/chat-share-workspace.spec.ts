import { expect, test, type Locator, type Page } from "@playwright/test";

import { loginAs, loginViaKeycloak, uniqueName } from "./helpers";

/// 会話の共有で、相手の作業フォルダーの権限を決める。
/// - 「編集」で共有しただけなら、相手はフォルダーを見られるが書けない。許すと書け、戻すと書けず、解除で見えなくなる。
/// - 「閲覧」で共有しただけなら見られない。許すと見られる。
/// - 作業フォルダーの状態ごとに、共有する前に説明が出る。

async function headers(page: Page) {
  const csrf = (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
  return { "X-CSRF-Token": csrf };
}

async function post(page: Page, path: string, data: unknown): Promise<{ id: string }> {
  const res = await page.request.post(path, { headers: await headers(page), data });
  expect(res.ok(), await res.text()).toBeTruthy();
  return (await res.json()) as { id: string };
}

/// 自分の既存フォルダーを作業フォルダーに選んだ会話。
async function seed(page: Page) {
  const name = uniqueName("作業資料");
  const folder = await post(page, "/api/folders", { name });
  const thread = await post(page, "/api/threads", {
    title: "共有する会話",
    agent_mode: true,
    workspace: { mode: "existing", folder_id: folder.id },
  });
  return { name, folderId: folder.id, threadId: thread.id };
}

async function openShare(page: Page, threadId: string): Promise<Locator> {
  await page.goto(`/c/${threadId}`);
  if ((page.viewportSize()?.width ?? 0) < 768) {
    // スマホ幅では「共有」は右上の ⋯ の中にある。
    await page.getByTestId("chrome-menu").first().click();
    await page.getByRole("menuitem", { name: "共有" }).click();
  } else {
    await page.getByRole("button", { name: "共有" }).first().click();
  }
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("会話を共有");
  await expect(dialog.getByText("読み込み中…")).toHaveCount(0, { timeout: 10_000 });
  return dialog;
}

async function pickRole(page: Page, dialog: Locator, role: string) {
  const select = dialog.getByLabel("追加する相手の権限");
  if ((await select.textContent()) === role) return;
  await select.click();
  await page.getByRole("option", { name: role, exact: true }).click();
}

async function addBob(dialog: Locator): Promise<Locator> {
  await dialog.getByLabel("共有する相手を検索").fill("bob");
  await dialog
    .locator("li", { hasText: "bob@" })
    .getByRole("button", { name: "共有", exact: true })
    .click();
  const entry = dialog.getByTestId("share-entry").filter({ hasText: "bob@" });
  await expect(entry).toBeVisible({ timeout: 10_000 });
  return entry;
}

async function setAccess(page: Page, entry: Locator, access: string) {
  await entry.getByTestId("share-workspace-access").click();
  await page.getByRole("option", { name: access, exact: true }).click();
  await expect(entry.getByTestId("share-workspace-access")).toHaveText(access);
  await expect(entry.getByTestId("share-workspace-access")).toBeEnabled();
}

/// bob がフォルダーを見られるか・中に作れるか。
async function bobCan(bob: Page, folderId: string) {
  const read = await bob.request.get(`/api/nodes/${folderId}/breadcrumb`);
  const write = await bob.request.post("/api/folders", {
    headers: await headers(bob),
    data: { name: uniqueName("bob"), parent_id: folderId },
  });
  return { read: read.ok(), write: write.ok() };
}

test("編集で共有した相手はフォルダーを見られるだけで、許した間だけ書ける", async ({ page, browser }) => {
  const bobCtx = await browser.newContext();
  const bob = await bobCtx.newPage();
  await loginAs(bob, "bob");
  await loginViaKeycloak(page);
  const { name, folderId, threadId } = await seed(page);

  const dialog = await openShare(page, threadId);
  await pickRole(page, dialog, "編集");
  const notice = dialog.getByTestId("share-workspace-notice");
  await expect(notice).toContainText(
    `相手は、作業フォルダー「${name}」の中のすべてのファイルを見られるようになります。`,
  );
  await expect(notice.getByRole("switch", { name: "作業フォルダーの編集も許可する" })).not.toBeChecked();
  await expect(notice).toContainText("作業フォルダーには書き込めません。");

  const entry = await addBob(dialog);
  await expect(entry.getByTestId("share-workspace-access")).toHaveText("閲覧");
  expect(await bobCan(bob, folderId)).toEqual({ read: true, write: false });

  await setAccess(page, entry, "編集");
  expect(await bobCan(bob, folderId)).toEqual({ read: true, write: true });
  await setAccess(page, entry, "閲覧");
  expect(await bobCan(bob, folderId)).toEqual({ read: true, write: false });

  await entry.getByRole("button", { name: /の共有を解除$/ }).click();
  await expect(dialog.getByText("まだ誰にも共有していません。")).toBeVisible();
  expect(await bobCan(bob, folderId)).toEqual({ read: false, write: false });

  // スイッチは、会話の権限を切り替えて戻しても入ったままにならない。
  await notice.getByRole("switch").click();
  await pickRole(page, dialog, "閲覧");
  await pickRole(page, dialog, "編集");
  await expect(notice.getByRole("switch")).not.toBeChecked();

  // 共有する前にスイッチを入れると、はじめから編集で付く。次の相手のために、スイッチはオフへ戻る。
  await notice.getByRole("switch").click();
  await expect(notice).toContainText("編集・削除できるようになります。");
  const again = await addBob(dialog);
  await expect(again.getByTestId("share-workspace-access")).toHaveText("編集");
  await expect(notice.getByRole("switch")).not.toBeChecked();
  expect(await bobCan(bob, folderId)).toEqual({ read: true, write: true });
  await bobCtx.close();
});

test("閲覧で共有した相手には、許したときだけフォルダーが見える", async ({ page, browser }) => {
  const bobCtx = await browser.newContext();
  const bob = await bobCtx.newPage();
  await loginAs(bob, "bob");
  await loginViaKeycloak(page);
  const { folderId, threadId } = await seed(page);

  const dialog = await openShare(page, threadId);
  await expect(dialog.getByTestId("share-workspace-notice")).toContainText(
    "この共有では、作業フォルダーの権限は付きません。",
  );
  const entry = await addBob(dialog);
  await expect(entry.getByTestId("share-workspace-access")).toHaveText("なし");
  expect(await bobCan(bob, folderId)).toEqual({ read: false, write: false });
  await setAccess(page, entry, "閲覧");
  expect(await bobCan(bob, folderId)).toEqual({ read: true, write: false });

  // 会話の権限を編集に変えても、フォルダーは閲覧のまま（勝手に広がらない）。
  await entry.getByLabel(/の権限$/).first().click();
  await page.getByRole("option", { name: "編集", exact: true }).click();
  await expect(entry.getByTestId("share-workspace-access")).toHaveText("閲覧");
  await expect(entry.getByTestId("share-workspace-access")).toBeEnabled();
  expect(await bobCan(bob, folderId)).toEqual({ read: true, write: false });
  await bobCtx.close();
});

const SCENES = [
  {
    label: "まだ無い",
    workspace: { state: "absent", name: null, shareable: true },
    text: "作業フォルダーはまだありません。AI エージェントが作ると、相手もその中のファイルを見られるようになります。",
  },
  {
    label: "自動で作った",
    workspace: { state: "created", name: null, shareable: true },
    text: "相手は、この会話のために作られた作業フォルダーの中のファイルを見られるようになります。",
  },
  {
    label: "名前を引けない",
    workspace: { state: "chosen", name: null, shareable: true },
    text: "相手は、この会話の作業フォルダーの中のファイルを見られるようになります。",
  },
  {
    label: "フォルダの持ち主でない",
    workspace: { state: "chosen", name: "資料", shareable: false },
    text: "あなたはこの作業フォルダーの持ち主ではないため、会話だけが共有されます。",
  },
];

test("作業フォルダーの状態ごとの説明が共有する前に出て、スマホ幅でもはみ出さない", async ({ page }) => {
  await loginViaKeycloak(page);
  const thread = await post(page, "/api/threads", { title: "説明の会話" });
  await page.setViewportSize({ width: 390, height: 844 });
  for (const scene of SCENES) {
    // 状態の判定はサーバの試験で確かめる。ここでは画面の文だけを見る。
    await page.route("**/api/threads/*/shares", (route) =>
      route.fulfill({ json: { shares: [], workspace: scene.workspace } }),
    );
    const dialog = await openShare(page, thread.id);
    await pickRole(page, dialog, "編集");
    await expect(dialog.getByTestId("share-workspace-notice"), scene.label).toContainText(scene.text);
    // 付けられない権限のスイッチは出さない。
    await expect(dialog.getByTestId("share-workspace-notice").getByRole("switch")).toHaveCount(
      scene.workspace.shareable ? 1 : 0,
    );
    const overflow = await dialog.evaluate((el) => el.scrollWidth - el.clientWidth);
    expect(overflow, "横にはみ出さない").toBeLessThanOrEqual(0);
    await page.unroute("**/api/threads/*/shares");
  }
});
