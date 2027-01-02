/// 自由なデザインのスライドを実際のブラウザで描き、崩れを測って、サーバーの見積もりと比べる。
///
///   cargo run -q -p shiki-chat --example slide_layout_check -- templates deck.slide > slides.json
///   node eval/slide-layout/measure.mjs slides.json [画像を書くフォルダ]
///
/// 描画の CSS は画面と同じ `web/src/lib/slides/design.ts` を使う。ブラウザ側の判定は、行ごとの実際の矩形
/// （Range.getClientRects）から、外へのはみ出し・箱と面からのはみ出し・文字どうしの重なりを数える。
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const web = join(here, "../../web");
const fromWeb = createRequire(join(web, "package.json"));
const { build } = fromWeb("esbuild");
const load = (name) => {
  try {
    return createRequire(import.meta.url)(name);
  } catch {
    return fromWeb(name);
  }
};
const { chromium } = load("playwright");

const [input, shots] = process.argv.slice(2);
const slides = JSON.parse(readFileSync(input, "utf8")).filter((s) => s.design === "free");
const js = await build({
  stdin: {
    contents: `export { slideCss, resolveTheme } from "./design"; export { keepNumberPrefixes } from "./nobr";`,
    resolveDir: join(web, "src/lib/slides"),
  },
  bundle: true,
  write: false,
  format: "iife",
  globalName: "S",
});
const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1280, height: 720 } });
await page.setContent("<!doctype html><body></body>");
await page.addScriptTag({ content: js.outputFiles[0].text });
if (shots) mkdirSync(shots, { recursive: true });

/// ページの中で動く。文字のかたまり（ブロックの中の直の文字）ごとに、行の矩形を集めて崩れを返す。
function measure() {
  const blocks = new Map();
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  const inline = (el) => getComputedStyle(el).display.startsWith("inline") && el.parentElement !== document.body;
  let seq = 0;
  const order = new Map([...document.body.querySelectorAll("*")].map((el) => [el, seq++]));
  while (walker.nextNode()) {
    const node = walker.currentNode;
    if (!node.textContent.trim()) continue;
    let el = node.parentElement;
    const size = parseFloat(getComputedStyle(el).fontSize);
    while (inline(el)) el = el.parentElement;
    const range = document.createRange();
    range.selectNodeContents(node);
    const lines = blocks.get(el) ?? [];
    for (const r of range.getClientRects()) {
      if (r.width < 1) continue;
      // 行の箱ではなく、字の大きさぶんの高さで見る（見積もりと同じ決め方）。
      const mid = (r.top + r.bottom) / 2;
      lines.push({ x: r.left, r: r.right, y: mid - size / 2, b: mid + size / 2, size });
    }
    blocks.set(el, lines);
  }
  const text = (el) => el.textContent.trim().replace(/\s+/g, " ").slice(0, 18);
  const out = [];
  const list = [...blocks].filter(([, l]) => l.length);
  const painted = [...document.body.querySelectorAll("*")].filter((el) => {
    const s = getComputedStyle(el);
    const [, , , a = 1] = s.backgroundColor.match(/[\d.]+/g)?.map(Number) ?? [];
    return a > 0.03 || s.backgroundImage !== "none" || parseFloat(s.borderTopWidth) * parseFloat(s.borderLeftWidth) > 0;
  });
  for (const [el, lines] of list) {
    const over = Math.max(...lines.map((l) => Math.max(-l.x, l.r - 1280, -l.y, l.b - 720)));
    if (over > 2) out.push({ kind: "OutOfSlide", text: text(el), px: over });
    const head = lines[0];
    const card = painted
      .filter((p) => {
        const r = p.getBoundingClientRect();
        return (
          !el.contains(p) && order.get(p) < order.get(el) + (p.contains(el) ? 1 : 0) &&
          r.width * r.height < 1280 * 720 * 0.9 &&
          head.x >= r.left && head.x <= r.right && head.y >= r.top && (head.y + head.b) / 2 <= r.bottom
        ) || (p === el && (head.y + head.b) / 2 <= r.bottom);
      })
      .pop();
    if (card) {
      const r = card.getBoundingClientRect();
      const px = Math.max(...lines.map((l) => Math.max(l.b - r.bottom, l.r - r.right)));
      if (px > 3) out.push({ kind: "OutOfCard", text: text(el), px });
    }
    for (let box = el; box && box !== document.body; box = box.parentElement) {
      if (!box.style.height || getComputedStyle(box).display.includes("table")) continue;
      const r = box.getBoundingClientRect();
      const px = Math.max(...lines.map((l) => l.b - r.bottom));
      if (px > 3) out.push({ kind: "TooTall", text: text(el), px });
      break;
    }
  }
  list.forEach(([a, la], i) =>
    list.slice(i + 1).forEach(([b, lb]) => {
      let worst = 0;
      for (const p of la)
        for (const q of lb) {
          const w = Math.min(p.r, q.r) - Math.max(p.x, q.x);
          const h = Math.min(p.b, q.b) - Math.max(p.y, q.y);
          if (w > 4 && h > 0.5) worst = Math.max(worst, h);
        }
      if (worst) out.push({ kind: "Overlap", text: text(a), other: text(b), px: worst });
    }),
  );
  return { out, blocks: list.length };
}

const LAYOUT = ["OutOfSlide", "OutOfCard", "TooTall", "TooWide", "Overlap"];
const total = { slides: 0, both: 0, browserOnly: 0, serverOnly: 0, clean: 0 };
const rows = [];
for (const s of slides) {
  await page.evaluate(({ html, bg }) => {
    document.head.innerHTML = `<style>html{margin:0;overflow:hidden}${S.slideCss("body", S.resolveTheme(null), bg ?? undefined)}</style>`;
    document.documentElement.lang = "ja";
    document.body.innerHTML = S.keepNumberPrefixes(html);
  }, s);
  const { out } = await page.evaluate(measure);
  const guess = s.problems.filter((p) => LAYOUT.includes(p.kind));
  total.slides++;
  const key = out.length ? (guess.length ? "both" : "browserOnly") : guess.length ? "serverOnly" : "clean";
  total[key]++;
  const name = `${s.deck.split("/").pop().replace(/\.slide$/, "")}-${s.index}`;
  rows.push({ name, verdict: key, browser: out, server: s.problems });
  if (shots) await page.screenshot({ path: join(shots, `${name}.png`) });
}
await browser.close();
if (shots) writeFileSync(join(shots, "report.json"), JSON.stringify({ total, rows }, null, 2));
for (const r of rows) {
  if (r.verdict === "clean" && r.server.length === 0) continue;
  console.log(`\n${r.name}: ${r.verdict}`);
  for (const b of r.browser) console.log(`  ブラウザ ${b.kind} 「${b.text}」${b.other ? `×「${b.other}」` : ""} ${b.px.toFixed(0)}px`);
  for (const p of r.server) console.log(`  見積もり ${p.kind} ${p.detail}`);
}
console.log(`\n${JSON.stringify(total)}`);
