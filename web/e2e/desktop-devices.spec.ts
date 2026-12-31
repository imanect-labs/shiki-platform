import { expect, test, type Page } from "@playwright/test";

import { loginViaKeycloak } from "./helpers";

/// 登録した PC（Shiki Desktop）の画面。サーバーの動きは crates/api/tests/http/device.rs が確かめるので、ここは
/// 応答を差し替えて、一覧・外す・設定・登録の確認の画面が、正しい要求を送り、結果を映すことを見る。

const device = (id: string, name: string, extra: object = {}) => ({
  id,
  user_id: "00000000-0000-4000-8000-00000000aaaa",
  name,
  platform: "windows",
  os_version: "11",
  app_version: "1.0.0",
  state: "active",
  registered_at: "2026-12-01T00:00:00Z",
  last_used_at: "2026-12-29T00:00:00Z",
  revoked_at: null,
  ...extra,
});
const LAPTOP = device("00000000-0000-4000-8000-000000000001", "仕事のノート PC");
const OLD = device("00000000-0000-4000-8000-000000000002", "家の PC", { platform: "macos", state: "login_required" });
const gone = (d: object) => ({ ...d, state: "revoked", revoked_at: "2026-12-30T00:00:00Z" });

/// 外す API を受け、送られた本文を控える。外した後は `revoked` を返す。
async function stubRevoke(page: Page, scope: "me" | "org-admin") {
  const state = { revoked: false, body: null as unknown };
  await page.route(`**/api/${scope}/devices/${LAPTOP.id}/revoke`, async (route) => {
    state.body = route.request().postDataJSON();
    state.revoked = true;
    await route.fulfill({ status: 204 });
  });
  return state;
}

/// `/api/me` の、PC を登録できる環境かどうかだけを差し替える。
async function stubAvailable(page: Page, available: boolean) {
  await page.route("**/api/me", async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...(await response.json()), desktop_devices_available: available } });
  });
}

test.describe("登録した PC", () => {
  test("設定から自分の PC を外すと、一覧から消えて「最近外した PC」に移る", async ({ page }) => {
    await loginViaKeycloak(page);
    const state = await stubRevoke(page, "me");
    await page.route("**/api/me/devices", (route) =>
      route.fulfill({
        json: {
          available: true,
          devices: state.revoked ? [OLD] : [LAPTOP, OLD],
          revoked: state.revoked ? [gone(LAPTOP)] : [],
        },
      }),
    );
    await page.goto("/settings/sessions");
    const list = page.getByRole("list", { name: "登録した PC" });
    await expect(list.getByRole("listitem")).toHaveCount(2);
    await expect(list).toContainText("再ログインが必要");

    await list.getByRole("button", { name: "仕事のノート PC を外す" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("button", { name: "キャンセル" }).click();
    expect(state.revoked).toBe(false);

    await list.getByRole("button", { name: "仕事のノート PC を外す" }).click();
    await dialog.getByRole("switch", { name: /全部のログインも切る/ }).click();
    await dialog.getByRole("button", { name: "この PC を外す" }).click();
    await expect(dialog).toBeHidden();
    expect(state.body).toEqual({ sign_out_everywhere: true });
    await expect(list.getByRole("listitem")).toHaveCount(1);
    await expect(page.getByRole("list", { name: "最近外した PC" })).toContainText("仕事のノート PC");
  });

  test("PC を登録できない環境では、設定に何も出さず、管理の画面は理由を出す", async ({ page }) => {
    await loginViaKeycloak(page);
    await page.route("**/api/me/devices", (route) =>
      route.fulfill({ json: { available: false, devices: [], revoked: [] } }),
    );
    await page.route("**/api/org-admin/devices/policy", (route) =>
      route.fulfill({ json: { available: false, registration_allowed: false } }),
    );
    await page.goto("/settings/sessions");
    await expect(page.getByRole("heading", { name: "ログイン中の端末" })).toBeVisible();
    await expect(page.getByRole("heading", { name: "登録した PC" })).toHaveCount(0);
    await stubAvailable(page, false);
    await page.goto("/admin/devices");
    await expect(page.getByText("この環境では PC を登録できません")).toBeVisible();
    await expect(page.getByRole("link", { name: "メンバー", exact: true })).toBeVisible();
    await expect(page.getByRole("link", { name: "登録した PC" })).toHaveCount(0);
    await page.unrouteAll({ behavior: "wait" });
  });

  test("スマホのメニューも同じ判定に従い、開いても /me を取り直さない", async ({ page }) => {
    await loginViaKeycloak(page);
    let available = false;
    let calls = 0;
    await page.route("**/api/me", async (route) => {
      calls += 1;
      const response = await route.fetch();
      await route.fulfill({ response, json: { ...(await response.json()), desktop_devices_available: available } });
    });
    await page.setViewportSize({ width: 390, height: 844 });
    for (available of [false, true]) {
      await page.goto("/admin/members");
      await page.waitForLoadState("networkidle");
      const before = calls;
      await page.getByRole("button", { name: "管理メニューを開く" }).click();
      const menu = page.getByRole("dialog");
      await expect(menu.getByRole("link", { name: "メンバー", exact: true })).toBeVisible();
      await expect(menu.getByRole("link", { name: "登録した PC" })).toHaveCount(available ? 1 : 0);
      await page.waitForLoadState("networkidle");
      expect(calls).toBe(before);
    }
    await page.unrouteAll({ behavior: "wait" });
  });

  test("管理者は組織の PC を外し、登録を止められる", async ({ page }) => {
    await loginViaKeycloak(page);
    const state = await stubRevoke(page, "org-admin");
    let allowed = true;
    await page.route("**/api/org-admin/devices/policy", async (route) => {
      if (route.request().method() === "PUT") {
        allowed = (route.request().postDataJSON() as { registration_allowed: boolean }).registration_allowed;
      }
      await route.fulfill({ json: { available: true, registration_allowed: allowed } });
    });
    await page.route(/\/api\/org-admin\/devices\?/, (route) => {
      const params = new URL(route.request().url()).searchParams;
      if (params.get("revoked") === "true") {
        return route.fulfill({ json: { devices: state.revoked ? [gone(LAPTOP)] : [], next_cursor: null } });
      }
      return route.fulfill({
        json: params.get("cursor")
          ? { devices: [OLD], next_cursor: null }
          : { devices: [LAPTOP], next_cursor: "next" },
      });
    });
    await stubAvailable(page, true);
    await page.goto("/admin/members");
    await page.getByRole("link", { name: "登録した PC" }).click();
    await page.waitForURL(/\/admin\/devices$/);
    const list = page.getByRole("list", { name: "登録中の PC" });
    await expect(list.getByRole("listitem")).toHaveCount(1);
    await page.getByRole("button", { name: "さらに表示" }).click();
    await expect(list.getByRole("listitem")).toHaveCount(2);

    await list.getByRole("button", { name: /仕事のノート PC を外す$/ }).click();
    await page.getByRole("dialog").getByRole("button", { name: "この PC を外す" }).click();
    await expect(list.getByRole("listitem")).toHaveCount(1);
    expect(state.body).toEqual({ sign_out_everywhere: false });
    await page.getByRole("tab", { name: "外した PC" }).click();
    await expect(page.getByRole("list", { name: "外した PC" })).toContainText("仕事のノート PC");

    const allow = page.getByRole("switch", { name: "メンバーの PC の登録を許可する" });
    await allow.click();
    await expect(allow).not.toBeChecked();
    expect(allowed).toBe(false);
    await page.unrouteAll({ behavior: "wait" });
  });

  test("組織を移った人の全部のログインは切れず、理由を出す", async ({ page }) => {
    await loginViaKeycloak(page);
    const message = "この人は今この組織にいないので、全部のログインは切れません。PC だけを外してください";
    await page.route("**/api/org-admin/devices/policy", (route) =>
      route.fulfill({ json: { available: true, registration_allowed: true } }),
    );
    await page.route(/\/api\/org-admin\/devices\?/, (route) =>
      route.fulfill({ json: { devices: [LAPTOP], next_cursor: null } }),
    );
    await page.route(`**/api/org-admin/devices/${LAPTOP.id}/revoke`, (route) =>
      route.fulfill({ status: 403, json: { status: 403, title: "Forbidden", code: "owner_left_organization", message } }),
    );
    await page.goto("/admin/devices");
    await page.getByRole("button", { name: /仕事のノート PC を外す$/ }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("switch", { name: /全部のログインも切る/ }).click();
    await dialog.getByRole("button", { name: "この PC を外す" }).click();
    await expect(page.getByText(message, { exact: true })).toBeVisible();
    await expect(dialog).toBeVisible();
  });

  test("登録の確認の画面は、返事をしてからアプリの待ち受けへ移る", async ({ page }) => {
    const pending = { device_name: "仕事のノート PC", platform: "windows", user: "alice@example.com", confirm_token: "t" };
    let answer: unknown = null;
    await page.route("**/auth/device/pending", (route) =>
      answer ? route.fulfill({ status: 400, json: { code: "invalid_grant" } }) : route.fulfill({ json: pending }),
    );
    await page.route("**/auth/device/confirm", async (route) => {
      answer = route.request().postDataJSON();
      await route.fulfill({ json: { redirect_to: "http://127.0.0.1:50000/callback?code=c&state=s" } });
    });
    await page.route("http://127.0.0.1:50000/**", (route) => route.fulfill({ body: "app" }));
    await page.goto("/login/device");
    await expect(page.getByRole("heading", { name: "この PC を登録しますか？" })).toBeVisible();
    await expect(page.getByText("alice@example.com")).toBeVisible();
    await page.getByRole("button", { name: "この PC を登録する" }).click();
    await page.waitForURL("http://127.0.0.1:50000/callback?code=c&state=s");
    expect(answer).toEqual({ confirm_token: "t", approve: true });

    await page.goto("/login/device");
    await expect(page.getByRole("alert").filter({ hasText: "この画面は使えません" })).toBeVisible();
  });
});
