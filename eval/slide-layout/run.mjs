/// 実際のモデルで、画面から頼むところから pptx を開くところまでを流し、回ごとの数字と成果物を残す。
///
///   node eval/slide-layout/run.mjs <出力先> [回数=3] [題材の id（カンマ区切り）] [--follow]
///
/// サーバーは `dev-up.sh` を実 LLM の設定で起動しておく（README）。`--follow` は同じ会話で「3枚目だけ直して」
/// 「テーマで作り直して」と続ける。トークン数と費用は開発用の DB の llm_usage から run ごとに引く。
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const requireWeb = createRequire(join(here, "../../web/package.json"));
const load = (name) => {
  try {
    return createRequire(import.meta.url)(name);
  } catch {
    return requireWeb(name);
  }
};
const { chromium } = load("playwright");
const JSZip = requireWeb("jszip");

const args = process.argv.slice(2).filter((a) => !a.startsWith("--"));
const follow = process.argv.includes("--follow");
const [out, times = "3", only] = args;
const BASE = process.env.E2E_BASE_URL ?? "http://localhost:3000";
const { cases, follow_ups } = JSON.parse(readFileSync(join(here, "cases.json"), "utf8"));
mkdirSync(out, { recursive: true });

function usage(thread) {
  const sql = `select coalesce(sum(u.prompt_tokens),0), coalesce(sum(u.cache_read_tokens),0), coalesce(sum(u.completion_tokens),0), count(*)
    from llm_usage u where split_part(u.idempotency_key, ':', 1) in (select run_id::text from generation_run where thread_id = '${thread}')`;
  const row = execFileSync("docker", ["exec", "shiki-postgres-1", "psql", "-U", "postgres", "-d", "shiki", "-At", "-F", ",", "-c", sql], {
    encoding: "utf8",
  });
  const [input, cached, output, llmCalls] = row.trim().split(",").map(Number);
  return { input, cached, output, llmCalls };
}

async function send(page, text) {
  await page.getByLabel("メッセージを入力").first().fill(text);
  await page.getByRole("button", { name: "送信" }).first().click();
}

/// 回答が終わるまで待ち、会話の全メッセージを返す。
async function settle(page, thread, turns) {
  const deadline = Date.now() + 15 * 60_000;
  for (;;) {
    const res = await page.request.get(`${BASE}/api/threads/${thread}/messages`);
    if (res.ok()) {
      const body = await res.json();
      const answers = body.messages.filter((m) => m.role === "assistant");
      const last = answers.at(-1);
      const busy = body.active_run_id;
      if (answers.length >= turns && !busy && last?.content.some((b) => b.type === "text")) return body.messages;
    }
    if (Date.now() > deadline) throw new Error("回答が終わらない");
    await page.waitForTimeout(2_000);
  }
}

async function exportPptx(page, file) {
  await page.getByTestId("slide-export").click();
  await page.getByTestId("slide-export-pptx").click();
  await page.getByTestId("slide-export-report").waitFor({ timeout: 90_000 });
  const report = await page.getByTestId("slide-export-report").innerText();
  const [download] = await Promise.all([page.waitForEvent("download"), page.getByTestId("slide-export-download").click()]);
  await download.saveAs(file);
  await page.keyboard.press("Escape");
  const zip = await JSZip.loadAsync(readFileSync(file));
  let texts = 0;
  let pictures = 0;
  let tables = 0;
  for (let n = 1; zip.file(`ppt/slides/slide${n}.xml`); n++) {
    const xml = await zip.file(`ppt/slides/slide${n}.xml`).async("string");
    texts += (xml.match(/<a:t>/g) ?? []).length;
    pictures += (xml.match(/<p:pic>/g) ?? []).length;
    tables += (xml.match(/<a:tbl>/g) ?? []).length;
  }
  return { rasterized: Number(report.match(/^(\d+)/)?.[1] ?? 0), texts, pictures, tables };
}

function summarize(messages) {
  const answer = messages.filter((m) => m.role === "assistant").at(-1);
  const calls = answer.content.filter((b) => b.type === "tool_call" && b.name === "save_slide");
  const results = new Map(answer.content.filter((b) => b.type === "tool_result").map((b) => [b.tool_call_id, b]));
  const failed = calls.map((c) => results.get(c.id)).filter((r) => r && !r.ok);
  const draft = answer.content.filter((b) => b.type === "slide_draft").at(-1)?.draft;
  return {
    draft,
    row: {
      calls: calls.length,
      layoutReturns: failed.filter((r) => r.content.includes("崩れが")).length,
      otherReturns: failed.filter((r) => !r.content.includes("崩れが")).map((r) => r.content.slice(0, 120)),
      issues: draft?.issues ?? [],
      reply: answer.content.filter((b) => b.type === "text").map((b) => b.text).join("").slice(0, 600),
    },
  };
}

const browser = await chromium.launch();

async function one(c, n) {
  const name = `${c.id}-${n}`;
  if (existsSync(join(out, `${name}.json`))) return;
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, acceptDownloads: true });
  const page = await context.newPage();
  const rows = [];
  try {
    await page.goto(`${BASE}/login`);
    await page.locator("#username").fill("alice");
    await page.locator("#password").fill("password");
    await page.locator("#kc-login").click();
    await page.waitForURL((u) => !/^\/(login|auth\/|realms\/)/.test(u.pathname), { timeout: 60_000 });
    await page.goto(`${BASE}/`);
    await page.getByLabel("メッセージを入力").first().waitFor({ timeout: 60_000 });
    const prompts = [c.prompt, ...(follow ? follow_ups : [])];
    let thread;
    let before = { input: 0, cached: 0, output: 0, llmCalls: 0 };
    for (const [turn, prompt] of prompts.entries()) {
      const label = turn ? `${name}-t${turn + 1}` : name;
      const start = Date.now();
      await send(page, prompt);
      await page.waitForURL((u) => /[0-9a-f-]{36}/.test(u.href), { timeout: 60_000 });
      thread ??= page.url().match(/[0-9a-f]{8}-[0-9a-f-]{27}/)[0];
      const messages = await settle(page, thread, turn + 1);
      const seconds = Math.round((Date.now() - start) / 1000);
      const { draft, row } = summarize(messages);
      const now = usage(thread);
      const spent = Object.fromEntries(Object.keys(now).map((k) => [k, now[k] - before[k]]));
      before = now;
      if (draft) writeFileSync(join(out, `${label}.slide`), draft.content);
      await page.waitForTimeout(3_000);
      await page.screenshot({ path: join(out, `${label}-screen.png`) });
      if (draft && !page.url().includes("/slides/draft")) {
        await page.getByTestId("slide-draft-card").last().getByRole("link").click();
        await page.waitForURL(/slides\/draft/, { timeout: 60_000 });
        await page.waitForTimeout(3_000);
      }
      const pptx = draft ? await exportPptx(page, join(out, `${label}.pptx`)) : null;
      // 下書きを作らずに答えた回も、そのまま 1 行として残す。
      rows.push({ name: label, draft: Boolean(draft), seconds, ...row, ...spent, pptx });
      console.log(JSON.stringify({ ...rows.at(-1), reply: undefined }));
    }
    writeFileSync(join(out, `${name}.json`), JSON.stringify({ thread, rows }, null, 2));
  } catch (e) {
    console.log(`${name}: 失敗 ${String(e).slice(0, 400)}`);
    await page.screenshot({ path: join(out, `${name}-error.png`) }).catch(() => {});
  } finally {
    await context.close();
  }
}

const jobs = cases
  .filter((c) => !only || only.split(",").includes(c.id))
  .flatMap((c) => Array.from({ length: Number(times) }, (_, i) => () => one(c, i + 1)));
const width = Number(process.env.PARALLEL ?? 3);
await Promise.all(
  Array.from({ length: width }, async () => {
    for (let job = jobs.shift(); job; job = jobs.shift()) await job();
  }),
);
await browser.close();
