// 見本から PowerPoint を作る機能を、Shiki の画面で、頼むところからファイルを開くところまで通して記録する。
//
// 使い方（起動と LLM の設定は README.md）:
//   node eval/pptx-template/run.mjs setup                見本・資料・スキルを置く（1 回だけ。流す前に固定する）
//   node eval/pptx-template/run.mjs run [件名] [回数]    課題を流す（省くと全部を 5 回ずつ）
//
// 記録は OUT（既定 eval/pptx-template/results/latest）に置く。1 回ごとに JSON・できた pptx・承認の画面の写真を残し、
// 失敗した回も消さない。採点は score.py。
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const { chromium } = createRequire(join(here, "../../web/package.json"))("@playwright/test");
const BASE = process.env.E2E_BASE_URL ?? "http://localhost:3000";
const OUT = process.env.OUT ?? join(here, "results/latest");
const CASES = JSON.parse(readFileSync(join(here, "cases.json"), "utf8"));
const PPTX = "application/vnd.openxmlformats-officedocument.presentationml.presentation";
const TIMEOUT = 300_000;

mkdirSync(OUT, { recursive: true });

async function login(browser, options = {}) {
  const context = await browser.newContext({ baseURL: BASE, locale: "ja-JP", viewport: { width: 1280, height: 1100 }, ...options });
  const page = await context.newPage();
  await page.goto("/login");
  await page.locator("#username").fill(process.env.E2E_USER ?? "alice");
  await page.locator("#password").fill(process.env.E2E_PASS ?? "password");
  await page.locator("#kc-login").click();
  await page.waitForURL((u) => !/^\/(login|auth\/|realms\/)/.test(u.pathname));
  return page;
}

async function api(page, method, path, data) {
  const csrf = (await page.context().cookies()).find((c) => c.name === "shiki_csrf")?.value ?? "";
  const res = await page.request.fetch(`/api${path}`, { method, data, headers: { "X-CSRF-Token": csrf } });
  if (!res.ok()) throw new Error(`${method} ${path} → ${res.status()} ${await res.text()}`);
  return res.status() === 204 ? null : res.json();
}

async function upload(page, parent, name, body, type) {
  const sha256 = createHash("sha256").update(body).digest("hex");
  const ticket = await api(page, "POST", "/files", {
    parent_id: parent, name, content_type: type, size: body.length, sha256, target_node_id: null, base_version: null,
  });
  const put = await page.request.put(ticket.upload_url, { headers: { "content-type": type }, data: body });
  if (!put.ok()) throw new Error(`presigned PUT → ${put.status()}`);
  return (await api(page, "POST", `/files/${ticket.upload_id}/finalize`)).id;
}

async function setup(browser) {
  const page = await login(browser);
  const stamp = new Date().toISOString().slice(0, 16).replace(/[-T:]/g, "");
  const folder = (await api(page, "POST", "/folders", { name: `見本の評価 ${stamp}`, parent_id: null })).id;
  const placed = {};
  for (const c of CASES) {
    const read = (dir, f) => readFileSync(join(here, dir, f));
    const template_id = await upload(page, folder, c.template.name, read("samples", c.template.file), PPTX);
    const data_id = await upload(page, folder, c.data.name, read("samples", c.data.file), "text/csv");
    const instructions = read("skills", c.skill.file).toString()
      .replaceAll("{{template_id}}", template_id).replaceAll("{{data_id}}", data_id);
    const skill = await api(page, "POST", "/skills", {
      name: c.skill.name, body: { description: c.skill.description, instructions },
    });
    placed[c.id] = { template_id, data_id, skill };
  }
  writeFileSync(join(OUT, "setup.json"), JSON.stringify(placed, null, 2));
  console.log("置きました:", Object.keys(placed).join(", "));
}

// 会話の記録から、道具の呼び出しと結果を時系列で取り出す。
function calls(messages) {
  const blocks = messages.flatMap((m) => (Array.isArray(m.content) ? m.content : (m.content?.blocks ?? [])));
  const results = new Map(blocks.filter((b) => b.type === "tool_result").map((b) => [b.tool_call_id ?? b.tool_use_id, b]));
  return blocks.filter((b) => b.type === "tool_call" || b.type === "tool_use").map((b) => {
    const r = results.get(b.id ?? b.tool_call_id);
    return { name: b.name, input: b.input, ok: r ? !(r.is_error ?? r.ok === false) : null, result: r?.content ?? null };
  });
}

// この回に使ったトークン（会話の題を付ける呼び出しも含む）。1 回ずつ順に流すので、時刻で区切れる。
function tokensSince(iso) {
  const sql = `SELECT coalesce(sum(prompt_tokens),0), coalesce(sum(completion_tokens),0), count(*), min(model), max(model) FROM llm_usage WHERE created_at >= '${iso}'`;
  try {
    const out = execFileSync("docker", ["exec", process.env.PG_CONTAINER ?? "shiki-postgres-1", "psql", "-U", "postgres", "-d", "shiki", "-Atc", sql]);
    const [input, output, requests, first, last] = out.toString().trim().split("|");
    return { input: Number(input), output: Number(output), requests: Number(requests), models: [...new Set([first, last])] };
  } catch {
    return null;
  }
}

async function runOnce(browser, c, n) {
  const id = `${c.id}-${n}`;
  const page = await login(browser);
  const record = { id, case: c.id, prompt: c.prompt, started_at: new Date().toISOString(), approvals: [], made: false };
  const begin = Date.now();
  try {
    await page.goto("/");
    await page.getByLabel("メッセージを入力").fill(c.prompt);
    await page.getByRole("button", { name: "送信" }).click();
    await page.waitForURL(/\/c\//, { timeout: 60_000 }).catch(() => {});
    const card = page.getByTestId("approval-card");
    const opened = page.getByTestId("document-ref-card");
    // 終わりは画面の見た目ではなく、確定した回答が会話の記録に入ったことで見る（回答の確定は最後に 1 回だけ書かれる）。
    const answered = async () => {
      const id = page.url().match(/\/c\/([0-9a-f-]+)/)?.[1];
      if (!id) return false;
      const got = await api(page, "GET", `/threads/${id}/messages`);
      const last = (got.messages ?? got.items ?? got).filter((m) => m.role === "assistant").at(-1);
      return Boolean(last?.content?.length);
    };
    while (Date.now() - begin < TIMEOUT) {
      if (await card.isVisible()) {
        const json = await card.locator("details pre").textContent();
        record.approvals.push({ after_ms: Date.now() - begin, content: JSON.parse(json) });
        await card.screenshot({ path: join(OUT, `${id}-approval-${record.approvals.length}.png`) });
        await card.getByRole("button", { name: "承認して続行" }).click();
        await card.waitFor({ state: "hidden", timeout: 60_000 });
      }
      if (await answered()) break;
      await page.waitForTimeout(1000);
    }
    await page.waitForTimeout(1500);
    record.elapsed_ms = Date.now() - begin;
    record.finished_at = new Date().toISOString();
    record.url = page.url();
    const thread = page.url().match(/\/c\/([0-9a-f-]+)/)?.[1];
    if (thread) {
      const got = await api(page, "GET", `/threads/${thread}/messages`);
      record.messages = got.messages ?? got.items ?? got;
      record.calls = calls(record.messages);
    }
    if (await opened.count()) {
      const href = await opened.last().getByRole("link").getAttribute("href");
      const node = href.split("/").pop();
      const { download_url, url } = await api(page, "GET", `/files/${node}/download-url`);
      const file = await page.request.get(download_url ?? url);
      writeFileSync(join(OUT, `${id}.pptx`), await file.body());
      record.made = true;
      record.node_id = node;
      await page.screenshot({ path: join(OUT, `${id}-done.png`) });
      await opened.last().getByRole("link").click();
      await page.waitForURL(/\/office\//);
      record.opened = await page.locator("iframe").first().waitFor({ timeout: 60_000 }).then(() => true, () => false);
    }
  } catch (e) {
    record.error = String(e);
    await page.screenshot({ path: join(OUT, `${id}-error.png`) }).catch(() => {});
  }
  record.tokens = tokensSince(record.started_at);
  writeFileSync(join(OUT, `${id}.json`), JSON.stringify(record, null, 2));
  const names = (record.calls ?? []).map((x) => `${x.name}${x.ok === false ? "✗" : ""}`).join(" ");
  console.log(id, record.made ? "できた" : "できなかった", `承認 ${record.approvals.length}`, `${Math.round((record.elapsed_ms ?? 0) / 1000)} 秒`, names, record.error ?? "");
  await page.context().close();
}

const [mode, only, times] = process.argv.slice(2);
const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH || undefined });
try {
  if (mode === "setup") await setup(browser);
  else if (mode === "run") {
    for (const c of CASES.filter((x) => !only || only === "all" || x.id === only)) {
      for (let n = 1; n <= Number(times ?? 5); n += 1) await runOnce(browser, c, n);
    }
  } else throw new Error("setup か run を指定してください");
} finally {
  await browser.close();
}
