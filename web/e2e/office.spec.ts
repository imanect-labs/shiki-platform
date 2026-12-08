import { expect, test } from "@playwright/test";

import { cleanupQueue, loginViaKeycloak, trackCreatedResources } from "./helpers";

// 画面から作ったもの（ドライブのトップのノート・スライド・文書・CSV・アップロードしたファイルなど）を、テストの後に
// 片付ける（BUG-126）。
const cleanup = cleanupQueue();
test.beforeEach(({ page }) => trackCreatedResources(page, cleanup));
test.afterEach(() => cleanup.run());

/// Office 統合（Task 11.5〜11.7）: Collabora コンテナが必要なため、標準 CI では skip し
/// `OFFICE_E2E=1`（office profile 相当のローカル環境）でのみ実行する。
/// 前提: api が SHIKI__OFFICE__ENABLED=true・Collabora が localhost:9980 で稼働。
test.skip(process.env.OFFICE_E2E !== "1", "OFFICE_E2E=1 のときのみ実行（Collabora が必要）");

test("新規ドキュメント→Collabora エディタが起動し文書が編集できる", async ({ page }) => {
  await loginViaKeycloak(page);
  await page.goto("/drive");

  // 新規作成 > ドキュメント → 同梱テンプレがアップロードされ /office/{id} へ遷移。
  await page.getByRole("button", { name: "新規作成" }).click();
  await page.getByTestId("new-document").click();
  await page.waitForURL(/\/office\//, { timeout: 30_000 });

  // Collabora iframe が読み込まれ、起動スピナーが消える。
  await expect(page.getByTestId("office-frame")).toBeVisible();
  await expect(page.getByText("エディタを起動しています…")).toBeHidden({ timeout: 60_000 });

  // Collabora のエディタ UI（メニューバー）が iframe 内に現れる＝WOPI CheckFileInfo/
  // GetFile が通っている。
  const frame = page.frameLocator('[data-testid="office-frame"]');
  await expect(frame.locator("#main-document-content, #document-container").first()).toBeVisible({
    timeout: 60_000,
  });
  // 文書ロード失敗（WOPI 不達等）時はスケルトンのまま Viewing に落ちるため、
  // 「Editing」モード表示まで確認して初めてロード成功とみなす（UserCanWrite の検証も兼ねる）。
  await expect(frame.getByText("Editing", { exact: true }).first()).toBeVisible({
    timeout: 60_000,
  });
  // Writer のルーラーが出ている（Collabora はブラウザでは既定で隠すので、起動時の
  // ui_defaults で出している・#995）。
  // 横と縦の 2 本が出るので、見えているものが 1 本以上あればよい（どちらが先でも落ちない）。
  await expect(frame.locator(".cool-ruler:visible").first()).toBeVisible();

  // コピー＆ペーストの前提: Collabora のオリジンにクリップボードの許可が委譲されている。
  // 委譲が無いと navigator.clipboard.write が拒否され、Ctrl+C でも右クリックのコピーでも
  // 「ショートカットを使って」の警告になる（iframe は src なしで form POST するため、allow の
  // 既定の許可先では Collabora に届かない）。
  const editorFrame = await (await page.getByTestId("office-frame").elementHandle())?.contentFrame();
  expect(editorFrame).toBeTruthy();
  const policy = await editorFrame!.evaluate(() => {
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

test("Office 未対応拡張子は開くと Collabora ではなくプレビューできない画面になる", async ({ page }) => {
  await loginViaKeycloak(page);
  await page.goto("/drive");
  // .bin をアップロードして開く → /office へは遷移しない。
  const name = `sample-${Date.now()}.bin`;
  await page.locator('input[type="file"][multiple]').setInputFiles({
    name,
    mimeType: "application/octet-stream",
    buffer: Buffer.from([0x00, 0x01, 0x02]),
  });
  await expect(page.getByText(name, { exact: true })).toBeVisible({ timeout: 20_000 });
  // アップロード直後は一覧の再描画で行が差し替わるため、検索で絞り込んでからクリックする。
  await page.getByPlaceholder("ドライブを検索").fill(name);
  await expect(page.getByText(name, { exact: true })).toBeVisible({ timeout: 20_000 });
  // 開くではダウンロードせず、「プレビューできません」の画面（ダウンロードボタン付き）を出す（#775）。
  // 画面と一緒にダウンロード（新規タブの presigned URL・download イベント）が走らないことも見る。
  const unexpected: string[] = [];
  page.on("popup", (p) => unexpected.push(`popup ${p.url()}`));
  page.on("download", (d) => unexpected.push(`download ${d.suggestedFilename()}`));
  // 検索の絞り込みで行が描き直される最中のクリックは空振りすることがあるので、ファイルの画面へ
  // 移るまでクリックをやり直す。
  await expect(async () => {
    if (/\/drive/.test(new URL(page.url()).pathname)) {
      await page.getByText(name, { exact: true }).click({ timeout: 2_000 });
    }
    await expect(page).toHaveURL(/\/file\//, { timeout: 2_000 });
  }).toPass({ timeout: 20_000 });
  await expect(page.getByTestId("file-no-preview")).toBeVisible({ timeout: 20_000 });
  await page.waitForTimeout(2_000);
  expect(unexpected).toEqual([]);
  expect(page.url()).not.toMatch(/\/office\//);
});
