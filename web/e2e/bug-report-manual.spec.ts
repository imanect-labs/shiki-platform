import { test, expect } from "@playwright/test";

// UI の状態・通信失敗は決定的なローカル応答で検証する。API/認可/DB は Rust の HTTP/IT が担当。
import {
  content,
  report,
  policy,
  shot,
  loginReport,
} from "./bug-report-fixtures";

test.use({
  deviceScaleFactor: 2,
  colorScheme: process.env.BUG_REPORT_DARK ? "dark" : "light",
  ...(process.env.BUG_REPORT_MOBILE
    ? { viewport: { width: 390, height: 844 } }
    : { viewport: { width: 1440, height: 1000 } }),
});

test("手動報告：空状態、同意、確認、未設定で保留、キーボード操作", async ({
  page,
}) => {
  await loginReport(page);
  let submitted = false;
  await page.route(/\/api\/bug-reports(?:\/.*)?(?:\?.*)?$/, async (route) => {
    const path = new URL(route.request().url()).pathname;
    const body = path.endsWith("/policy")
      ? { policy, destination_available: false, destination_version: null }
      : path.endsWith("/submit")
        ? ((submitted = true), report)
        : path.endsWith(report.id)
          ? {
              report,
              submission: {
                content,
                content_consent: true,
                sink_profile_id: "disabled",
                sink_config_version: 1,
                notice_version: "bug-report-v1",
                approved_by: null,
                rejection_reason: null,
              },
            }
          : route.request().method() === "POST"
            ? { ...report, status: "draft", rev: 1 }
            : {
                items: submitted ? [{ ...report, title: content.title }] : [],
                next_cursor: null,
              };
    await route.fulfill({ json: body });
  });
  await page.goto("/bug-reports");
  await expect(page.getByText("報告はまだありません")).toBeVisible();
  await shot(page, "empty");
  await page
    .getByRole("link", { name: "新しく報告する", exact: true })
    .last()
    .click();
  await page.getByLabel("題名（必須）").fill(content.title);
  await page.getByLabel("どのようなことが起きましたか").fill(content.symptom);
  await page
    .getByLabel("試したこと", { exact: true })
    .fill(content.steps_tried);
  await page
    .getByLabel("本来どう動いてほしいですか")
    .fill(content.expected_behavior);
  await page.getByRole("checkbox").check();
  await shot(page, "form");
  await page.getByRole("button", { name: "送信内容を確認" }).focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("dialog")).toBeVisible();
  await shot(page, "confirmation");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).not.toBeVisible();
  await page.getByRole("button", { name: "送信内容を確認" }).click();
  await page.keyboard.press("Tab");
  await expect(
    page.getByRole("button", { name: "この内容で報告する" }),
  ).toBeFocused();
  await page.getByRole("button", { name: "この内容で報告する" }).click();
  await expect(
    page.getByText("保留（外部には未送信）", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText(
      "外部には送信していません。送り先の設定後、本人による再確認が必要です。",
      { exact: true },
    ),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "下書きを保存" })).toHaveCount(
    0,
  );
  await shot(page, "submitted");
  await page.goto("/bug-reports");
  await expect(
    page.getByRole("link", { name: content.title, exact: false }),
  ).toBeVisible();
  await shot(page, "list");
});

test("共有禁止では本文入力を表示せず、カテゴリだけを送る", async ({ page }) => {
  await loginReport(page);
  await page.route("**/api/bug-reports/policy", (route) =>
    route.fulfill({
      json: {
        policy: { ...policy, allow_content_sharing: false },
        destination_available: false,
        destination_version: null,
      },
    }),
  );
  await page.goto("/bug-reports/new");
  await expect(
    page.getByText("組織の設定で本文の共有が禁止されています。", {
      exact: false,
    }),
  ).toBeVisible();
  await expect(page.getByRole("textbox")).toHaveCount(0);
  await page.getByRole("button", { name: "送信内容を確認" }).click();
  await expect(page.getByRole("dialog")).toContainText("本文は共有しません");
});

test("読み込み・エラー状態を表示して再試行できる", async ({ page }) => {
  await loginReport(page);
  let release!: () => void;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/api/bug-reports", async (route) => {
    await pending;
    await route.fulfill({ status: 503, json: {} });
  });
  await page.goto("/bug-reports");
  await expect(page.getByText("読み込み中…", { exact: true })).toBeVisible();
  release();
  await expect(page.getByRole("alert").filter({ hasText: "。" })).toContainText(
    "読み込み・保存ができませんでした",
  );
  await expect(
    page.getByRole("button", { name: "もう一度読み込む" }),
  ).toBeVisible();
  await shot(page, "error");
});

test("下書きの競合後に本文とrevisionを読み直し再提出できる", async ({ page }) => {
  await loginReport(page);
  let current = { ...report, status: "draft", rev: 1 };
  let patches = 0;
  let submitted = false;
  await page.route(/\/api\/bug-reports(?:\/.*)?(?:\?.*)?$/, async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith("/policy"))
      return route.fulfill({ json: { policy, destination_available: false, destination_version: null } });
    if (route.request().method() === "PATCH") {
      patches++;
      if (route.request().postDataJSON().expected_rev !== current.rev)
        return route.fulfill({ status: 409, json: {} });
      current = { ...current, content: route.request().postDataJSON().content, rev: current.rev + 1 };
      return route.fulfill({ json: current });
    }
    if (path.endsWith("/submit")) {
      expect(route.request().postDataJSON().expected_rev).toBe(current.rev);
      submitted = true;
      current = { ...current, status: "held" };
      return route.fulfill({ json: current });
    }
    return route.fulfill({ json: { report: current, submission: null } });
  });
  await page.goto(`/bug-reports/${report.id}`);
  await expect(page.getByLabel("題名（必須）")).toHaveValue(content.title);
  await page.getByLabel("題名（必須）").fill("このタブの編集");
  await page.getByRole("checkbox").check();
  current = { ...current, rev: 2, content: { ...content, title: "別タブで更新した題名", symptom: "別タブで更新した症状" } };
  await page.getByRole("button", { name: "送信内容を確認" }).click();
  await page.getByRole("button", { name: "この内容で報告する" }).click();
  await expect(page.getByRole("alert").filter({ hasText: "読み直しました" })).toBeVisible();
  await expect(page.getByLabel("題名（必須）")).toHaveValue(current.content.title);
  await expect(page.getByLabel("どのようなことが起きましたか")).toHaveValue(current.content.symptom);
  await expect(page.getByRole("checkbox")).not.toBeChecked();
  await page.getByRole("alert").filter({ hasText: "読み直しました" }).scrollIntoViewIfNeeded();
  await shot(page, "draft-conflict");
  await page.getByRole("checkbox").check();
  await page.getByRole("button", { name: "送信内容を確認" }).click();
  await page.getByRole("button", { name: "この内容で報告する" }).click();
  await expect.poll(() => submitted).toBe(true);
  await expect(page.getByText("報告を受け付けました", { exact: true })).toBeVisible();
  expect(patches).toBe(2);
  await page.reload();
  await expect(page.getByText("保留（外部には未送信）", { exact: true })).toBeVisible();
});

for (const admin of [false, true]) {
  test(`${admin ? "管理者" : "本人"}一覧は追加ページとカーソルを自動更新後も保持する`, async ({ page }) => {
    await loginReport(page);
    await page.clock.install();
    const items = Array.from({ length: 120 }, (_, i) => ({
      id: `report-${i}`, title: `報告 ${i}`, status: "pending_approval", rev: 1,
    }));
    let refreshes = 0;
    await page.route(`**/api/${admin ? "org-admin/" : ""}bug-reports*`, async (route) => {
      const cursor = new URL(route.request().url()).searchParams.get("cursor");
      const start = cursor === "page-2" ? 50 : cursor === "page-3" ? 100 : 0;
      if (!cursor) refreshes++;
      return route.fulfill({ json: {
        items: items.slice(start, start + 50),
        next_cursor: start === 0 ? "page-2" : start === 50 ? "page-3" : null,
      } });
    });
    await page.goto(`${admin ? "/admin" : ""}/bug-reports`);
    const reports = page.locator('main li a[href*="/bug-reports/report-"]');
    await expect(reports).toHaveCount(50);
    await page.getByRole("button", { name: "続きを表示" }).click();
    await expect(reports).toHaveCount(100);
    items[0] = { ...items[0], title: "更新された報告" };
    // 追加表示した範囲（51 件目）の状態変化も自動更新で反映される。
    items[50] = { ...items[50], status: "queued" };
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await expect(reports.first()).toContainText("更新された報告");
    await expect(reports.nth(50)).not.toContainText("管理者の確認待ち");
    await expect(reports).toHaveCount(100);
    const before = refreshes;
    await page.clock.fastForward(30_000);
    await expect.poll(() => refreshes).toBeGreaterThan(before);
    await expect(reports).toHaveCount(100);
    await page.getByRole("button", { name: "続きを表示" }).click();
    await expect(reports).toHaveCount(120);
    await expect(page.getByRole("button", { name: "続きを表示" })).toHaveCount(0);
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await expect.poll(() => refreshes).toBeGreaterThan(before + 1);
    await expect(reports).toHaveCount(120);
    await expect(page.getByRole("button", { name: "続きを表示" })).toHaveCount(0);
  });
}

test("21 ページ以上表示しても自動更新で表示済みの範囲を失わない", async ({ page }) => {
  await loginReport(page);
  await page.clock.install();
  // 1 ページ 2 件 × 25 ページ。自動更新の取り直し上限（20 ページ）を超える。
  const items = Array.from({ length: 50 }, (_, i) => ({
    id: `report-${i}`, title: `報告 ${i}`, status: "pending_approval", rev: 1,
  }));
  await page.route("**/api/bug-reports*", async (route) => {
    const cursor = new URL(route.request().url()).searchParams.get("cursor");
    const start = cursor ? Number(cursor) : 0;
    return route.fulfill({ json: {
      items: items.slice(start, start + 2),
      next_cursor: start + 2 < items.length ? String(start + 2) : null,
    } });
  });
  await page.goto("/bug-reports");
  const reports = page.locator('main li a[href*="/bug-reports/report-"]');
  await expect(reports).toHaveCount(2);
  for (let n = 4; n <= 46; n += 2) {
    await page.getByRole("button", { name: "続きを表示" }).click();
    await expect(reports).toHaveCount(n);
  }
  items[0] = { ...items[0], title: "更新された報告" };
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(reports.first()).toContainText("更新された報告");
  await expect(reports).toHaveCount(46);
  await page.getByRole("button", { name: "続きを表示" }).click();
  await expect(reports).toHaveCount(48);
  await expect(reports.last()).toContainText("報告 47");
});

test("下書きは自動更新でも編集と同意を保持し保存・取り下げできる", async ({
  page,
}) => {
  await loginReport(page);
  await page.clock.install();
  let current = { ...report, status: "draft", rev: 1 };
  let failure = 0;
  let gets = 0;
  let patches = 0;
  let cancelled = false;
  await page.route(/\/api\/bug-reports(?:\/.*)?(?:\?.*)?$/, async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith("/policy"))
      return route.fulfill({
        json: {
          policy,
          destination_available: false,
          destination_version: null,
        },
      });
    if (path.endsWith("/cancel")) {
      expect(route.request().postDataJSON().expected_rev).toBe(current.rev);
      cancelled = true;
      current = { ...current, status: "cancelled", rev: current.rev + 1 };
      return route.fulfill({ json: current });
    }
    if (route.request().method() === "PATCH") {
      expect(route.request().postDataJSON().expected_rev).toBe(current.rev);
      patches++;
      current = {
        ...current,
        rev: current.rev + 1,
        content: route.request().postDataJSON().content,
      };
      return route.fulfill({ json: current });
    }
    if (path.endsWith(report.id)) {
      gets++;
      if (failure) return route.fulfill({ status: failure, json: {} });
      return route.fulfill({ json: { report: current, submission: null } });
    }
    return route.fulfill({ json: { items: [], next_cursor: null } });
  });
  await page.goto(`/bug-reports/${report.id}`);
  const title = page.getByLabel("題名（必須）");
  await expect(title).toHaveValue(content.title);
  await title.fill("未保存の下書き");
  await page.getByRole("checkbox").check();
  failure = 503;
  const before = gets;
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect.poll(() => gets).toBeGreaterThan(before);
  await expect(
    page.getByRole("alert").filter({ hasText: "読み込み・保存" }),
  ).toBeVisible();
  await expect(title).toHaveValue("未保存の下書き");
  await expect(page.getByRole("checkbox")).toBeChecked();
  failure = 0;
  await page.getByRole("button", { name: "もう一度読み込む" }).click();
  await expect(
    page.getByRole("alert").filter({ hasText: "読み込み・保存" }),
  ).toHaveCount(0);
  const timer = gets;
  await page.clock.fastForward(30_000);
  await expect.poll(() => gets).toBeGreaterThan(timer);
  await expect(title).toHaveValue("未保存の下書き");
  await expect(page.getByRole("checkbox")).toBeChecked();
  await page.getByRole("button", { name: "下書きを保存", exact: true }).focus();
  await page.keyboard.press("Enter");
  await expect.poll(() => patches).toBe(1);
  expect(current.content.title).toBe("未保存の下書き");
  await page.reload();
  await expect(title).toHaveValue("未保存の下書き");
  await expect(page.getByRole("checkbox")).not.toBeChecked();
  await title.fill("保存後の編集");
  await page.getByRole("button", { name: "下書きを保存", exact: true }).click();
  await expect.poll(() => patches).toBe(2);
  const shots = process.env.BUG_REPORT_SHOTS;
  if (shots) {
    await page.getByRole("button", { name: "閉じる", exact: true }).last().click();
    await expect(page.getByText("下書きを保存しました", { exact: true })).toHaveCount(0);
    await page.screenshot({
      path: `${shots}/draft-edit-${process.env.BUG_REPORT_MOBILE ? "mobile" : "desktop"}-${process.env.BUG_REPORT_DARK ? "dark" : "light"}.png`,
      fullPage: true,
      animations: "disabled",
    });
    await page.getByRole("heading", { name: "下書きを編集する" }).scrollIntoViewIfNeeded();
    await page.screenshot({
      path: `${shots}/draft-edit-${process.env.BUG_REPORT_MOBILE ? "mobile" : "desktop"}-${process.env.BUG_REPORT_DARK ? "dark" : "light"}-top.png`,
      fullPage: true, animations: "disabled",
    });
  }
  await page.getByRole("button", { name: "報告を取り下げる" }).click();
  await expect(page).toHaveURL(/\/bug-reports$/);
  expect(cancelled).toBe(true);
});

for (const status of [403, 404]) {
  test(`下書きの自動更新が${status}なら表示を解除する`, async ({ page }) => {
    await loginReport(page);
    let denied = false;
    await page.route("**/api/bug-reports/policy", (route) =>
      route.fulfill({
        json: {
          policy,
          destination_available: false,
          destination_version: null,
        },
      }),
    );
    await page.route(`**/api/bug-reports/${report.id}`, (route) =>
      route.fulfill(
        denied
          ? { status, json: {} }
          : {
              json: {
                report: { ...report, status: "draft" },
                submission: null,
              },
            },
      ),
    );
    await page.goto(`/bug-reports/${report.id}`);
    await expect(page.getByLabel("題名（必須）")).toBeVisible();
    denied = true;
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await expect(page.getByLabel("題名（必須）")).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: "下書きを保存" }),
    ).toHaveCount(0);
  });
}

test("機能の要望：種別で見出しが変わり、同意して送ると一覧と詳細で見分けられる", async ({
  page,
}) => {
  const wish = {
    category: "feature_request",
    title: "一覧をまとめて書き出したい",
    symptom: "月末に一覧の件数を集計したいです",
    steps_tried: "",
    expected_behavior: "表計算のファイルに一度に書き出せるとうれしいです",
  };
  const bug = { ...report, id: "report-bug" };
  await loginReport(page);
  let created: unknown = null;
  let submission: { consent?: boolean } | null = null;
  await page.route(/\/api\/bug-reports(?:\/.*)?(?:\?.*)?$/, async (route) => {
    const path = new URL(route.request().url()).pathname;
    const own = { ...report, content: wish };
    if (path.endsWith("/policy"))
      return route.fulfill({
        json: { policy, destination_available: false, destination_version: null },
      });
    if (path.endsWith("/submit")) {
      submission = route.request().postDataJSON();
      return route.fulfill({ json: own });
    }
    if (path.endsWith(report.id))
      return route.fulfill({
        json: {
          report: own,
          submission: {
            content: wish,
            content_consent: true,
            sink_profile_id: "disabled",
            sink_config_version: 1,
            notice_version: "bug-report-v1",
            approved_by: null,
            rejection_reason: null,
          },
        },
      });
    if (route.request().method() === "POST") {
      created = route.request().postDataJSON();
      return route.fulfill({ json: { ...own, status: "draft", rev: 1 } });
    }
    return route.fulfill({
      json: {
        items: [
          { ...own, title: wish.title, category: wish.category },
          { ...bug, title: content.title, category: content.category },
        ],
        next_cursor: null,
      },
    });
  });
  await page.goto("/bug-reports/new");
  await expect(
    page.getByRole("heading", { name: "不具合の報告と要望", exact: true }),
  ).toBeVisible();
  // 種別を変えても、書いた内容は残り、見出しだけが変わる。
  await page.getByLabel("題名（必須）").fill(wish.title);
  await page.getByRole("combobox").selectOption({ label: "機能の要望" });
  await expect(page.getByLabel("欲しい機能をひとことで（必須）")).toHaveValue(
    wish.title,
  );
  await expect(page.getByLabel("どのようなことが起きましたか")).toHaveCount(0);
  await page.getByLabel("やりたかったこと").fill(wish.symptom);
  await page.getByLabel("どうなるとうれしいか").fill(wish.expected_behavior);
  await expect(
    page.getByLabel("今はどうしているか（書かなくてもよい）"),
  ).toBeVisible();
  // 同意が無ければ、確認へ進めない。
  await expect(
    page.getByText("「機能の要望」は、同意しないと送れません。", {
      exact: false,
    }),
  ).toBeVisible();
  await page.getByRole("button", { name: "送信内容を確認" }).click();
  await expect(page.getByRole("checkbox")).toBeFocused();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await page.getByRole("checkbox").check();
  await shot(page, "request-form");
  await page.getByRole("button", { name: "送信内容を確認" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("この内容で要望を送りますか");
  await expect(dialog.getByRole("term")).toHaveText([
    "種別",
    "欲しい機能をひとことで",
    "やりたかったこと",
    "どうなるとうれしいか",
    "今はどうしているか",
  ]);
  await expect(dialog.getByRole("definition").first()).toHaveText("機能の要望");
  await shot(page, "request-confirmation");
  await page.getByRole("button", { name: "この内容で送る" }).click();
  await expect(
    page.getByText("保留（外部には未送信）", { exact: true }),
  ).toBeVisible();
  expect(created).toEqual(wish);
  expect(submission).toMatchObject({ consent: true });
  await expect(page.getByRole("definition").first()).toHaveText("機能の要望");
  await shot(page, "request-detail");
  await page.goto("/bug-reports");
  await expect(
    page.getByRole("link", { name: wish.title, exact: false }),
  ).toContainText("機能の要望");
  await expect(
    page.getByRole("link", { name: content.title, exact: false }),
  ).toContainText("うまく動かない");
  await shot(page, "request-list");
});

test("機能の要望：共有禁止では選べず、理由と下書きの扱いが分かる", async ({
  page,
}) => {
  await loginReport(page);
  const wish = { ...content, category: "feature_request" };
  await page.route("**/api/bug-reports/policy", (route) =>
    route.fulfill({
      json: {
        policy: { ...policy, allow_content_sharing: false },
        destination_available: false,
        destination_version: null,
      },
    }),
  );
  await page.route(`**/api/bug-reports/${report.id}`, (route) =>
    route.fulfill({
      json: {
        report: { ...report, status: "draft", content: wish },
        submission: null,
      },
    }),
  );
  const reason =
    "組織の設定で、書いた内容を送れないため、「機能の要望」は選べません。";
  await page.goto("/bug-reports/new");
  await expect(page.getByText(reason, { exact: true })).toBeVisible();
  await expect(
    page.getByRole("option", { name: "機能の要望" }),
  ).toHaveAttribute("disabled", "");
  await shot(page, "request-prohibited");
  // 禁止される前に書いた下書きは、種別を選び直すまで送れない。取り下げはできる。
  await page.goto(`/bug-reports/${report.id}`);
  const next = page.getByRole("button", { name: "送信内容を確認" });
  await expect(page.getByText(reason, { exact: true })).toBeVisible();
  await expect(next).toBeDisabled();
  await expect(page.getByRole("button", { name: "下書きを保存" })).toBeDisabled();
  await expect(
    page.getByRole("button", { name: "報告を取り下げる" }),
  ).toBeEnabled();
  await page.getByRole("combobox").selectOption({ label: "その他" });
  await expect(next).toBeEnabled();
});

test("機能の要望：書いている間に共有が禁止されたら、サーバーの理由を出す", async ({
  page,
}) => {
  await loginReport(page);
  let allowed = true;
  await page.route(/\/api\/bug-reports(?:\/policy)?$/, (route) =>
    route.request().method() === "POST"
      ? route.fulfill({
          status: 403,
          json: {
            status: 403,
            title: "Forbidden",
            code: "content_sharing_disabled",
            message: "断った理由の文言",
          },
        })
      : route.fulfill({
          json: {
            policy: { ...policy, allow_content_sharing: allowed },
            destination_available: false,
            destination_version: null,
          },
        }),
  );
  await page.goto("/bug-reports/new");
  await page.getByRole("combobox").selectOption({ label: "機能の要望" });
  await page.getByLabel("欲しい機能をひとことで（必須）").fill("書き出し");
  await page.getByRole("checkbox").check();
  await page.getByRole("button", { name: "送信内容を確認" }).click();
  allowed = false;
  await page.getByRole("button", { name: "この内容で送る" }).click();
  await expect(
    page.getByRole("alert").filter({ hasText: "断った理由の文言" }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "送信内容を確認" }),
  ).toBeDisabled();
});

test("機能の要望：下書きの保存が共有禁止で断られたら、種別を選び直して保存できる", async ({
  page,
}) => {
  await loginReport(page);
  let allowed = true;
  let saved: unknown = null;
  const draft = {
    ...report,
    status: "draft",
    rev: 1,
    content: { ...content, category: "feature_request" },
  };
  await page.route(/\/api\/bug-reports\/.+$/, (route) => {
    if (new URL(route.request().url()).pathname.endsWith("/policy"))
      return route.fulfill({
        json: {
          policy: { ...policy, allow_content_sharing: allowed },
          destination_available: false,
          destination_version: null,
        },
      });
    if (route.request().method() !== "PATCH")
      return route.fulfill({ json: { report: draft, submission: null } });
    const sent = route.request().postDataJSON().content;
    if (sent.category === "feature_request" || sent.symptom)
      return route.fulfill({
        status: 403,
        json: {
          status: 403,
          title: "Forbidden",
          code: "content_sharing_disabled",
          message: "断った理由の文言",
        },
      });
    saved = sent;
    return route.fulfill({ json: { ...draft, rev: 2, content: sent } });
  });
  await page.goto(`/bug-reports/${report.id}`);
  const save = page.getByRole("button", { name: "下書きを保存" });
  await expect(save).toBeEnabled();
  allowed = false;
  await save.click();
  await expect(
    page.getByRole("alert").filter({ hasText: "断った理由の文言" }),
  ).toBeVisible();
  await expect(save).toBeDisabled();
  await page.getByRole("combobox").selectOption({ label: "その他" });
  await save.click();
  await expect(
    page.getByText("下書きを保存しました", { exact: true }),
  ).toBeVisible();
  expect(saved).toMatchObject({ category: "other", symptom: "" });
});

test("機能の要望：種別だけの報告の下書きから変えると、自動の題名を持ち越さない", async ({
  page,
}) => {
  await loginReport(page);
  const blank = {
    category: "bug",
    title: "不具合報告（カテゴリのみ）",
    symptom: "",
    steps_tried: "",
    expected_behavior: "",
  };
  await page.route(/\/api\/bug-reports\/.+$/, (route) =>
    route.fulfill({
      json: new URL(route.request().url()).pathname.endsWith("/policy")
        ? { policy, destination_available: false, destination_version: null }
        : {
            report: { ...report, status: "draft", content: blank },
            submission: null,
          },
    }),
  );
  await page.goto(`/bug-reports/${report.id}`);
  await expect(page.getByLabel("題名（必須）")).toHaveValue(blank.title);
  await page.getByRole("combobox").selectOption({ label: "機能の要望" });
  const title = page.getByLabel("欲しい機能をひとことで（必須）");
  await expect(title).toHaveValue("");
  await page.getByRole("checkbox").check();
  await page.getByRole("button", { name: "送信内容を確認" }).click();
  await expect(title).toBeFocused();
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("下書きに戻して種別を変えて取り下げたら、詳細も変えた後の種別を出し、前回の提出は分けて見せる", async ({
  page,
}) => {
  await loginReport(page);
  const wish = { ...content, category: "feature_request", title: "前回の要望" };
  await page.route(`**/api/bug-reports/${report.id}`, (route) =>
    route.fulfill({
      json: {
        report: { ...report, status: "cancelled", content },
        submission: {
          content: wish,
          content_consent: true,
          sink_profile_id: "disabled",
          sink_config_version: 1,
          notice_version: "bug-report-v1",
          approved_by: null,
          rejection_reason: null,
        },
      },
    }),
  );
  await page.goto(`/bug-reports/${report.id}`);
  await expect(
    page.getByRole("heading", { name: content.title }),
  ).toBeVisible();
  await expect(page.getByRole("definition").first()).toHaveText(
    "うまく動かない",
  );
  const previous = page
    .locator("section")
    .filter({ has: page.getByRole("heading", { name: "前回提出した内容", exact: true }) });
  await expect(previous.getByRole("definition").first()).toHaveText(
    "機能の要望",
  );
  await expect(previous).toContainText("前回の要望");
  await shot(page, "edited-after-submission");
});

test("種別だけを提出した後に下書きで本文を変えて取り下げたら、今の本文と提出した内容を分けて見せる", async ({
  page,
}) => {
  await loginReport(page);
  const shared = {
    category: "bug",
    title: "不具合報告（カテゴリのみ）",
    symptom: "",
    steps_tried: "",
    expected_behavior: "",
  };
  let status = "cancelled";
  await page.route(`**/api/bug-reports/${report.id}`, (route) =>
    route.fulfill({
      json: {
        report: { ...report, status, content },
        submission: {
          content: shared,
          content_consent: false,
          sink_profile_id: "disabled",
          sink_config_version: 1,
          notice_version: "bug-report-v1",
          approved_by: null,
          rejection_reason: null,
        },
      },
    }),
  );
  await page.goto(`/bug-reports/${report.id}`);
  const previous = page.getByRole("heading", {
    name: "前回提出した内容（種別だけを共有しました）",
  });
  await expect(previous).toBeVisible();
  const current = page.locator("dl").first();
  await expect(current).toContainText(content.title);
  await expect(current).toContainText(content.symptom);
  await expect(page.locator("dl").last()).toContainText(shared.title);
  // 提出したままの報告は、今までどおり共有した内容だけを出す。
  status = "held";
  await page.reload();
  await expect(page.getByText("本文は共有していません")).toBeVisible();
  await expect(previous).toHaveCount(0);
  await expect(page.locator("dl")).toHaveCount(1);
  await expect(page.locator("dl")).toContainText(shared.title);
});
