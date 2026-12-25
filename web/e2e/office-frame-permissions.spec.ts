import { expect, test } from "@playwright/test";

import { loginViaKeycloak } from "./helpers";

/// Office エディタの iframe が、Collabora にクリップボードの許可を委譲していること。
///
/// iframe は src を持たず form POST で Collabora を開く（トークンを URL に載せない）。`allow` の
/// 許可先を省くと既定は src 属性のオリジンになり、Collabora には届かない。届かないと
/// navigator.clipboard.write が拒否され、Ctrl+C でも右クリックのコピーでも Collabora が
/// 「ショートカットを使って」の警告を出してコピーできない。
///
/// Collabora 無しの標準 CI で回すため、編集セッションの API と Collabora の編集画面を差し替える
/// （実物の Collabora での確認は office.spec.ts・OFFICE_E2E=1）。
const STUB_ORIGIN = "http://office-stub.test:9980";

test("Office エディタの iframe は Collabora のオリジンにだけクリップボードを委譲する", async ({
  page,
  context,
}) => {
  await loginViaKeycloak(page);

  await context.route("**/office/sessions", (route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        action_url: `${STUB_ORIGIN}/browser/stub/cool.html?`,
        wopi_src: "http://shiki-server:8080/wopi/files/stub",
        access_token: "stub-token",
        access_token_ttl_ms: 600_000,
      }),
    }),
  );
  // form POST で開かれる編集画面。読み込み完了の目印だけを返す。
  await context.route(`${STUB_ORIGIN}/**`, (route) =>
    route.fulfill({
      status: 200,
      contentType: "text/html",
      body: '<!doctype html><title>stub</title><p id="stub-ready">stub</p>',
    }),
  );

  await page.goto("/office/00000000-0000-0000-0000-000000000000");
  const frameEl = page.getByTestId("office-frame");
  await expect(frameEl).toBeVisible({ timeout: 30_000 });
  // 許可先は Collabora のオリジンだけ（`*` で他のオリジンへ広げない）。
  await expect(frameEl).toHaveAttribute(
    "allow",
    `clipboard-read ${STUB_ORIGIN}; clipboard-write ${STUB_ORIGIN}`,
  );

  await expect(page.frameLocator('[data-testid="office-frame"]').locator("#stub-ready")).toBeVisible({
    timeout: 30_000,
  });
  const frame = await (await frameEl.elementHandle())?.contentFrame();
  expect(frame?.url()).toContain(STUB_ORIGIN);
  const policy = await frame!.evaluate(() => {
    const fp = (document as Document & {
      featurePolicy?: { allowsFeature(feature: string): boolean };
    }).featurePolicy;
    return {
      write: fp?.allowsFeature("clipboard-write"),
      read: fp?.allowsFeature("clipboard-read"),
    };
  });
  expect(policy).toEqual({ write: true, read: true });
});
