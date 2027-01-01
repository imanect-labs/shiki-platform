import { test, expect } from "@playwright/test";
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

test("管理者の受信箱、競合409、再取得と失権", async ({ page }) => {
  await loginReport(page);
  let state = "pending_approval";
  let revision = 2;
  let revoked = false;
  await page
    .context()
    .route(
      /\/api\/org-admin\/bug-reports(?:\/.*)?(?:\?.*)?$/,
      async (route) => {
        if (revoked) return route.fulfill({ status: 403, json: {} });
        const path = new URL(route.request().url()).pathname;
        if (path.endsWith("/approve")) {
          if (route.request().postDataJSON().expected_rev !== revision)
            return route.fulfill({ status: 409, json: {} });
          state = "queued";
          revision++;
          return route.fulfill({
            json: { ...report, status: state, rev: revision },
          });
        }
        await route.fulfill({
          json: path.endsWith(report.id)
            ? {
                report: { ...report, status: state, rev: revision },
                submission: {
                  content,
                  content_consent: true,
                  sink_profile_id: "github",
                  sink_config_version: 1,
                  notice_version: "bug-report-v1",
                  approved_by: state === "queued" ? "admin" : null,
                  rejection_reason: null,
                },
              }
            : {
                items: [
                  {
                    ...report,
                    title: content.title,
                    status: state,
                    rev: revision,
                  },
                ],
                next_cursor: null,
              },
        });
      },
    );
  await page.goto("/admin/bug-reports");
  await shot(page, "admin-inbox");
  await page.getByRole("link", { name: content.title, exact: false }).click();
  await expect(
    page.getByText("差し戻しの理由（報告した本人にも表示されます）"),
  ).toBeVisible();
  await shot(page, "admin-detail");
  const other = await page.context().newPage();
  await other.goto(page.url());
  await expect(other.getByRole("button", { name: "承認する" })).toBeVisible();
  await page.getByRole("button", { name: "承認する" }).click();
  await expect(page.getByText("送信待ち", { exact: true })).toBeVisible();
  await other.getByRole("button", { name: "承認する" }).click();
  await expect(
    other.getByRole("alert").filter({ hasText: "。" }),
  ).toContainText("別の画面で内容が更新されました");
  await expect(other.getByText("送信待ち", { exact: true })).toBeVisible();
  await shot(other, "conflict");
  await expect(other.getByRole("button", { name: "承認する" })).toHaveCount(0);
  revoked = true;
  await other.reload();
  await expect(
    other.getByRole("alert").filter({ hasText: "。" }),
  ).toContainText("権限がありません");
  await expect(other.getByText(content.symptom, { exact: true })).toHaveCount(
    0,
  );
  await other.close();
});

test("管理者は受信箱と詳細で、機能の要望を不具合と見分けられる", async ({ page }) => {
  await loginReport(page);
  const wish = {
    category: "feature_request",
    title: "一覧をまとめて書き出したい",
    symptom: "月末に一覧の件数を集計したいです",
    steps_tried: "",
    expected_behavior: "表計算のファイルに一度に書き出せるとうれしいです",
  };
  const own = { ...report, status: "pending_approval", content: wish };
  await page.route(/\/api\/org-admin\/bug-reports(?:\/.*)?(?:\?.*)?$/, (route) =>
    route.fulfill({
      json: new URL(route.request().url()).pathname.endsWith(report.id)
        ? {
            report: own,
            submission: {
              content: wish,
              content_consent: true,
              sink_profile_id: "github",
              sink_config_version: 1,
              notice_version: "bug-report-v1",
              approved_by: null,
              rejection_reason: null,
            },
          }
        : {
            items: [
              { ...own, title: wish.title, category: wish.category },
              { ...own, id: "report-bug", title: content.title, category: "bug" },
            ],
            next_cursor: null,
          },
    }),
  );
  await page.goto("/admin/bug-reports");
  await expect(
    page.getByRole("link", { name: content.title, exact: false }),
  ).toContainText("うまく動かない");
  const link = page.getByRole("link", { name: wish.title, exact: false });
  await expect(link).toContainText("機能の要望");
  await shot(page, "request-admin-inbox");
  await link.click();
  await expect(page.getByRole("term")).toHaveText([
    "種別",
    "欲しい機能をひとことで",
    "やりたかったこと",
    "どうなるとうれしいか",
    "今はどうしているか",
  ]);
  await expect(page.getByRole("button", { name: "承認する" })).toBeVisible();
  await shot(page, "request-admin-detail");
});

test("遅れて届いた自動更新は、409 の案内と読み直した表示を上書きしない", async ({
  page,
}) => {
  // 止めておいた応答だけを見分け、読み込みの処理がそれを画面に使ったかを記録する。
  // 使うときは必ず本文の report を読むので、読まれなければ捨てられている。
  await page.addInitScript(() => {
    const late = { settled: false, used: false };
    (window as unknown as { late: typeof late }).late = late;
    const json = Response.prototype.json;
    Response.prototype.json = async function () {
      const body = await json.call(this);
      if (!this.headers.has("x-e2e-late")) return body;
      const { report } = body;
      Object.defineProperty(body, "report", {
        get() {
          late.used = true;
          return report;
        },
      });
      // 読み込みの続き（使うか捨てるか）はこの戻り値の直後に、使ったときの描画はその次に走る。
      setTimeout(() => {
        const { port1, port2 } = new MessageChannel();
        port1.onmessage = () =>
          requestAnimationFrame(() => setTimeout(() => (late.settled = true)));
        port2.postMessage(null);
      });
      return body;
    };
  });
  const late = () =>
    page.evaluate(
      () =>
        (window as unknown as { late: { settled: boolean; used: boolean } })
          .late,
    );
  await loginReport(page);
  let status = "pending_approval";
  let hold = false;
  let held = 0;
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(/\/api\/org-admin\/bug-reports\/.+$/, async (route) => {
    if (route.request().method() === "POST") {
      status = "queued";
      return route.fulfill({ status: 409, json: {} });
    }
    const json = {
      report: { ...report, status },
      submission: {
        content,
        content_consent: true,
        sink_profile_id: "github",
        sink_config_version: 1,
        notice_version: "bug-report-v1",
        approved_by: null,
        rejection_reason: null,
      },
    };
    if (hold) {
      hold = false;
      held++;
      await gate;
      return route.fulfill({ json, headers: { "x-e2e-late": "1" } });
    }
    return route.fulfill({ json });
  });
  await page.goto(`/admin/bug-reports/${report.id}`);
  const approve = page.getByRole("button", { name: "承認する" });
  await expect(approve).toBeVisible();
  // 承認前の状態を読んだ自動更新の応答を止めておく。
  hold = true;
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect.poll(() => held).toBe(1);
  await approve.click();
  const notice = page
    .getByRole("alert")
    .filter({ hasText: "別の画面で内容が更新されました" });
  await expect(page.getByText("送信待ち", { exact: true })).toBeVisible();
  await expect(notice).toBeVisible();
  // 止めていた応答を放し、読み込みの処理がそれを使うか捨てるかを終えるまで待つ。
  release();
  await expect.poll(async () => (await late()).settled).toBe(true);
  expect((await late()).used).toBe(false);
  await expect(approve).toHaveCount(0);
  await expect(notice).toBeVisible();
  // 次の自動更新には別の状態を返す。その表示が出た後も、操作の案内は残る。
  status = "sending";
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.getByText("送信中", { exact: true })).toBeVisible();
  await expect(notice).toBeVisible();
});

test("承認必須のON/OFFと設定の409を表示する", async ({ page }) => {
  await loginReport(page);
  let current = { ...policy };
  let writes = 0;
  await page.route("**/api/org-admin/bug-reports/settings", async (route) => {
    if (route.request().method() === "PUT") {
      writes++;
      if (writes === 2) return route.fulfill({ status: 409, json: {} });
      current = route.request().postDataJSON();
      current.rev++;
    }
    await route.fulfill({ json: current });
  });
  await page.goto("/admin/bug-reports/settings");
  const approval = page.getByLabel("送信前に管理者の承認を必須にする");
  await expect(approval).toBeChecked();
  await shot(page, "settings");
  await approval.uncheck();
  await page.getByRole("button", { name: "設定を保存", exact: true }).click();
  await expect(
    page.getByText("設定を保存しました。", { exact: true }),
  ).toBeVisible();
  await expect(approval).not.toBeChecked();
  await approval.check();
  await page.getByRole("button", { name: "設定を保存", exact: true }).click();
  await expect(page.getByRole("alert").filter({ hasText: "。" })).toContainText(
    "別の画面で内容が更新されました",
  );
  await expect(approval).not.toBeChecked();
});

test("管理ホームと未一致パスはホームセクションに判定する", async () => {
  const { ADMIN_SECTIONS, sectionFor } = await import("../src/components/admin/admin-nav");
  expect(ADMIN_SECTIONS[0].key).toBe("home");
  expect(sectionFor("/admin").key).toBe("home");
  expect(sectionFor("/admin/unknown").key).toBe("home");
  expect(sectionFor("/admin/bug-reports").key).toBe("bug-reports");
  expect(sectionFor("/admin/bug-reports/settings").key).toBe("bug-reports");
});
