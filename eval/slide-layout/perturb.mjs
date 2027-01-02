/// 公式テンプレートを決まった乱数で崩し、検査の当たり外れを測るためのスライドを作る。
///
///   node eval/slide-layout/perturb.mjs slides.json > broken.slide
///
/// 1 枚につき 1 か所だけ、文を延ばす・字を大きくする・上へずらす・幅を狭める・文を縮める（崩れないはず）のどれかを掛ける。
import { readFileSync } from "node:fs";

let seed = 20270101;
const rnd = () => {
  seed = (seed * 1664525 + 1013904223) % 4294967296;
  return seed / 4294967296;
};
const px = (style, name, f) =>
  style.replace(new RegExp(`(^|;)${name}:(-?[\\d.]+)px`), (_, a, v) => `${a}${name}:${Math.round(f(Number(v)))}px`);
const CHANGES = [
  (style, text) => [style, text + text.slice(0, Math.ceil(text.length * (0.2 + rnd())))],
  (style, text) => [px(style, "font-size", (v) => v * (1.15 + rnd() * 0.5)), text],
  (style, text) => [px(style, "top", (v) => v - 15 - rnd() * 50), text],
  (style, text) => [px(style, "width", (v) => v * (0.5 + rnd() * 0.4)), text],
  (style, text) => [style, text.slice(0, Math.max(2, Math.ceil(text.length * 0.8)))],
];
const source = JSON.parse(readFileSync(process.argv[2], "utf8"));
const out = [];
for (let round = 0; round < 8; round++) {
  for (const s of source) {
    const found = [...s.html.matchAll(/<(p|h[123]) style="(position:absolute[^"]*)">([^<]{4,})<\/\1>/g)];
    if (!found.length) continue;
    const m = found[Math.floor(rnd() * found.length)];
    const [style, text] = CHANGES[Math.floor(rnd() * CHANGES.length)](m[2], m[3]);
    const html = `${s.html.slice(0, m.index)}<${m[1]} style="${style}">${text}</${m[1]}>${s.html.slice(m.index + m[0].length)}`;
    out.push({ id: `${out.length}`, html, bg: { color: s.bg } });
  }
}
console.log(JSON.stringify({ version: 1, slides: out }));
