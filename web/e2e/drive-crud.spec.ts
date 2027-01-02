import { expect, test, type Locator } from "@playwright/test";

import { createDocument, createSheet } from "../src/lib/documents-api";
import { createNote } from "../src/lib/notes-api";
import { createSlide } from "../src/lib/slides-api";
import { uploadFile } from "../src/lib/storage";
import { saveNewCsv } from "../src/lib/tabular-api";
import { clearUserStorage } from "../src/lib/user-storage";
import { cleanupAll, createFolderApi, loginViaKeycloak, trashFileApi, trashFolderApi, uniqueName } from "./helpers";

/// Drive の CRUD（フォルダ作成→アップロード→リネーム→移動→削除→ゴミ箱復元）を
/// UI から一気通貫で検証する（issue #20 受け入れ条件: CRUD が UI から完結）。
///
/// ドライブのトップに作業用のフォルダーを 1 つ作り、その中で操作する。トップに別のファイルやフォルダーがたまって
/// いても（名前の順の最初の 50 件に入らなくても）左右されない。作業用のフォルダーは最後にゴミ箱へ移す（BUG-125）。

/// 移動先の一覧で、名前のフォルダーへ入る（一覧に無ければ「もっと読み込む」で続きを読む）。
async function openInMoveDialog(dialog: Locator, name: string): Promise<void> {
  const folder = dialog.getByRole("button", { name, exact: true });
  const more = dialog.getByRole("button", { name: "もっと読み込む" });
  await expect(folder.or(more).first()).toBeVisible({ timeout: 15_000 });
  for (let i = 0; i < 50 && !(await folder.isVisible()); i += 1) {
    await more.click();
    await expect(folder.or(more).first()).toBeVisible({ timeout: 15_000 });
  }
  await folder.click();
}

test("ドライブの CRUD がUIから完結する", async ({ page }) => {
  test.setTimeout(120_000);
  await loginViaKeycloak(page);
  const workName = uniqueName("e2e-drive-crud");
  const work = await createFolderApi(page, workName);
  try {
    await page.goto(`/drive?folder=${work}`);

    const folder = uniqueName("フォルダ");
    const fileName = `${uniqueName("メモ")}.txt`;
    const renamed = `${uniqueName("改名")}.txt`;

    // --- フォルダ作成 ---
    await page.getByRole("button", { name: "新規フォルダ" }).click();
    const newFolderDialog = page.getByRole("dialog");
    await newFolderDialog.getByRole("textbox").fill(folder);
    await newFolderDialog.getByRole("button", { name: "作成" }).click();
    await expect(page.getByText(folder, { exact: true })).toBeVisible();

    // --- アップロード（作業用のフォルダーの直下） ---
    await page.locator('input[type="file"][multiple]').setInputFiles({
      name: fileName,
      mimeType: "text/plain",
      buffer: Buffer.from("hello shiki drive e2e\n"),
    });
    await expect(page.getByText(fileName, { exact: true })).toBeVisible({ timeout: 20_000 });

    // --- リネーム ---
    await page.getByRole("button", { name: `「${fileName}」の操作` }).click();
    await page.getByRole("menuitem", { name: "名前を変更" }).click();
    const renameDialog = page.getByRole("dialog");
    await renameDialog.getByRole("textbox").fill(renamed);
    await renameDialog.getByRole("button", { name: "変更" }).click();
    await expect(page.getByText(renamed, { exact: true })).toBeVisible();

    // --- 移動（作成したフォルダへ） ---
    await page.getByRole("button", { name: `「${renamed}」の操作` }).click();
    await page.getByRole("menuitem", { name: "移動", exact: true }).click();
    const moveDialog = page.getByRole("dialog");
    // 移動先は、ファイルがいまある作業用のフォルダーから選ぶ（GAP-48）。作成したフォルダへ入り、「ここへ移動」で確定する。
    await expect(moveDialog.getByRole("navigation", { name: "移動先の階層" })).toContainText(workName);
    await openInMoveDialog(moveDialog, folder);
    await moveDialog.getByRole("button", { name: "ここへ移動" }).click();
    await expect(moveDialog).toBeHidden();
    // 作業用のフォルダーの直下からは消える。
    await expect(page.getByText(renamed, { exact: true })).toHaveCount(0);

    // フォルダを開くと中に移動済みのファイルがある。
    await page.getByText(folder, { exact: true }).click();
    await expect(page.getByText(renamed, { exact: true })).toBeVisible();

    // --- フォルダ削除（パンくずで作業用のフォルダーへ戻ってから） ---
    await page.getByRole("navigation", { name: "パンくず" }).getByRole("button", { name: workName }).click();
    await page.getByRole("button", { name: `「${folder}」の操作` }).click();
    await page.getByRole("menuitem", { name: "ゴミ箱へ移動" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "ゴミ箱へ移動" }).click();
    await expect(page.getByText(folder, { exact: true })).toHaveCount(0);

    // --- ゴミ箱から復元（ゴミ箱にほかのものがあっても、このフォルダーの行の「復元」を押す） ---
    await page.goto("/drive/trash");
    await expect(page.getByText(folder, { exact: true })).toBeVisible();
    await page.getByRole("button", { name: `「${folder}」を復元` }).click();
    await expect(page.getByText(folder, { exact: true })).toHaveCount(0);

    // 作業用のフォルダーに戻ると復元されている。
    await page.goto(`/drive?folder=${work}`);
    await expect(page.getByText(folder, { exact: true })).toBeVisible();
  } finally {
    await cleanupAll(() => trashFolderApi(page, work));
  }
});

/// 作ったフォルダー・アップロードしたファイル・名前を変えたファイルは、一覧の最初のページ（名前の順に 50 件）の外でも、
/// 作った直後に見える（続きを読み込み、その行へ移る・BUG-125）。以前は、スクロールして続きを読むまで現れなかった。
test("ドライブ: 作ったものは一覧の最初のページの外でも、作った直後に見える（BUG-125）", async ({ page }) => {
  test.setTimeout(180_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await loginViaKeycloak(page);
  const work = await createFolderApi(page, uniqueName("e2e-drive-reveal"));
  try {
    // 名前の順で先に並ぶフォルダーを、最初のページ（50 件）より多く置く。
    for (let i = 1; i <= 55; i += 1) await createFolderApi(page, `a-${String(i).padStart(3, "0")}`, work);
    await page.goto(`/drive?folder=${work}`);
    await expect(page.getByText("a-001", { exact: true })).toBeVisible({ timeout: 15_000 });

    // 名前の順で最後に並ぶフォルダーを作る → 続きを読み込んで、その行が見える（画面の中にある）。
    const folder = uniqueName("z-フォルダ");
    await page.getByRole("button", { name: "新規フォルダ" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("textbox").fill(folder);
    await dialog.getByRole("button", { name: "作成" }).click();
    const folderRow = page.getByText(folder, { exact: true });
    await expect(folderRow).toBeInViewport({ timeout: 15_000 });

    // アップロードしたファイルも、名前の順で最後なら同じように見える。
    await page.evaluate(() => window.scrollTo(0, 0));
    const file = `${uniqueName("zz-メモ")}.txt`;
    await page.locator('input[type="file"][multiple]').setInputFiles({
      name: file,
      mimeType: "text/plain",
      buffer: Buffer.from("reveal\n"),
    });
    await expect(page.getByText(file, { exact: true })).toBeInViewport({ timeout: 20_000 });

    // 名前を変えて最初のページの外へ移っても、変えた直後に見える。
    await page.goto(`/drive?folder=${work}`);
    await expect(page.getByText("a-001", { exact: true })).toBeVisible({ timeout: 15_000 });
    await page.getByRole("button", { name: "「a-001」の操作" }).click();
    await page.getByRole("menuitem", { name: "名前を変更" }).click();
    const renamed = uniqueName("zzz-改名");
    const renameDialog = page.getByRole("dialog");
    await renameDialog.getByRole("textbox").fill(renamed);
    await renameDialog.getByRole("button", { name: "変更" }).click();
    await expect(page.getByText(renamed, { exact: true })).toBeInViewport({ timeout: 15_000 });
    if (process.env.E2E_SHOTS_DIR) await page.screenshot({ path: `${process.env.E2E_SHOTS_DIR}/bug125-drive-reveal-pc.png` });

    // 名前の検索中に、検索に合わない名前で作ったものは一覧に来ないので、続きを読み込んで探さない（読み直すだけ）。
    await page.goto(`/drive?folder=${work}&q=a-0`);
    await expect(page.getByText("a-002", { exact: true })).toBeVisible({ timeout: 15_000 });
    const pagesAfter: string[] = [];
    const watch = (req: { url: () => string }) => {
      const url = new URL(req.url());
      if (url.pathname === "/api/nodes" && url.searchParams.has("cursor")) pagesAfter.push(url.search);
    };
    await page.getByRole("button", { name: "新規フォルダ" }).click();
    const searchDialog = page.getByRole("dialog");
    await searchDialog.getByRole("textbox").fill(uniqueName("y-検索に合わない"));
    page.on("request", watch);
    const reloaded = page.waitForResponse((r) => {
      const url = new URL(r.url());
      return url.pathname === "/api/nodes" && url.searchParams.get("q") === "a-0" && !url.searchParams.has("cursor");
    });
    await searchDialog.getByRole("button", { name: "作成" }).click();
    await reloaded;
    await page.waitForTimeout(2_000);
    page.off("request", watch);
    expect(pagesAfter, "検索に合わないものを探して続きを読み込まない").toEqual([]);
  } finally {
    await cleanupAll(() => trashFolderApi(page, work));
  }
});

/// 3 点メニューの「ID をコピー」（#1336）: フォルダ・ファイルとも ID がクリップボードに入り、
/// トーストで知らせる。コピーした ID は、開いたときの URL（フォルダ ?folder=<id>／ファイル /file/<id>）と一致する。
test("3 点メニューの「ID をコピー」でフォルダ・ファイルの ID をコピーできる", async ({ page }) => {
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await loginViaKeycloak(page);
  await page.goto("/drive");

  const folder = uniqueName("ID フォルダ");
  const fileName = `${uniqueName("ID メモ")}.txt`;
  const readClipboard = () => page.evaluate(() => navigator.clipboard.readText());

  await page.getByRole("button", { name: "新規フォルダ" }).click();
  const newFolderDialog = page.getByRole("dialog");
  await newFolderDialog.getByRole("textbox").fill(folder);
  await newFolderDialog.getByRole("button", { name: "作成" }).click();
  await expect(page.getByText(folder, { exact: true })).toBeVisible();

  // --- フォルダの ID ---
  await page.getByRole("button", { name: `「${folder}」の操作` }).click();
  await page.getByRole("menuitem", { name: "ID をコピー" }).click();
  await expect(page.getByText(`「${folder}」の ID をコピーしました。`, { exact: true })).toBeVisible();
  const folderId = await readClipboard();
  expect(folderId).toMatch(/^[0-9a-f-]{36}$/);

  await page.getByText(folder, { exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`[?&]folder=${folderId}`));

  // --- ファイルの ID ---
  await page.locator('input[type="file"][multiple]').setInputFiles({
    name: fileName,
    mimeType: "text/plain",
    buffer: Buffer.from("copy id e2e\n"),
  });
  await expect(page.getByText(fileName, { exact: true })).toBeVisible({ timeout: 20_000 });
  await page.getByRole("button", { name: `「${fileName}」の操作` }).click();
  await page.getByRole("menuitem", { name: "ID をコピー" }).click();
  await expect(page.getByText(`「${fileName}」の ID をコピーしました。`, { exact: true })).toBeVisible();
  const fileId = await readClipboard();
  expect(fileId).toMatch(/^[0-9a-f-]{36}$/);
  expect(fileId).not.toBe(folderId);

  // コピーした値が「そのファイル」の ID であること: ファイルを開いた先の URL（/file/<id>）と一致する。
  await page.getByText(fileName, { exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`/file/${fileId}(?:[?#]|$)`));
});

/// 保存先の送り分け: トップを開いて作るときは「トップ」（`"root"`）を明示し、フォルダーの中ではその ID を送る。
/// `null`（指定なし）で送ると、サーバーは利用者がトップを選んだことを知れない。
test("ドライブのトップでの新規作成とアップロードは、保存先にトップを明示して送る", async ({ page }) => {
  test.setTimeout(150_000);
  await loginViaKeycloak(page);
  const work = await createFolderApi(page, uniqueName("e2e-保存先"));
  const made: string[] = [];
  try {
    for (const [url, sent, placed] of [
      ["/drive", "root", null],
      [`/drive?folder=${work}`, work, work],
    ] as const) {
      const created = async (path: string, act: () => Promise<void>, done: string) => {
        const declared = page.waitForRequest((r) => r.method() === "POST" && new URL(r.url()).pathname === path);
        const finished = page.waitForResponse(
          (r) => r.request().method() === "POST" && new RegExp(done).test(new URL(r.url()).pathname),
        );
        await act();
        const res = await finished;
        expect(res.ok(), `${path}: ${res.status()}`).toBeTruthy();
        const body = (await res.json()) as { id?: string; node_id?: string };
        const id = body.id ?? body.node_id ?? "";
        expect(id, path).toMatch(/^[0-9a-f-]{36}$/);
        // 送った値を確かめる前に、後片付けへ登録する。
        made.push(id);
        expect((await declared).postDataJSON().parent_id, path).toBe(sent);
        const got = await page.request.get(`/api/files/${id}`);
        expect(got.status(), `GET /files/${id}`).toBe(200);
        expect(await got.json(), path).toMatchObject({ id, parent_id: placed });
      };

      await page.goto(url);
      await created(
        "/api/files",
        () =>
          page.locator('input[type="file"][multiple]').setInputFiles({
            name: `${uniqueName("保存先")}.txt`,
            mimeType: "text/plain",
            buffer: Buffer.from("save destination e2e\n"),
          }),
        "^/api/files/[^/]+/finalize$",
      );
      for (const [testId, path] of [
        ["new-note", "/api/notes"],
        ["new-document", "/api/documents"],
        ["new-sheet", "/api/sheets"],
        ["new-slide", "/api/slides"],
        ["new-csv", "/api/tabular/save"],
      ]) {
        await page.goto(url);
        await page.getByRole("button", { name: "新規作成" }).click();
        await created(path, () => page.getByTestId(testId).click(), `^${path}$`);
      }
    }
  } finally {
    await cleanupAll(...made.map((id) => () => trashFileApi(page, id)), () => trashFolderApi(page, work));
  }
});

/// 更新や切り戻しの途中で、`"root"` を知らない前の版のサーバーに当たっても、トップに作れる。前の版は `"root"` を
/// UUID の誤りとして 400 で断り、何も作らない（その応答をここで返す）。ほかの 400 では送り直さない。
test("前の版のサーバーが「トップ」を受け付けないときは、指定なしで送り直して作る", async ({ page }) => {
  await loginViaKeycloak(page);
  const made: string[] = [];
  const sent: unknown[] = [];
  let message = "本文（JSON）を読めません: 識別子（UUID）の形が正しくありません（1 行 19 列目）";
  await page.route("**/api/notes", async (route) => {
    const parent = route.request().postDataJSON().parent_id;
    sent.push(parent);
    if (parent !== "root") return route.continue();
    return route.fulfill({
      status: 400,
      json: { status: 400, title: "Bad Request", code: "invalid_input", message },
    });
  });
  const create = async () => {
    await page.goto("/drive");
    await page.getByRole("button", { name: "新規作成" }).click();
    await page.getByTestId("new-note").click();
  };
  try {
    await create();
    await page.waitForURL(/\/notes\/[0-9a-f-]{36}/, { timeout: 25_000 });
    made.push(page.url().match(/\/notes\/([0-9a-f-]{36})/)?.[1] ?? "");
    expect(sent).toEqual(["root", null]);

    sent.length = 0;
    message = "ノート名を指定してください";
    await create();
    await expect(page.getByText("ノートの作成に失敗しました", { exact: true })).toBeVisible();
    expect(sent).toEqual(["root"]);
  } finally {
    await cleanupAll(...made.map((id) => () => trashFileApi(page, id)));
  }
});

/// 前の版の 400 を待つ間にログインが変わったら、送り直さない（次の人のドライブに作らない）。ログアウトの知らせ（世代）と、
/// 知らせがまだ届いていないときの CSRF トークンの変化の、どちらでも止まる。確かめた直後に変わったとき（late）は、最初の
/// トークンのまま送るので、次の人の Cookie とは合わずサーバーが断る。何も変わらなければ 1 回だけ送り直す。
test("前の版への送り直しは、最初に送ったときのログインの間だけにする", async () => {
  const parentId = "root";
  const calls: [string, () => Promise<unknown>][] = [
    ["/api/notes", () => createNote({ parentId, name: "a" })],
    ["/api/documents", () => createDocument({ parentId, name: "a" })],
    ["/api/sheets", () => createSheet({ parentId, name: "a" })],
    ["/api/slides", () => createSlide({ parentId, name: "a" })],
    ["/api/tabular/save", () => saveNewCsv({ parentId, name: "a", csv: "x" })],
    ["/api/files", () => uploadFile({ parentId, file: new File(["x"], "a.txt", { type: "text/plain" }) })],
  ];
  const g = globalThis as { document?: unknown };
  const original = { fetch: globalThis.fetch, document: g.document };
  try {
    for (const change of ["logout", "login", "late", "none"] as const) {
      for (const [path, call] of calls) {
        const doc = { cookie: "shiki_csrf=first" } as { cookie: string };
        g.document = doc;
        const sent: { url: string; parent: unknown; csrf: string | null }[] = [];
        let release!: (response: Response) => void;
        const held = new Promise<Response>((resolve) => {
          release = resolve;
        });
        globalThis.fetch = async (input, init) => {
          sent.push({
            url: String(input),
            parent: JSON.parse(String(init?.body)).parent_id,
            csrf: new Headers(init?.headers).get("X-CSRF-Token"),
          });
          // 2 回目は、送られたことだけを見る（その先の処理へ進ませない）。
          return sent.length === 1 ? held : Response.json({}, { status: 500 });
        };
        const outcome = call().then(
          () => "ok",
          (e: unknown) => String(e),
        );
        await expect.poll(() => sent.length).toBe(1);
        if (change === "logout") clearUserStorage();
        if (change === "login") doc.cookie = "shiki_csrf=second";
        if (change === "late") {
          // 送り直す前の照合で読むのは 1 回。その直後に、別のタブのログインで Cookie が替わる。
          let reads = 0;
          Object.defineProperty(doc, "cookie", {
            get: () => (reads++ === 0 ? "shiki_csrf=first" : "shiki_csrf=second"),
          });
        }
        release(
          Response.json(
            {
              code: "invalid_input",
              message: "本文（JSON）を読めません: 識別子（UUID）の形が正しくありません（1 行 19 列目）",
            },
            { status: 400 },
          ),
        );
        const result = await outcome;
        const first = { url: path, parent: "root", csrf: "first" };
        if (change === "none" || change === "late") {
          expect(sent, `${change} ${path}`).toEqual([first, { url: path, parent: null, csrf: "first" }]);
        } else {
          expect(result, `${change} ${path}`).toContain("ログイン状態が変わった");
          expect(sent, `${change} ${path}`).toEqual([first]);
        }
      }
    }
  } finally {
    globalThis.fetch = original.fetch;
    if (original.document === undefined) delete g.document;
    else g.document = original.document;
  }
});

/// 上のテストの「late」の続き: 前のログインのトークンと、次のログインの Cookie が組になった要求は、サーバーが断る。
test("前のログインの CSRF トークンでは、次のログインの Cookie があっても作れない", async ({ page }) => {
  const csrf = async () => (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
  await loginViaKeycloak(page);
  const first = await csrf();
  await page.context().clearCookies();
  await loginViaKeycloak(page);
  expect(first).not.toBe("");
  expect(await csrf()).not.toBe(first);
  const name = uniqueName("作られないノート");
  const res = await page.request.post("/api/notes", {
    headers: { "x-csrf-token": first },
    data: { parent_id: null, name },
  });
  expect(res.status(), await res.text()).toBe(403);
});
