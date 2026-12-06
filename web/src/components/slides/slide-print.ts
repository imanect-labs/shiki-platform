"use client";

/// PDF の書き出し（ブラウザの印刷・design §4.8.3）。
///
/// デッキ全体を 1 枚 = 1 ページ（1280×720）の印刷用文書に組み、隠し iframe で印刷ダイアログを開く。
/// 保存先に「PDF に保存」を選べば、文字が選べるベクタの PDF になる（サーバ側の変換は持たない）。
///
/// - 描画はスライドの他の面と同じ単一定義（lib/slides/design.ts）・同じサニタイズ・同じ CSP。
/// - iframe は `sandbox="allow-same-origin allow-modals"`: scripts は与えない（印刷を呼ぶのは親）。
///   allow-same-origin は親から印刷を呼び・読み込み完了を待つため。scripts が無いので文書側から親へは触れない。
/// - 発表でスキップしたスライドは載せない（全部スキップなら全部載せる・プレゼンと同じ）。
///   ページ番号はデッキ上の番号のまま。

import { sanitizeSlideHtml, SLIDE_CSP } from "@/components/slides/slide-frame";
import type { SlideData } from "@/lib/slides-api";
import {
  escapeHtml,
  safeBackground,
  SLIDE_HEIGHT,
  SLIDE_WIDTH,
  slideChromeCss,
  slideChromeHtml,
  slideCss,
  type SlideChrome,
  type SlideTheme,
} from "@/lib/slides/design";

/// 画像・書体の読み込みを待つ上限（壊れた画像で印刷が始まらないことを避ける）。
const READY_TIMEOUT_MS = 10_000;

/// 印刷用の文書（全スライドを 1 ページずつ）。
export function deckPrintDoc(
  deck: SlideData[],
  theme: SlideTheme,
  chrome: Omit<SlideChrome, "page">,
  title: string,
): string {
  const skip = deck.some((s) => !s.hidden);
  // 地を指定したスライドだけ、その地で組んだ CSS を個別に持つ（色面の上書きが変わるため）。
  const css = [slideCss(".page:not(.has-bg)", theme), slideChromeCss(".page > .slide-chrome", theme)];
  const pages = deck.flatMap((slide, i) => {
    if (skip && slide.hidden) return [];
    const page = i + 1;
    const html = sanitizeSlideHtml(slide.html);
    const bg = safeBackground(slide.bg);
    if (bg) css.push(slideCss(`.page.p${page}`, theme, bg));
    // 枠は自前で組んだ HTML（文言はエスケープ済み）なので、サニタイズの後ろに足す。
    const frame = slideChromeHtml(html, { ...chrome, page }, Boolean(bg));
    return [`<section class="page${bg ? ` has-bg p${page}` : ""}">${html}${frame}</section>`];
  });
  const base = `
@page { size: ${SLIDE_WIDTH}px ${SLIDE_HEIGHT}px; margin: 0; }
html, body { margin: 0; padding: 0; background: #fff; }
* { -webkit-print-color-adjust: exact; print-color-adjust: exact; }
.page { break-after: page; break-inside: avoid; }
.page:last-child { break-after: auto; }`;
  return `<!doctype html><html lang="ja"><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${SLIDE_CSP}"><title>${escapeHtml(title)}</title><style>${base}${css.join("")}</style></head><body>${pages.join("")}</body></html>`;
}

/// 開いている印刷用 iframe（続けて押されたら前のものを片付ける）。
let active: HTMLIFrameElement | null = null;

function remove(iframe: HTMLIFrameElement) {
  iframe.remove();
  if (active === iframe) active = null;
}

/// 画像と書体の読み込みを待つ（上限あり・失敗した画像は待たない）。
async function whenReady(doc: Document): Promise<void> {
  const images = Array.from(doc.images, (img) => img.decode().catch(() => undefined));
  const loaded = Promise.all([doc.fonts.ready, ...images]).then(() => undefined);
  await Promise.race([loaded, new Promise<void>((r) => window.setTimeout(r, READY_TIMEOUT_MS))]);
}

/// 印刷ダイアログを開く（ダイアログが開いたら解決する。閉じたら iframe を片付ける）。
export function printDeck(html: string, title: string): Promise<void> {
  if (active) remove(active);
  const iframe = document.createElement("iframe");
  iframe.setAttribute("sandbox", "allow-same-origin allow-modals");
  iframe.setAttribute("aria-hidden", "true");
  iframe.setAttribute("data-testid", "slide-print-frame");
  iframe.tabIndex = -1;
  iframe.title = `${title}（印刷用）`;
  iframe.style.cssText = `position:fixed;left:-99999px;top:0;width:${SLIDE_WIDTH}px;height:${SLIDE_HEIGHT}px;border:0;`;
  active = iframe;
  return new Promise((resolve, reject) => {
    iframe.addEventListener(
      "load",
      () => {
        const win = iframe.contentWindow;
        const doc = iframe.contentDocument;
        if (!win || !doc) {
          remove(iframe);
          reject(new Error("印刷の準備ができませんでした"));
          return;
        }
        void whenReady(doc).then(() => {
          if (active !== iframe) return resolve();
          // 印刷ダイアログを閉じた後に片付ける（ダイアログの表示中に消すとプレビューが壊れる）。
          win.addEventListener("afterprint", () => window.setTimeout(() => remove(iframe), 0), { once: true });
          try {
            // 印刷する文書を iframe の方にする（フォーカスが親のままだと親を印刷するブラウザがある）。
            win.focus();
            win.print();
            resolve();
          } catch (e) {
            remove(iframe);
            reject(e instanceof Error ? e : new Error(String(e)));
          }
        });
      },
      { once: true },
    );
    iframe.srcdoc = html;
    document.body.appendChild(iframe);
  });
}
