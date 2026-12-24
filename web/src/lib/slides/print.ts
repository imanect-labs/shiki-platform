/// PDF 書き出し用の印刷文書（全スライドを 1 枚 = 1 ページ・design §4.8.3）。
///
/// 純粋な組み立てのみ。描画・印刷はスライド砂箱（apps オリジン）で行う — 本文は生 HTML なので、
/// アプリオリジンでは描画しない（PIT-40 の配置原則・pptx の計測と同じ）。
/// 描画の CSS は他の面と同じ単一定義（design.ts）を使い、印刷に要る分（用紙・改ページ）だけを足す。

import { centerAttr, colsChartAttr, colsChartFit, fitAttr, hbarAttr, hbarFit, narrowAttr, slideFit, statAttr, statFit, tableCenter, tableNarrow } from "./fit";
import { keepNumberPrefixes } from "./nobr";
import {
  ADAPTED_VARS,
  bgTextVars,
  escapeHtml,
  safeBackground,
  SLIDE_HEIGHT,
  SLIDE_WIDTH,
  slideChromeCss,
  slideChromeHtml,
  slideCss,
  type SlideChrome,
  type SlideTheme,
} from "./design";

/// 印刷文書に載せるスライド（形式の SlideData のうち描画に要るもの）。
export interface PrintSlide {
  html: string;
  bg?: Record<string, unknown> | null;
  hidden?: boolean;
}

/// スライド 1 枚のページ要素のクラス（本文のクラスとぶつからない名前・body 直下に限る）。
const PAGE = "body > .shiki-print-page";

/// 本文の id をページごとに分ける（全ページが 1 つの文書に入るため、SVG のグラデーションや
/// 矢印の `url(#id)` が別のスライドの定義を指さないように）。参照（`url(#id)`・`href="#id"`）も書き換える。
export function scopeIds(html: string, prefix: string, doc: Document = document): string {
  if (!html.includes("id=")) return html;
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  const ids = new Map<string, string>();
  for (const el of Array.from(tpl.content.querySelectorAll("[id]"))) {
    const id = el.getAttribute("id") ?? "";
    if (!id) continue;
    const scoped = ids.get(id) ?? `${prefix}-${id}`;
    ids.set(id, scoped);
    el.setAttribute("id", scoped);
  }
  if (ids.size === 0) return html;
  const ref = (id: string) => ids.get(id);
  for (const el of Array.from(tpl.content.querySelectorAll("*"))) {
    for (const attr of Array.from(el.attributes)) {
      const name = attr.name.toLowerCase();
      if ((name === "href" || name === "xlink:href") && attr.value.startsWith("#")) {
        const to = ref(attr.value.slice(1));
        if (to) el.setAttribute(attr.name, `#${to}`);
      } else if (attr.value.includes("url(")) {
        el.setAttribute(
          attr.name,
          attr.value.replace(/url\(\s*(['"]?)#([^'")\s]+)\1\s*\)/g, (m, q: string, id: string) => {
            const to = ref(id);
            return to ? `url(${q}#${to}${q})` : m;
          }),
        );
      }
    }
  }
  return tpl.innerHTML;
}

/// 印刷用の文書（全スライドを 1 ページずつ）。発表でスキップしたスライドは載せない（全部スキップなら全部・
/// プレゼンと同じ）。ページ番号はデッキ上の番号のまま。`sanitize` は描画面と同じサニタイザ（PIT-40 第2層）。
export function deckPrintDoc(
  deck: PrintSlide[],
  theme: SlideTheme,
  chrome: Omit<SlideChrome, "page">,
  title: string,
  sanitize: (html: string) => string,
  csp: string,
): string {
  const skip = deck.some((s) => !s.hidden);
  const pages = deck.flatMap((slide, i) => {
    if (skip && slide.hidden) return [];
    const page = i + 1;
    const html = scopeIds(sanitize(slide.html), `p${page}`);
    const bg = safeBackground(slide.bg);
    // 枠は自前で組んだ HTML（文言はエスケープ済み）なので、サニタイズの後ろに足す。
    const frame = slideChromeHtml(html, { ...chrome, page }, Boolean(bg));
    // 地の色は検証済みの色の値だけ（safeBackground）。CSS は全ページで 1 つにし、色と、その地で読める
    // 文字色（bgTextVars・色の値だけで組む）は変数で渡す。
    const vars = [`--page-bg: ${bg}`, bgTextVars(theme, bg)].filter(Boolean).join("; ");
    const fit = fitAttr(slideFit(html)) + statAttr(statFit(html)) + narrowAttr(tableNarrow(html)) + centerAttr(tableCenter(html)) + hbarAttr(hbarFit(html)) + colsChartAttr(colsChartFit(html));
    const attrs = bg ? ` class="shiki-print-page has-bg" style="${vars}"${fit}` : ` class="shiki-print-page"${fit}`;
    return [`<section${attrs}>${keepNumberPrefixes(html)}${frame}</section>`];
  });
  const css = [
    `
@page { size: ${SLIDE_WIDTH}px ${SLIDE_HEIGHT}px; margin: 0; }
html, body { margin: 0; padding: 0; background: #fff; }
* { -webkit-print-color-adjust: exact; print-color-adjust: exact; }
/* 1 枚 = 1 ページ。fixed の要素がページごとに繰り返されないよう、ページを包含ブロックにする。 */
${PAGE} { break-after: page; break-inside: avoid; contain: paint; }
${PAGE}:last-child { break-after: auto; }`,
    slideCss(`${PAGE}:not(.has-bg)`, theme),
    slideCss(`${PAGE}.has-bg`, theme, "var(--page-bg)"),
    slideChromeCss(`${PAGE} > .slide-chrome`, theme),
    // 枠は自分でテーマの変数を当て直すので、地のあるページではページの文字色を引き継がせる。
    `${PAGE}.has-bg > .slide-chrome { ${ADAPTED_VARS.map((v) => `${v}: inherit`).join("; ")}; }`,
  ];
  return `<!doctype html><html lang="ja"><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${csp}"><title>${escapeHtml(title)}</title><style>${css.join("")}</style></head><body>${pages.join("")}</body></html>`;
}
