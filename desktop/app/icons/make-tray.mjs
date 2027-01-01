// トレイのアイコン（tray.png・tray-template.png）を、元の図（web/src/app/icon.svg と同じ 4 つの丸）から描く。
// 小さく出るので、白い板を外して丸を大きくする。使い方（playwright の入った場所で）: node make-tray.mjs <icons のフォルダ>
import { createRequire } from "node:module";
import { join } from "node:path";

const { chromium } = createRequire(process.cwd() + "/")("playwright");
const COLORS = ["#d48490", "#4f9f77", "#5b8dab", "#cf7e4b"];

function icon(size, colors) {
  const radius = size * 0.2;
  const dots = colors.map((color, i) => {
    const [x, y] = [i % 2, Math.floor(i / 2)].map((n) => size * (n ? 0.74 : 0.26));
    return `<circle cx="${x}" cy="${y}" r="${radius}" fill="${color}"/>`;
  });
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}">${dots.join("")}</svg>`;
}

const browser = await chromium.launch();
for (const [name, size, colors] of [
  ["tray.png", 32, COLORS],
  // macOS は形だけを使い、メニューバーの明るさに合わせて塗る。
  ["tray-template.png", 36, COLORS.map(() => "#000")],
]) {
  const page = await browser.newPage({ viewport: { width: size, height: size } });
  await page.setContent(`<style>*{margin:0}svg{display:block}</style>${icon(size, colors)}`);
  await page.screenshot({ omitBackground: true, path: join(process.argv[2], name) });
  await page.close();
}
await browser.close();
