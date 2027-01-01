// 全部の状態を、画面を出さないブラウザ（Chromium。Windows の WebView2 と同じ系統）で描き、調べて、撮る。
// ネットワークには出ない（ファイルは、このスクリプトが返す）。窓は開かない。
//
//   PLAYWRIGHT_CORE=<playwright-core のフォルダ> [CHROMIUM=<実行ファイル>] \
//     node desktop/app/ui-tests/render.mjs <画像の出力先>
//
// playwright-core は、このリポジトリの依存には足していない。手元にあるもの（web/node_modules など）を指す。
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";

import { COMMANDS } from "../ui/screens/commands.js";
import { FIXTURES } from "../ui/screens/fixtures.js";
import { inspect } from "./inspect.mjs";
import { file } from "./serve.mjs";

const out = process.argv[2];
assert.ok(out && process.env.PLAYWRIGHT_CORE, "使い方は、このファイルの先頭を見る");
mkdirSync(out, { recursive: true });
const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_CORE);

const ORIGIN = "http://ui.invalid";
const SIZES = { wide: [1280, 860], setup: [520, 460], min: [400, 420] };
const THEMES = ["light", "dark"];
const problems = [];
const used = new Set();

const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM || undefined });

async function open([width, height], theme, motion = "no-preference") {
  const context = await browser.newContext({
    viewport: { width, height },
    colorScheme: theme,
    reducedMotion: motion,
    locale: "ja-JP",
    timezoneId: "Asia/Tokyo",
  });
  const page = await context.newPage();
  page.on("console", (message) => message.type() === "error" && problems.push(`console: ${message.text()}`));
  page.on("pageerror", (error) => problems.push(`error: ${error.message}`));
  await page.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (event) =>
      console.error(`CSP ${event.violatedDirective} ${event.blockedURI}`),
    );
  });
  await page.route("**/*", (route) => {
    const url = new URL(route.request().url());
    if (url.origin !== ORIGIN) {
      problems.push(`外への通信: ${url}`);
      return route.abort();
    }
    return route.fulfill(file(url.pathname));
  });
  return { context, page };
}

async function show(page, id) {
  await page.goto(`${ORIGIN}/screens/preview.html?state=${id}`);
  await page.locator("h1").waitFor();
}

let lowest = 21;
const statusBoxes = new Map();

for (const theme of THEMES) {
  for (const [size, viewport] of Object.entries(SIZES)) {
    const { context, page } = await open(viewport, theme);
    for (const { id, data } of FIXTURES) {
      await show(page, id);
      // 灯る紋と待ちの印が、落ち着いてから撮る。
      await page.evaluate(() => document.getAnimations().forEach((a) => a.effect.getTiming().iterations === 1 && a.finish()));
      const report = await page.evaluate(inspect);
      lowest = Math.min(lowest, report.lowest);
      for (const line of report.found) problems.push(`${id} ${size} ${theme}: ${line}`);

      for (const command of await page.locator("[data-command]").evaluateAll((all) => all.map((e) => e.dataset.command))) {
        used.add(`${data.screen}.${command}`);
        if (!(command in COMMANDS[data.screen].actions)) problems.push(`${id}: 一覧に無いコマンド ${command}`);
      }
      if (data.screen === "sync" && data.status) {
        const box = await page.locator(".status").boundingBox();
        const key = `${size} ${theme}`;
        const value = JSON.stringify([box.x, box.y, box.width, box.height]);
        if (!statusBoxes.has(key)) statusBoxes.set(key, value);
        else if (statusBoxes.get(key) !== value) problems.push(`${id} ${key}: 状態の枠が動く ${value}`);
      }
      const path = join(out, `chromium-${theme}-${size}-${id}.png`);
      // 撮る瞬間に動きが途中にならないように、撮る側でも終わらせる。
      await page.screenshot({ path, fullPage: true, animations: "disabled" });
    }
    await context.close();
  }
}

for (const [screen, { actions }] of Object.entries(COMMANDS)) {
  for (const command of Object.keys(actions)) {
    if (!used.has(`${screen}.${command}`)) problems.push(`どの状態にも出ないコマンド ${screen}.${command}`);
  }
}

// キーボードだけの操作。
{
  const { context, page } = await open(SIZES.min, "light");
  const log = () => page.evaluate(() => window.previewLog.map((entry) => entry.command));
  const focused = () =>
    page.evaluate(() => document.activeElement.dataset.command ?? document.activeElement.id ?? document.activeElement.tagName);

  for (const { id } of FIXTURES) {
    await show(page, id);
    const wanted = await page.evaluate(() => {
      const groups = new Set();
      return [...document.querySelectorAll("button, input")].filter((e) => {
        if (e.type !== "radio") return true;
        const first = !groups.has(e.name);
        groups.add(e.name);
        return first;
      }).length;
    });
    const reached = new Set();
    for (let i = 0; i < wanted + 2; i += 1) {
      await page.keyboard.press("Tab");
      const seen = await page.evaluate(() => {
        const e = document.activeElement;
        if (!e.matches("button, input")) return null;
        const ring = [e, e.nextElementSibling].some((n) => n && getComputedStyle(n).outlineStyle !== "none");
        return { key: [...document.querySelectorAll("button, input")].indexOf(e), ring };
      });
      if (!seen) continue;
      reached.add(seen.key);
      if (!seen.ring) problems.push(`${id}: フォーカスの輪が見えない（${seen.key} 番目の操作）`);
    }
    if (reached.size !== wanted) problems.push(`${id}: Tab で届く操作が ${reached.size}/${wanted}`);
  }

  await show(page, "link-confirm");
  assert.equal(await page.evaluate(() => document.activeElement.tagName), "H1");
  await page.keyboard.press("Enter");
  assert.deepEqual(await log(), [], "開いた直後の Enter では、つながない");
  await page.evaluate(() =>
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", isComposing: true, bubbles: true })),
  );
  assert.deepEqual(await log(), [], "変換中の Esc では、戻らない");
  await page.keyboard.press("Escape");
  assert.deepEqual(await log(), ["dismiss_link"]);

  await show(page, "link-switch");
  assert.equal(await focused(), "keep_current");
  await page.keyboard.press("Enter");
  assert.deepEqual(await log(), ["keep_current"]);

  await show(page, "manual-empty");
  assert.equal(await focused(), "address");
  await page.keyboard.type("shiki.example.com");
  await page.keyboard.press("Enter");
  assert.deepEqual(await page.evaluate(() => window.previewLog), [
    { command: "connect", args: { address: "shiki.example.com" } },
  ]);

  await show(page, "folder-choose");
  assert.equal(await page.locator("input[value=keep]").isChecked(), true);
  await page.locator("input[value=keep]").focus();
  await page.keyboard.press("ArrowDown");
  assert.equal(await page.locator("input[value=sync]").isChecked(), true);
  await page.locator("[data-command=pick_folder]").press("Enter");
  assert.deepEqual(await page.evaluate(() => window.previewLog), [{ command: "pick_folder", args: { use: "sync" } }]);

  await show(page, "folder-keep-read");
  assert.equal(await page.locator("input[value=read]").isChecked(), true);
  await page.locator("input[value=write]").check();
  assert.match(await page.locator("#access-note").textContent(), /毎回確認します/);

  await show(page, "sync-conflict");
  assert.equal(await page.locator("input[value=both]:checked").count(), 2);
  await page.locator("input[value=pc]").first().check();
  await page.locator("[data-command=resolve_conflicts]").click();
  assert.deepEqual(await page.evaluate(() => window.previewLog.at(-1).args), {
    choices: [
      { id: "c1", choice: "pc" },
      { id: "c2", choice: "both" },
    ],
  });

  // 状態が変わって描き直しても、選んだ丸とフォーカスは変わらず、状態を 1 回読み上げる。
  await show(page, "sync-conflict");
  await page.locator("input[value=pc]").first().check();
  await page.locator("input[value=pc]").first().focus();
  const redraw = (id) =>
    page.evaluate(async (next) => {
      const { mount } = await import("./mount.js");
      const { fixture } = await import("./fixtures.js");
      const data = structuredClone(fixture("sync-conflict").data);
      data.status = fixture(next).data.status;
      mount(document.getElementById("screen"), data, { run() {} });
      return {
        choice: document.querySelector("input[name=c1]:checked").value,
        focus: document.activeElement.value ?? document.activeElement.tagName,
        said: document.getElementById("announce").textContent,
      };
    }, id);
  const updated = await redraw("sync-offline");
  assert.deepEqual([updated.choice, updated.focus], ["pc", "pc"]);
  assert.match(updated.said, /届きません/);
  await page.locator("[data-focus=status-action]").focus();
  await redraw("sync-paused");
  assert.equal(
    await page.evaluate(() => document.activeElement.className.split(" ")[0]),
    "status",
    "別の操作に替わったら、フォーカスは操作ではなく状態の枠に置く（打った Enter が、違う操作にならないように）",
  );
  await redraw("sync-latest");
  await page.locator("[data-focus=status-action]").focus();
  await redraw("sync-syncing");
  assert.equal(await focused(), "pause_sync", "同じ操作のままなら、フォーカスは残る");

  // 外から来た名前は、文字として出る。
  await show(page, "sync-latest");
  const injected = await page.evaluate(async () => {
    const { mount } = await import("./mount.js");
    const { fixture } = await import("./fixtures.js");
    const data = structuredClone(fixture("sync-latest").data);
    data.sync_folders[0].name = '<img src="x" onerror="alert(1)">|a';
    mount(document.getElementById("screen"), data, { run() {} });
    return {
      images: document.querySelectorAll("img").length,
      shown: document.querySelector(".row-name").textContent,
    };
  });
  assert.deepEqual(injected, { images: 0, shown: '<img src="x" onerror="alert(1)">|a' });

  await page.goto(`${ORIGIN}/screens/dev.html`);
  assert.equal(await page.locator(".index a").count(), FIXTURES.length);
  const report = await page.evaluate(inspect);
  for (const line of report.found) problems.push(`dev: ${line}`);
  await page.screenshot({ path: join(out, "chromium-light-min-dev.png") });
  await context.close();
}

// 取り違えや二重の操作が起きないこと。1 件ごとに調べて、まとめて知らせる。
{
  const { context, page } = await open(SIZES.setup, "light");
  const log = () => page.evaluate(() => window.previewLog.map((entry) => entry.command));
  const check = (label, actual, expected) => {
    if (!isDeepStrictEqual(actual, expected)) problems.push(`${label}: ${JSON.stringify(actual)}`);
  };
  /** 操作しても画面が替わらない Host（本物は、応答があるまで同じ画面のまま）で描き直す。 */
  const render = (id, changes = {}) =>
    page.evaluate(
      async ([id, changes]) => {
        const { mount } = await import("./mount.js");
        const { fixture } = await import("./fixtures.js");
        window.sent = [];
        const data = { ...structuredClone(fixture(id).data), ...changes };
        mount(document.getElementById("screen"), data, { run: (command, args) => window.sent.push({ command, args }) });
      },
      [id, changes],
    );
  const sent = () => page.evaluate(() => window.sent.map((entry) => entry.command));

  for (const [id, command] of [
    ["link-confirm", "connect"],
    ["folder-sync", "start_sync"],
    ["folder-choose", "pick_folder"],
    ["manual-error", "connect"],
  ]) {
    await show(page, id);
    await render(id);
    await page.locator(`[data-command=${command}]`).dblclick();
    check(`${id}: 2 度押しは 1 回だけ送る`, await sent(), [command]);
  }

  // 2 度目の押下は、替わった画面の同じ場所にある操作にも届かない。
  await show(page, "sync-offline");
  await page.locator("[data-command=retry_sync]").dblclick();
  check("sync-offline: 2 度押しが次の操作に届かない", await log(), ["retry_sync"]);

  // 押したままの Enter で、次の画面の操作まで進まない。
  for (const [id, command] of [
    ["login-server", "reopen_login"],
    ["sync-offline", "retry_sync"],
  ]) {
    await show(page, id);
    await page.locator(`[data-command=${command}]`).focus();
    for (let i = 0; i < 3; i += 1) await page.keyboard.down("Enter");
    await page.keyboard.up("Enter");
    check(`${id}: 押したままの Enter`, await log(), [command]);
  }

  await show(page, "manual-empty");
  await page.keyboard.type("shiki.example.com");
  await page.keyboard.press("Escape");
  check("manual: 入れた文があるときの Esc", await log(), []);
  await show(page, "manual-empty");
  await page.keyboard.press("Escape");
  check("manual: 空のときの Esc", await log(), ["cancel_setup"]);

  // 書き込みがまだ無い版では、データがどうあっても、見せたとおりの「読むだけ」を送る。
  await show(page, "folder-keep-no-write");
  await render("folder-keep-no-write", { access: "write" });
  check("keep: 読むだけの説明", await page.locator("#access-note").textContent(), "ファイルは変えません。");
  await page.locator("[data-command=start_keep]").click();
  check("keep: 送る内容", await page.evaluate(() => window.sent[0].args), { access: "read" });

  // 種類の名前が同じ状態の間で替わっても、読み上げる。
  for (const [before, after] of [
    ["sync-bulk-delete", "sync-paused"],
    ["sync-permission", "sync-signed-out"],
  ]) {
    await show(page, before);
    await render(after);
    const said = await page.locator("#announce").textContent();
    check(`${before} から ${after}: 読み上げ`, said === (await page.locator(".status-text").textContent()), true);
  }

  await show(page, "sync-latest");
  await render("sync-latest", { status: null, sync_folders: [] });
  check("つなぐフォルダだけのとき", await page.locator(".status-title").textContent(), "同期するフォルダはまだありません");

  // 今日でない確認の時刻は、日付も出す。
  await show(page, "sync-offline");
  // 作り物のデータの日付は、調べる日と重なることがあるので、過去の日で描き直す。
  await render("sync-offline", { status: { kind: "offline", checked_at: "2020-03-05T09:41:00" } });
  check("offline: 日付", /3月5日/.test(await page.locator(".status-body").textContent()), true);
  await render("sync-offline", { status: { kind: "offline", checked_at: new Date().toISOString() } });
  check("offline: 今日は時刻だけ", /月/.test(await page.locator(".status-body").textContent()), false);

  await show(page, "sync-offline");
  check("offline: 届かないのに「最新」と出さない", await page.locator(".row-state", { hasText: "最新" }).count(), 0);
  await show(page, "sync-conflict");
  check("両方残すは、PC の名前が変わることを書く", /PC\sのファイルの名前を/.test(await page.locator(".option-note").first().textContent()), true);

  // 外から来た名前は、見出しの中でも、向きを変える文字が周りに及ばない。
  await show(page, "folder-keep-read");
  await render("folder-keep-read", { folder: { name: "a\u202eb", location: ["c"] } });
  check("見出しの名前", await page.locator("h1 bdi").count(), 1);

  // 開いたときにフォーカスを置く操作は、最小の窓でも全体が見える。
  await page.setViewportSize({ width: SIZES.min[0], height: SIZES.min[1] });
  await show(page, "link-switch");
  const cut = await page.evaluate(() => document.activeElement.getBoundingClientRect().bottom - innerHeight);
  check("link-switch: 最小の窓で、今のまま使うが隠れない", cut <= 0, true);

  // 強制カラーでも、選んでいるほうと進み具合が分かる。
  await page.emulateMedia({ forcedColors: "active" });
  await show(page, "folder-keep-write");
  // エミュレーションの計算値は作者の色のままなので、「色の置き換えを止めて、面を塗り分ける」ことを確かめる。
  const faces = await page
    .locator(".segmented span")
    .evaluateAll((all) => all.map((e) => [getComputedStyle(e).forcedColorAdjust, getComputedStyle(e).backgroundColor]));
  check("強制カラー: 選んでいるほうの面", [faces[1][0], faces[0][1] !== faces[1][1]], ["none", true]);
  await show(page, "sync-syncing");
  const bar = await page.locator("progress").evaluate((e) => getComputedStyle(e).forcedColorAdjust);
  check("強制カラー: 進み具合の帯", bar, "none");
  await context.close();
}

// 動きを減らす設定。
{
  const { context, page } = await open(SIZES.wide, "light", "reduce");
  for (const id of ["login-cloud", "first-cloud"]) {
    await show(page, id);
    const running = await page.evaluate(() => document.getAnimations().length);
    if (running !== 0) problems.push(`${id}: 動きを減らす設定で、動きが ${running} 件`);
  }
  await context.close();
}

await browser.close();
console.log(`状態 ${FIXTURES.length}、テーマ ${THEMES.length}、大きさ ${Object.keys(SIZES).length}`);
console.log(`一番低いコントラスト ${lowest.toFixed(2)}`);
if (problems.length > 0) {
  console.error([...new Set(problems)].join("\n"));
  process.exit(1);
}
console.log("OK");
