/// スライドエディタ砂箱バンドルのビルド（Task 11.2）。
///
/// GrapesJS＋ブリッジを **単一 self-contained HTML** に焼き込み、app-gateway の
/// 第3リスナ（apps オリジン）から配信する。外部リソース参照ゼロ
/// （CSP default-src 'none' で動く・エアギャップ配布可・PIT-33 と同型）。
///
/// 使い方: `pnpm build:editor-sandbox`（web/）。出力: editor-sandbox/dist/slide-editor.html

import { build } from "esbuild";
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { createHash } from "node:crypto";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));

const js = await build({
  entryPoints: [join(here, "src/main.ts")],
  bundle: true,
  minify: true,
  format: "iife",
  write: false,
  loader: { ".woff": "dataurl", ".woff2": "dataurl", ".svg": "dataurl" },
  logLevel: "warning",
});

const grapesCss = readFileSync(join(here, "../node_modules/grapesjs/dist/css/grapes.min.css"), "utf8");

// GrapesJS の UI アイコン（font-awesome 4）。CSP default-src 'none' で外部 CDN は
// 遮断されるため、woff2 を data URL に焼き込んで同梱する（エアギャップ配布可）。
const faDir = join(here, "../node_modules/font-awesome");
const faWoff2 = readFileSync(join(faDir, "fonts/fontawesome-webfont.woff2")).toString("base64");
// 元 CSS の @font-face（相対 URL のフォント参照）は外して data URL のものに置き換える
// （残すと CSP で遮断された取得がコンソールにエラーとして並ぶ）。
const faCss =
  readFileSync(join(faDir, "css/font-awesome.min.css"), "utf8").replace(/@font-face\{[^}]*\}/g, "") +
  `\n@font-face{font-family:'FontAwesome';src:url(data:font/woff2;base64,${faWoff2}) format('woff2');font-weight:normal;font-style:normal}`;

// エディタ chrome のスタイル。GrapesJS 既定のパネルは使わない（操作はアプリ側のツールバー）ので、
// キャンバスを全面に敷き、選択枠・要素ツールバー・ドロップ位置をアプリの配色に合わせる。
// 背景は透明にしてホスト（アプリ）の作業面の地をそのまま見せる。
const SHELL_CSS = `
  :root {
    --gjs-left-width: 0px; --gjs-canvas-top: 0px;
    --gjs-color-blue: #3b6cf6; --gjs-main-color: #ffffff; --gjs-primary-color: #1f2937;
    --gjs-secondary-color: #374151; --gjs-tertiary-color: #3b6cf6; --gjs-quaternary-color: #3b6cf6;
  }
  html, body { margin: 0; height: 100%; overflow: hidden; background: transparent;
    font-family: "Hiragino Sans", "Noto Sans JP", system-ui, sans-serif; }
  #gjs { height: 100%; border: 0; }
  .gjs-editor, .gjs-editor-cont { background: transparent; }
  .gjs-cv-canvas { width: 100%; height: 100%; top: 0; left: 0; background: transparent; }
  .gjs-frame-wrapper {
    box-shadow: 0 0 0 1px rgba(15, 23, 42, 0.06), 0 2px 4px rgba(15, 23, 42, 0.04), 0 12px 32px -8px rgba(15, 23, 42, 0.18);
    border-radius: 4px; overflow: hidden;
  }
  .gjs-highlighter { outline: 1.5px dashed rgba(59, 108, 246, 0.7); outline-offset: 3px; }
  .gjs-cv-canvas .gjs-highlighter-sel, .gjs-highlighter-sel { outline: 2px solid #3b6cf6; outline-offset: 3px; }
  /* 要素名のバッジは上の要素に重なり、種類はツールバーの「テキストの種類」が示すので出さない。 */
  .gjs-badge { display: none !important; }
  .gjs-toolbar { background: #1f2937; border-radius: 7px; padding: 2px; box-shadow: 0 4px 14px -4px rgba(0,0,0,.35); }
  .gjs-toolbar-item { width: 26px; height: 26px; padding: 5px; border-radius: 5px; box-sizing: border-box;
    display: inline-flex; align-items: center; justify-content: center; }
  .gjs-toolbar-item:hover { background: rgba(255, 255, 255, 0.14); }
  /* 項目の無いツールバー（複数選択用など）は地と余白だけが点として残るので出さない。 */
  .gjs-toolbar:not(:has(.gjs-toolbar-item)) { display: none !important; }
  .gjs-placeholder { border-color: transparent #3b6cf6 !important; }
  .gjs-placeholder-int { background-color: #3b6cf6 !important; }
  .gjs-rte-toolbar { display: none !important; }
  .gjs-resizer-h { border-color: #3b6cf6; border-radius: 2px; }
  /* 外からファイルを運んでいる間の受け口（落とせる所と、落とすと何が起きるかを示す）。 */
  .shiki-drop { position: fixed; inset: 6px; z-index: 100; pointer-events: none; display: none;
    align-items: center; justify-content: center; box-sizing: border-box;
    border: 2px dashed #3b6cf6; border-radius: 10px; background: rgba(59, 108, 246, 0.07); }
  .shiki-drop[data-on] { display: flex; }
  .shiki-drop > span { background: #1f2937; color: #fff; font-size: 13px; font-weight: 500; line-height: 1;
    padding: 9px 14px; border-radius: 999px; box-shadow: 0 6px 18px -6px rgba(0, 0, 0, 0.4); }
`;

const html = `<!doctype html>
<html lang="ja">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>shiki スライドエディタ</title>
<style>${faCss}</style>
<style>${grapesCss}</style>
<style>${SHELL_CSS}</style>
</head>
<body>
<div id="gjs"></div>
<script>${js.outputFiles[0].text}</script>
</body>
</html>
`;

mkdirSync(join(here, "dist"), { recursive: true });
const out = join(here, "dist/slide-editor.html");
writeFileSync(out, html);
const sha = createHash("sha256").update(html).digest("hex");
writeFileSync(join(here, "dist/slide-editor.sha256"), `${sha}\n`);
console.log(`built: ${out}\nsha256: ${sha}\nbytes: ${Buffer.byteLength(html)}`);
