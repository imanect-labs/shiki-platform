// icon.icns の画像を、大きさごとに元の図（web/src/app/icon.svg と同じ 4 つの丸）から描き直す。
//
// `tauri icon` は 1024px の画像を縮めて作る。白い板の縁が画素の境目から外れてぼやけ、丸のまわりに縮小の縁取りが出て、
// Dock で荒れて見えた。使い方（playwright の入った場所で）: node make-icns.mjs icon.icns
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";

const { chromium } = createRequire(process.cwd() + "/")("playwright");
const PNG = Buffer.from([0x89, 0x50, 0x4e, 0x47]);
const file = process.argv[2];

/// Apple の型紙（1024px に対して板が 824px）に合わせ、板の縁を画素の境目にそろえる。
function icon(size) {
  const margin = Math.round((size * 100) / 1024);
  const side = size - margin * 2;
  const circles = [
    [21, 21, "#d48490"],
    [43, 21, "#4f9f77"],
    [43, 43, "#cf7e4b"],
    [21, 43, "#5b8dab"],
  ];
  const scale = side / 75;
  const dots = circles.map(
    ([x, y, color]) =>
      `<circle cx="${size / 2 + (x - 32) * scale}" cy="${size / 2 + (y - 32) * scale}" r="${8.6 * scale}" fill="${color}"/>`,
  );
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}">
    <rect x="${margin}" y="${margin}" width="${side}" height="${side}" rx="${side * 0.2245}" fill="#fff"/>${dots.join("")}</svg>`;
}

const browser = await chromium.launch();
async function draw(size) {
  const page = await browser.newPage({ viewport: { width: size, height: size } });
  await page.setContent(`<style>*{margin:0}svg{display:block}</style>${icon(size)}`);
  const png = await page.screenshot({ omitBackground: true });
  await page.close();
  return png;
}

// PNG の項目だけを差し替える。16px・32px の古い形式（is32・il32 と、その抜き型）は残す。
const old = readFileSync(file);
const blocks = [];
for (let at = 8; at < old.length; ) {
  const length = old.readUInt32BE(at + 4);
  let data = old.subarray(at + 8, at + length);
  if (data.subarray(0, 4).equals(PNG)) data = await draw(data.readUInt32BE(16));
  const head = Buffer.alloc(8);
  old.copy(head, 0, at, at + 4);
  head.writeUInt32BE(data.length + 8, 4);
  blocks.push(head, data);
  at += length;
}
await browser.close();
const body = Buffer.concat(blocks);
const head = Buffer.from("icns\0\0\0\0", "latin1");
head.writeUInt32BE(body.length + 8, 4);
writeFileSync(file, Buffer.concat([head, body]));
