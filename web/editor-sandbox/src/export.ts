/// pptx エクスポート（Task 11.4・design §4.8.3・PIT-42）。
///
/// スライド HTML を**実ブラウザで計測**し、変換可能サブセット（テキスト/リスト/表/画像/
/// 図形ボックス/背景）を pptxgenjs の**ネイティブシェイプ**へ 1:1 変換する（PowerPoint で
/// 完全に再編集できる）。変換不能な要素（CSS transform・SVG・画像背景等）は**要素単位**で
/// PNG 化して埋め込む — スライド全体のラスタライズは契約違反（PIT-42）なのでしない。
///
/// 計測はビューア/エディタと同じ描画 CSS（src/lib/slides/design.ts の slideCss）・同じ
/// 1280×720 の論理キャンバスで行い、px→inch は /96、px→pt は ×0.75。書式は計算済み
/// スタイル（getComputedStyle）から読むので、テーマ・クラス・インライン style のどれで
/// 指定された見た目も同じ経路で写る。

import * as htmlToImage from "html-to-image";
import JSZip from "jszip";
import PptxGenJS from "pptxgenjs";

import {
  SLIDE_HEIGHT as H_PX,
  SLIDE_WIDTH as W_PX,
  safeBackground,
  slideChromeCss,
  slideChromeHtml,
  slideCss,
  type SlideChrome,
  type SlideTheme,
} from "../../src/lib/slides/design";
import { colsChartFit, hbarFit, slideFit, statFit, tableCenter, tableNarrow } from "../../src/lib/slides/fit";

const PX_PER_IN = 96;

/// エクスポート対象のスライド（親から受け取る形・Yjs 由来）。
export interface ExportSlide {
  id: string;
  html: string;
  notes: string;
  bg: Record<string, unknown> | null;
  /// 発表で飛ばす（pptx の非表示スライドにする）。
  hidden?: boolean;
}

/// 変換レポート（保存ダイアログで品質を可視化する・PIT-42）。
export interface ExportReport {
  slides: number;
  texts: number;
  tables: number;
  images: number;
  shapes: number;
  /// ネイティブ変換できず要素単位で画像化した数。
  rasterized: number;
}

const STAGE = "shiki-export-stage";

const px2in = (px: number) => px / PX_PER_IN;
/// CSS px → pt（96dpi: 1px = 0.75pt）。
const px2pt = (px: number) => Math.round(px * 0.75 * 10) / 10;

/// rgb()/rgba() → pptxgenjs の hex（"RRGGBB"）と透明度（0-100）。完全透明は null。
function parseColor(value: string): { hex: string; transparency: number } | null {
  const m = value.match(/rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)(?:\s*[,/]\s*([\d.]+%?))?\s*\)/);
  if (!m) {
    const h = value.trim().match(/^#([0-9a-fA-F]{6})$/);
    return h ? { hex: h[1].toUpperCase(), transparency: 0 } : null;
  }
  let alpha = 1;
  if (m[4] !== undefined) alpha = m[4].endsWith("%") ? parseFloat(m[4]) / 100 : Number(m[4]);
  if (alpha <= 0.01) return null;
  const hex = (n: string) => Math.round(Number(n)).toString(16).padStart(2, "0");
  return {
    hex: `${hex(m[1])}${hex(m[2])}${hex(m[3])}`.toUpperCase(),
    transparency: Math.round((1 - alpha) * 100),
  };
}

const cssColorToHex = (value: string) => parseColor(value)?.hex ?? null;

interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/// 要素の論理キャンバス内 rect（stage 相対・px）。
function rectOf(el: Element, stage: Element): Rect {
  const r = el.getBoundingClientRect();
  const s = stage.getBoundingClientRect();
  return { x: r.left - s.left, y: r.top - s.top, w: r.width, h: r.height };
}

/// パディング・枠線を除いた内容領域。
function contentRect(el: HTMLElement, stage: Element): Rect {
  const r = rectOf(el, stage);
  const cs = getComputedStyle(el);
  const l = (parseFloat(cs.paddingLeft) || 0) + (parseFloat(cs.borderLeftWidth) || 0);
  const t = (parseFloat(cs.paddingTop) || 0) + (parseFloat(cs.borderTopWidth) || 0);
  const ri = (parseFloat(cs.paddingRight) || 0) + (parseFloat(cs.borderRightWidth) || 0);
  const b = (parseFloat(cs.paddingBottom) || 0) + (parseFloat(cs.borderBottomWidth) || 0);
  return { x: r.x + l, y: r.y + t, w: Math.max(r.w - l - ri, 1), h: Math.max(r.h - t - b, 1) };
}

const box = (r: Rect) => ({ x: px2in(r.x), y: px2in(r.y), w: px2in(r.w), h: px2in(r.h) });

/// 画面に出ない要素（display:none・大きさ 0）。
function isHidden(el: HTMLElement): boolean {
  const cs = getComputedStyle(el);
  if (cs.display === "none" || cs.visibility === "hidden" || Number(cs.opacity) === 0) return true;
  const r = el.getBoundingClientRect();
  return r.width <= 0 || r.height <= 0;
}

/// ネイティブ変換できない（＝要素単位ラスタライズに落とす）要素か。
function needsRaster(el: HTMLElement, gradientAsBackground = false): boolean {
  const cs = getComputedStyle(el);
  if (cs.transform !== "none") return true;
  // グラデ/画像背景（スライド背景に写せた最上位の線形グラデーションは除く）。
  if (cs.backgroundImage !== "none" && el.tagName !== "IMG" && !gradientAsBackground) return true;
  if (cs.filter !== "none" || cs.clipPath !== "none") return true;
  if (el.tagName.toLowerCase() === "svg") return true;
  return false;
}

const BLOCK_DISPLAYS = new Set(["block", "flex", "grid", "list-item", "table", "flow-root", "inline-block", "inline-flex"]);

/// 子にブロック要素を含むか（含まなければ要素全体を 1 つのテキストボックスにできる）。
function hasBlockChild(el: HTMLElement): boolean {
  return Array.from(el.children).some(
    (c) => c instanceof SVGSVGElement || (c instanceof HTMLElement && isBlockLike(c)),
  );
}

/// 独立した矩形として扱う子か（ブロック・インラインブロック・画像・SVG）。
function isBlockLike(child: HTMLElement): boolean {
  if (child.tagName === "BR") return false;
  if (child.tagName === "IMG" || child.tagName.toLowerCase() === "svg") return true;
  return BLOCK_DISPLAYS.has(getComputedStyle(child).display);
}

function hasText(el: Element): boolean {
  return (el.textContent ?? "").trim().length > 0;
}

/// 計算済みスタイルから見出しか（書体名を見出し用にする）。
const isHeadingEl = (el: Element) => /^H[1-6]$/.test(el.tagName) || el.closest("h1,h2,h3,h4,h5,h6") !== null;

interface Ctx {
  pptx: PptxGenJS;
  slide: Slide;
  stage: HTMLElement;
  theme: SlideTheme;
  report: ExportReport;
  /// スライド背景の hex（同色の全面ボックスを図形にしない判定）。
  bgHex: string;
  /// 箇条書きの記号の色（このスライドで足した段落の順・書き出し後に XML へ焼く）。
  bullets: string[];
  /// スライド背景に写すグラデーション（表紙・章扉・締め・メッセージの地・書き出し後に XML へ焼く）。
  gradient: LinearGradient | null;
}

/// 線形グラデーション（CSS の角度と、位置 0〜100 の色の段）。
export interface LinearGradient {
  angle: number;
  stops: { pos: number; hex: string }[];
}

/// 計算値の `linear-gradient(118deg, rgb(…) 0%, rgb(…) 50%, …)` を読む。角度と各段の色・位置が
/// すべて読めるものだけ（それ以外は null＝従来どおり要素の画像化に回す）。
export function parseLinearGradient(value: string): LinearGradient | null {
  const m = /^linear-gradient\(\s*(-?[\d.]+)deg\s*,(.*)\)$/.exec(value.trim());
  if (!m) return null;
  const stops: LinearGradient["stops"] = [];
  const re = /(rgba?\([^)]*\))\s+([\d.]+)%/g;
  let rest = m[2];
  for (let g = re.exec(m[2]); g; g = re.exec(m[2])) {
    const c = parseColor(g[1]);
    if (!c || c.transparency > 0) return null;
    stops.push({ pos: Math.min(100, Math.max(0, Number(g[2]))), hex: c.hex });
    rest = rest.replace(g[0], "");
  }
  // 段として読めなかった中身（別の関数・色名など）が残っていれば読まない。
  if (stops.length < 2 || rest.replace(/[\s,]/g, "") !== "") return null;
  return { angle: Number(m[1]), stops };
}

/// グラデーションを OOXML のスライド背景（`<p:bg>`）にする。CSS の角度は「上向きが 0・時計回り」、
/// OOXML は「右向きが 0・時計回り」（6 万分の 1 度）なので 90 度ずらす。
export function gradientBackgroundXml(g: LinearGradient): string {
  const ang = Math.round((((g.angle - 90) % 360) + 360) % 360) * 60000;
  const gs = g.stops.map((s) => `<a:gs pos="${Math.round(s.pos * 1000)}"><a:srgbClr val="${s.hex}"/></a:gs>`).join("");
  return `<p:bg><p:bgPr><a:gradFill rotWithShape="1"><a:gsLst>${gs}</a:gsLst><a:lin ang="${ang}" scaled="0"/></a:gradFill><a:effectLst/></p:bgPr></p:bg>`;
}

type Slide = ReturnType<PptxGenJS["addSlide"]>;

/// インライン要素の入れ子をランへ展開する（色・太字・斜体・下線・取り消し線・大きさ・リンク）。
function textRuns(
  el: HTMLElement,
  ctx: Ctx,
  skip?: (child: HTMLElement) => boolean,
): PptxGenJS.TextProps[] {
  return inlineRuns([el], el, ctx, skip);
}

/// 行の折り返しを均す要素か（見出しなど・text-wrap: balance）。リード文・箇条・段組の段・横並びの手順の本文は除く: 幅いっぱいに
/// 数行続くので、ブラウザの行で改行を固定すると、pptx の字幅がわずかに広いだけで各行が折り返し直され、箱からあふれる。
/// これらは 1 つの段落のまま PowerPoint に折り返させる（行で分けると、折れ目の空白も落ちて語がつながる）。
function isBalanced(el: HTMLElement): boolean {
  if (el.classList.contains("lead") || el.tagName === "LI" || el.matches(".cols > div > p, .steps.row > .step > p, .steps.row > .step > div > p")) return false;
  const cs = getComputedStyle(el) as CSSStyleDeclaration & { textWrap?: string; textWrapStyle?: string };
  return cs.textWrapStyle === "balance" || (cs.textWrap ?? "").includes("balance");
}

/// 文節の区切りを保つためにブラウザの行で入れた改行（ラン → 折れ目で落とした空白）。枠に収まらないときは外す。
const phraseBreaks = new WeakMap<PptxGenJS.TextProps, string>();

const CJK_CHAR = /[\p{sc=Han}\p{sc=Hiragana}\p{sc=Katakana}\u3000-\u303f\uff01-\uff60ー]/u;
const LATIN_CHAR = /[A-Za-z0-9%]/;

/// 和文と欧文・数字の境目の数（LibreOffice は境目に和欧間の空きをブラウザより広く足し、行が延びる）。
function scriptJoints(text: string): number {
  const chars = [...text];
  let n = 0;
  for (let i = 1; i < chars.length; i += 1) {
    const [a, b] = [chars[i - 1], chars[i]];
    if ((CJK_CHAR.test(a) && LATIN_CHAR.test(b)) || (LATIN_CHAR.test(a) && CJK_CHAR.test(b))) n += 1;
  }
  return n;
}

/// ランを行に分けた字（行内改行・段落の終わりで分ける）。
function runLines(runs: PptxGenJS.TextProps[]): string[] {
  const lines: string[] = [];
  let cur: string | null = null;
  for (const run of runs) {
    if (run.options?.softBreakBefore && cur !== null) {
      lines.push(cur);
      cur = null;
    }
    if ((run.text ?? "") !== "" || cur !== null) cur = (cur ?? "") + (run.text ?? "");
    if (run.options?.breakLine && cur !== null) {
      lines.push(cur);
      cur = null;
    }
  }
  if (cur !== null) lines.push(cur);
  return lines.filter((l) => l.trim() !== "");
}

/// ノードの字のブラウザでの行（上から順・各行の左右の端、stage 相対）。
function browserLines(nodes: Node[], stage: Element, lineHeight: number): { left: number; right: number }[] {
  const s = stage.getBoundingClientRect();
  const range = document.createRange();
  const lines: { bottom: number; left: number; right: number }[] = [];
  for (const node of nodes) {
    range.selectNodeContents(node);
    for (const q of Array.from(range.getClientRects())) {
      if (q.width <= 0 || q.height <= 0) continue;
      // 行は字の下端で分ける（大きさの違う字の混ざる行でも下端はほぼそろう）。
      const line = lines.find((l) => Math.abs(l.bottom - q.bottom) < lineHeight * 0.5);
      if (line) {
        line.left = Math.min(line.left, q.left - s.left);
        line.right = Math.max(line.right, q.right - s.left);
      } else lines.push({ bottom: q.bottom, left: q.left - s.left, right: q.right - s.left });
    }
  }
  return lines.sort((a, b) => a.bottom - b.bottom);
}

/// ブラウザの行で入れた改行（文節の区切り）を残してよいか: 各行が書体の違い（字幅の差と和欧間の空き）で延びても、
/// 広げてよい範囲（`limit`）に収まるか。収まるなら、延びた行の字が占める左右の端（`left`・`right`）も返す（枠はそこまでだけ広げる）。
/// 収まらない行があると、その行だけ折り返し直されて 1〜2 字の行が挟まるので、呼び出し側は改行を外して 1 つの段落に戻し、
/// 枠も元の幅に戻して PowerPoint の折り返しに任せる（文節の区切りは失うが、行の数は崩れない）。
/// 外せる改行が無ければ null。両端揃えの行は改行の前で枠いっぱいに延ばされるので残さない。
function phraseLinesFit(
  runs: PptxGenJS.TextProps[],
  nodes: Node[],
  limit: { x: number; w: number },
  ctx: Ctx,
  el: HTMLElement,
): { fits: boolean; left: number; right: number } | null {
  if (!runs.some((run) => phraseBreaks.has(run))) return null;
  const cs = getComputedStyle(el);
  const fontSize = parseFloat(cs.fontSize) || 16;
  const { lh } = lineMetrics(el);
  const align = paragraphOptions(el).align;
  const texts = runLines(runs);
  const lines = browserLines(nodes, ctx.stage, lh);
  let left = Infinity;
  let right = -Infinity;
  for (const [i, line] of lines.entries()) {
    const need = (line.right - line.left) * PHRASE_WIDTH_SLACK + scriptJoints(texts[i] ?? "") * fontSize * PHRASE_JOINT_EM;
    const mid = (line.left + line.right) / 2;
    const [l, r] =
      align === "center" ? [mid - need / 2, mid + need / 2] : align === "right" ? [line.right - need, line.right] : [line.left, line.left + need];
    left = Math.min(left, l);
    right = Math.max(right, r);
  }
  const fits =
    align !== "justify" && lines.length > 0 && texts.length === lines.length && left >= limit.x - 0.5 && right <= limit.x + limit.w + 0.5;
  return { fits, left, right };
}

/// 要素そのものが地・枠線を持つなら、その枠線の内側の矩形（stage 相対）。字をその外へ出すと地からはみ出して見える。
function ownSurface(el: HTMLElement, stage: HTMLElement): { x: number; w: number } | null {
  const cs = getComputedStyle(el);
  const bl = parseFloat(cs.borderLeftWidth) || 0;
  const br = parseFloat(cs.borderRightWidth) || 0;
  if (parseColor(cs.backgroundColor) === null && cs.backgroundImage === "none" && bl + br <= 0) return null;
  const b = rectOf(el, stage);
  return { x: b.x + bl, w: b.w - bl - br };
}

/// ブラウザの行で入れた改行を外し、1 つの段落に戻す（折れ目で落とした空白は足し直し、行で分けた同じ書式のランは 1 つに戻す）。
function dropPhraseBreaks(runs: PptxGenJS.TextProps[]): void {
  // 前から順に戻す（前のランの改行を外してから比べないと、同じ書式でも結び付かない）。
  for (let i = 0; i < runs.length; i += 1) {
    const run = runs[i];
    if (!phraseBreaks.has(run)) continue;
    run.text = `${phraseBreaks.get(run) ?? ""}${run.text ?? ""}`;
    if (run.options) run.options.softBreakBefore = undefined;
    phraseBreaks.delete(run);
    const prev = runs[i - 1];
    if (prev && !prev.options?.breakLine && JSON.stringify(prev.options ?? {}) === JSON.stringify(run.options ?? {})) {
      prev.text = `${prev.text ?? ""}${run.text}`;
      runs.splice(i, 1);
      i -= 1;
    }
  }
}

/// 書体の違いで行が延びる分の見積もり（字幅の比と、和欧間の境目 1 つあたりの空き〔字の大きさ比〕）。
const PHRASE_WIDTH_SLACK = 1.03;
const PHRASE_JOINT_EM = 0.125;

/// テキストノードをブラウザの表示上の行ごとに分ける（`bottom` は直前のノードの最後の字の下端）。
/// 行は字の下端（ベースラインの近く）で分ける。上端で分けると、数値の後ろの小さな単位（上端が大きな数字より下がる）を
/// 次の行と取り違え、単位の前に改行が入って単位が数値の下へ落ちた。
function splitByLines(
  node: Text,
  tolerance: number,
  bottom: number | null,
): { parts: { text: string; newLine: boolean; sep: string }[]; lastBottom: number | null } {
  const text = node.data;
  const range = document.createRange();
  const parts: { text: string; newLine: boolean; sep: string }[] = [];
  let current = "";
  let newLine = false;
  // 行の折れ目で落とした空白（欧文の語の間）。改行をやめて 1 つの段落に戻すときに足し直す。
  let sep = "";
  let lastBottom = bottom;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (!/\s/.test(ch)) {
      range.setStart(node, i);
      range.setEnd(node, i + 1);
      const rect = range.getClientRects()[0];
      if (rect) {
        if (lastBottom !== null && rect.bottom > lastBottom + tolerance) {
          if (current.length > 0) parts.push({ text: current.replace(/\s+/g, " ").trimEnd(), newLine, sep });
          sep = /\s$/.test(current) ? " " : "";
          current = "";
          newLine = true;
        }
        lastBottom = rect.bottom;
      }
    }
    current += ch;
  }
  if (current.length > 0) {
    const collapsed = current.replace(/\s+/g, " ");
    parts.push({ text: newLine ? collapsed.trimStart() : collapsed, newLine, sep });
  }
  return { parts, lastBottom };
}

/// 等幅の書体（コード）。pptx では Office 標準の等幅書体にする。
const MONO_FONT = /monospace|mono\b|courier|consolas|menlo/i;

const PRE_WHITE_SPACE = new Set(["pre", "pre-wrap", "pre-line", "break-spaces"]);

/// 整形済みテキストを行に分ける（2 行目以降は行内改行）。タブは 4 字の空白にする
/// （PowerPoint のタブ位置は CSS の tab-size と一致しない）。pre-line は行内の空白だけ詰める。
function preLines(text: string, whiteSpace: string): { text: string; newLine: boolean }[] {
  return text.split("\n").map((line, i) => ({
    text: whiteSpace === "pre-line" ? line.replace(/[ \t]+/g, " ") : line.replace(/\t/g, "    "),
    newLine: i > 0,
  }));
}

/// 兄弟ノードの並び（テキストとインライン要素）をランへ展開する。
function inlineRuns(
  nodes: Node[],
  el: HTMLElement,
  ctx: Ctx,
  skip?: (child: HTMLElement) => boolean,
): PptxGenJS.TextProps[] {
  const runs: PptxGenJS.TextProps[] = [];
  // 整形済み（white-space: pre 系）のテキストから作ったラン。空白を詰めず、空行も残す。
  const preserved = new Set<PptxGenJS.TextProps>();
  // 折り返しを揃える要素（見出しの text-wrap: balance）は、ブラウザが折り返した位置で改行を
  // 入れる（文節で割る word-break: auto-phrase を PowerPoint は再現できず語の途中で割る）。
  const balanced = isBalanced(el);
  const keepLines = balanced || el.closest("td,th") === null;
  let lineBottom: number | null = null;
  const lineTol = (parseFloat(getComputedStyle(el).fontSize) || 16) * 0.5;
  const walk = (node: Node, href: string | null) => {
    if (node.nodeType === Node.TEXT_NODE) {
      const parent = node.parentElement ?? el;
      const cs = getComputedStyle(parent);
      const pre = PRE_WHITE_SPACE.has(cs.whiteSpace);
      const raw = node.textContent ?? "";
      const whole = pre ? raw : raw.replace(/\s+/g, " ");
      // 先頭と <br> の直後の空白だけのテキスト（HTML の改行・字下げ）は、行頭の空きになるので捨てる。
      if (whole.trim().length === 0 && !pre && (runs.length === 0 || runs[runs.length - 1].options?.breakLine)) return;
      const deco = cs.textDecorationLine;
      const weight = Number(cs.fontWeight) || 400;
      const color = parseColor(cs.color);
      const segments = keepLines && !pre ? splitByLines(node as Text, lineTol, lineBottom) : null;
      if (segments) lineBottom = segments.lastBottom;
      const parts = segments?.parts ?? (pre ? preLines(whole, cs.whiteSpace) : [{ text: whole, newLine: false }]);
      for (const seg of parts) {
        const run: PptxGenJS.TextProps = {
          text: seg.text,
          options: {
            softBreakBefore: seg.newLine || undefined,
            bold: weight >= 600,
            italic: cs.fontStyle === "italic",
            underline: deco.includes("underline") ? { style: "sng" } : undefined,
            strike: deco.includes("line-through") ? "sngStrike" : undefined,
            color: color?.hex,
            fontSize: px2pt(parseFloat(cs.fontSize)),
            fontFace: MONO_FONT.test(cs.fontFamily)
              ? "Consolas"
              : isHeadingEl(parent)
                ? ctx.theme.pptxHeading
                : ctx.theme.pptxBody,
            hyperlink: href ? { url: href } : undefined,
          },
        };
        runs.push(run);
        if (pre) preserved.add(run);
        if (seg.newLine && segments && !balanced) phraseBreaks.set(run, (seg as { sep?: string }).sep ?? "");
      }
      return;
    }
    if (!(node instanceof HTMLElement)) return;
    if (node !== el && skip?.(node)) return;
    if (getComputedStyle(node).display === "none") return;
    if (node.tagName === "BR") {
      runs.push({ text: "", options: { breakLine: true } });
      // <br> の後ろの字は改行済みなので、外せる改行（文節の区切り）として数えない（外すと <br> の改行まで消える）。
      lineBottom = null;
      return;
    }
    const a = node.tagName === "A" ? node.getAttribute("href") : null;
    const link = a && /^(https?:|mailto:)/i.test(a) ? a : href;
    node.childNodes.forEach((child) => walk(child, link));
  };
  // 祖先のリンクも引き継ぐ（a の中の一部だけを並びとして渡されたとき）。
  const inherited = el.closest("a")?.getAttribute("href") ?? null;
  const base = inherited && /^(https?:|mailto:)/i.test(inherited) ? inherited : null;
  for (const node of nodes) walk(node, base);
  // 先頭・末尾の空白を整える（HTML の整形用の改行が pptx の行頭に残らないように）。
  // 整形済みテキストは字下げが意味を持つので、先頭の改行 1 つ（<pre> 直後の改行は表示されない）と
  // 末尾の改行だけを落とす。
  while (runs.length > 0 && preserved.has(runs[0]) && runs[0].text === "") {
    runs.shift();
    if (runs[0]) runs[0].options = { ...runs[0].options, softBreakBefore: undefined };
  }
  while (runs.length > 0 && preserved.has(runs[runs.length - 1]) && runs[runs.length - 1].text === "") runs.pop();
  if (runs.length > 0) {
    const first = runs[0];
    if (!preserved.has(first)) first.text = (first.text ?? "").replace(/^\s+/, "");
    const last = runs[runs.length - 1];
    if (!preserved.has(last)) last.text = (last.text ?? "").replace(/\s+$/, "");
  }
  return runs.filter(
    (r) => (r.text ?? "").length > 0 || r.options?.breakLine || (preserved.has(r) && r.options?.softBreakBefore),
  );
}

/// CSS の行の高さ（px）と、行の高さのうち字面（約 1.2em）を超える分の半分（px）。
///
/// pptx の行間は「固定（pt）」で CSS の line-height と同じ値にする（倍率指定は書体ごとの既定の
/// 行の高さに掛かるため、和文書体では CSS より 1 割以上広がる）。固定の行間は余白を行の上に
/// まとめて置き、CSS は上下に半分ずつ置くので、枠をこの半分だけ上へずらすと字の位置が揃う。
function lineMetrics(el: HTMLElement): { lh: number; lead: number } {
  const cs = getComputedStyle(el);
  const fontSize = parseFloat(cs.fontSize) || 16;
  const lh = cs.lineHeight === "normal" ? fontSize * 1.2 : parseFloat(cs.lineHeight);
  return { lh, lead: Math.max(0, (lh - fontSize * 1.2) / 2) };
}

/// 段落の配置系オプション（揃え・行間・字間）。
function paragraphOptions(el: HTMLElement): PptxGenJS.TextPropsOptions {
  const cs = getComputedStyle(el);
  const { lh } = lineMetrics(el);
  const align = (["left", "center", "right", "justify"] as const).find((a) => a === cs.textAlign);
  const letter = parseFloat(cs.letterSpacing);
  return {
    align: align ?? (cs.textAlign === "start" ? "left" : cs.textAlign === "end" ? "right" : "left"),
    lineSpacing: px2pt(lh),
    charSpacing: Number.isFinite(letter) && letter !== 0 ? px2pt(letter) : undefined,
  };
}

/// 背景・枠線・角丸を図形として敷く。描いたら true。
function addBoxShape(el: HTMLElement, ctx: Ctx): boolean {
  const cs = getComputedStyle(el);
  const fill = parseColor(cs.backgroundColor);
  const r = rectOf(el, ctx.stage);
  if (r.w <= 0 || r.h <= 0) return false;
  const radius = parseFloat(cs.borderTopLeftRadius) || 0;
  const widths = [cs.borderTopWidth, cs.borderRightWidth, cs.borderBottomWidth, cs.borderLeftWidth].map(
    (v) => parseFloat(v) || 0,
  );
  const colors = [cs.borderTopColor, cs.borderRightColor, cs.borderBottomColor, cs.borderLeftColor].map(parseColor);
  const uniform = widths.every((w) => w === widths[0]) && colors.every((c) => c?.hex === colors[0]?.hex);
  // スライド背景と同色で全面を覆うだけのボックス（レイアウトの地）は図形にしない（PowerPoint で
  // 背景の上に掴める板ができて編集の邪魔になる）。
  const fullBleed = r.x <= 1 && r.y <= 1 && r.w >= W_PX - 2 && r.h >= H_PX - 2;
  const drawFill = fill && !(fullBleed && fill.hex === ctx.bgHex && fill.transparency === 0);
  let drew = false;
  if (drawFill || (uniform && widths[0] > 0 && colors[0])) {
    // 四辺とも破線の枠（見込みの棒など）は破線のまま写す。
    const styles = [cs.borderTopStyle, cs.borderRightStyle, cs.borderBottomStyle, cs.borderLeftStyle];
    const dashType = styles.every((v) => v === "dashed") ? ("dash" as const) : undefined;
    const line =
      uniform && widths[0] > 0 && colors[0]
        ? { color: colors[0].hex, width: px2pt(widths[0]), dashType }
        : { type: "none" as const };
    if (drawFill || line.color) {
      ctx.slide.addShape(radius > 0 ? ctx.pptx.ShapeType.roundRect : ctx.pptx.ShapeType.rect, {
        ...box(r),
        fill: drawFill && fill ? { color: fill.hex, transparency: fill.transparency } : { color: "FFFFFF", transparency: 100 },
        line: "color" in line ? line : { type: "none" },
        rectRadius: radius > 0 ? Math.min(px2in(radius), px2in(Math.min(r.w, r.h)) / 2) : undefined,
      });
      ctx.report.shapes += 1;
      drew = true;
    }
  }
  // 辺ごとに違う枠線（引用の左線・表の下罫など）は細い矩形で描く。
  if (!uniform) {
    const sides: [number, Rect][] = [
      [0, { x: r.x, y: r.y, w: r.w, h: widths[0] }],
      [1, { x: r.x + r.w - widths[1], y: r.y, w: widths[1], h: r.h }],
      [2, { x: r.x, y: r.y + r.h - widths[2], w: r.w, h: widths[2] }],
      [3, { x: r.x, y: r.y, w: widths[3], h: r.h }],
    ];
    for (const [i, rect] of sides) {
      const c = colors[i];
      if (widths[i] <= 0 || !c) continue;
      ctx.slide.addShape(ctx.pptx.ShapeType.rect, {
        ...box(rect),
        fill: { color: c.hex, transparency: c.transparency },
        line: { type: "none" },
      });
      ctx.report.shapes += 1;
      drew = true;
    }
  }
  return drew;
}

/// 要素か、その行の中の要素（インラインの子孫）に折り返さない指定（white-space: nowrap）があるか。
/// 段落の外のブロック（同じ親の別の段落など）は見ない（無関係な 1 行まで折り返さなくなる）。
function keepsOneLine(el: HTMLElement): boolean {
  if (getComputedStyle(el).whiteSpace === "nowrap") return true;
  const inLine = (parent: Element): boolean =>
    Array.from(parent.children).some((c) => {
      const cs = getComputedStyle(c);
      if (!cs.display.startsWith("inline")) return false;
      return cs.whiteSpace === "nowrap" || inLine(c);
    });
  return inLine(el);
}

/// テキストを内容領域に置く（背景・枠は addBoxShape が別に敷く）。
function addTextBlock(el: HTMLElement, ctx: Ctx) {
  placeText(textRuns(el, ctx), contentRect(el, ctx.stage), el, ctx, el === ctx.stage ? null : el.parentElement);
}

/// 約物を半角の字形（`font-feature-settings: "halt"`）で組んだ要素（中央寄せの言い切り・見出し）で、PowerPoint が全角で組む
/// 約物の分だけ足りなくなる幅（約物 1 つにつき半字）。PowerPoint は halt を写せないので、ブラウザの幅のままでは行の途中の
/// 「、」「・」の分だけ行があふれ、1 行増えた。
const HALVED_PUNCTUATION = /[、。，．・：；！？「」『』（）【】〔〕［］〈〉《》｛｝〝〟｟｠“”‘’]/gu;
function haltSlack(el: HTMLElement, fontSize: number): number {
  if (!getComputedStyle(el).fontFeatureSettings.includes("halt")) return 0;
  return (el.textContent?.match(HALVED_PUNCTUATION)?.length ?? 0) * fontSize * 0.5;
}

/// 1 行の字の矩形 `r` の左右に空いている幅。`container` の内容領域の端か、`r` と高さの重なる子（字の横に並ぶ図・値・
/// 隣の段）の手前まで。`r` と左右に重なる子（字そのもの・字を含む要素）は数えない。地か枠線のある箱（カードなど。スライド
/// 全面を覆うものは除く）では、内側の余白まで含める（箱の地の上なら字が余白にかかっても読める。カードの添え書きは
/// 内容領域いっぱいに組まれていて、内容領域だけでは書体差の分が足りなかった）。
function roomBeside(r: Rect, container: HTMLElement, stage: HTMLElement, edge = 0): { left: number; right: number } {
  const cs = getComputedStyle(container);
  const covers = coversStage(container, stage);
  const surface =
    (parseColor(cs.backgroundColor) !== null ||
      cs.backgroundImage !== "none" ||
      (parseFloat(cs.borderLeftWidth) || 0) + (parseFloat(cs.borderRightWidth) || 0) > 0) &&
    !covers;
  const b = rectOf(container, stage);
  const c = surface
    ? { x: b.x + (parseFloat(cs.borderLeftWidth) || 0), w: b.w - (parseFloat(cs.borderLeftWidth) || 0) - (parseFloat(cs.borderRightWidth) || 0) }
    : covers && edge > 0
      ? { x: edge, w: W_PX - edge * 2 }
      : contentRect(container, stage);
  let lo = c.x;
  let hi = c.x + c.w;
  const st = stage.getBoundingClientRect();
  const range = document.createRange();
  for (const child of Array.from(container.childNodes)) {
    // 横に並ぶもの: 要素（見えなくても場所を取る visibility:hidden のページ番号などを含む）と、地の文の字。
    let rects: DOMRect[];
    if (child instanceof HTMLElement || child instanceof SVGElement) {
      if (getComputedStyle(child).display === "none") continue;
      rects = [child.getBoundingClientRect()];
    } else if (child.nodeType === Node.TEXT_NODE && child.textContent?.trim()) {
      range.selectNodeContents(child);
      rects = Array.from(range.getClientRects());
    } else continue;
    for (const q of rects) {
      const s = { x: q.left - st.left, y: q.top - st.top, w: q.width, h: q.height };
      if (s.w <= 0 || s.h <= 0 || s.y >= r.y + r.h || s.y + s.h <= r.y) continue;
      if (s.x >= r.x + r.w - 1) hi = Math.min(hi, s.x);
      else if (s.x + s.w <= r.x + 1) lo = Math.max(lo, s.x + s.w);
    }
  }
  return { left: Math.max(0, r.x - lo), right: Math.max(0, hi - (r.x + r.w)) };
}

/// 要素の字がブラウザで 1 行に収まっているなら、その行の字面の矩形（stage 相対）。2 行以上・字が無いなら null。
/// 箱が字より高い要素（数値カードの添え書きは段の間で高さをそろえる最小の高さを持つ）でも、字の行で 1 行かを決める。
function singleLineRect(el: HTMLElement, stage: Element, lineHeight: number): Rect | null {
  const range = document.createRange();
  range.selectNodeContents(el);
  const rects = Array.from(range.getClientRects()).filter((q) => q.width > 0 && q.height > 0);
  if (rects.length === 0) return null;
  const top = Math.max(...rects.map((q) => q.top));
  const bottom = Math.min(...rects.map((q) => q.bottom));
  // 同じ行の字（大きさの違うインラインを含む）は、高さの範囲が互いに重なり、上端の差が行送りより十分小さい。
  // 次の行の字は上端が行送り 1 つ分下がる（行送りの詰まった見出しでは、字面の高さの範囲は前の行と重なる）。
  if (top >= bottom || top - Math.min(...rects.map((q) => q.top)) >= lineHeight * 0.75) return null;
  const s = stage.getBoundingClientRect();
  const left = Math.min(...rects.map((q) => q.left));
  const right = Math.max(...rects.map((q) => q.right));
  const y0 = Math.min(...rects.map((q) => q.top));
  const y1 = Math.max(...rects.map((q) => q.bottom));
  return { x: left - s.left, y: y0 - s.top, w: right - left, h: y1 - y0 };
}

/// 折り返さずに置く短いラベルの字数（空白を除く）。時期・単位付きの値・章番号などで、書体差で幅が足りなくなっても、はみ出す幅は
/// 字の幅の 1 割ほどで済む。折り返すと「2027年2｜月」「0｜2」のように語の途中で割れて、下の要素に重なる。
const SHORT_LABEL_CHARS = 8;

/// ランを矩形 `r` に置く（揃え・行間は段落の要素 `el` の計算済みスタイルに従う）。`container` は 1 行の字の枠を広げてよい範囲の
/// 要素（字の要素の親か、インラインの並びを持つ要素）。
function placeText(
  runs: PptxGenJS.TextProps[],
  r: Rect,
  el: HTMLElement,
  ctx: Ctx,
  container: HTMLElement | null,
  nodes: Node[] = [el],
) {
  if (runs.length === 0) return;
  const cs = getComputedStyle(el);
  const fontSize = parseFloat(cs.fontSize) || 16;
  const lh = cs.lineHeight === "normal" ? fontSize * 1.2 : parseFloat(cs.lineHeight);
  const halt = haltSlack(el, fontSize);
  // 箱が字より高くても字が 1 行なら 1 行として置く（インラインの並びの `r` は並びの字の矩形なので、要素の箱のときだけ測る）。
  const line = r.h > lh * 1.3 && container !== el ? singleLineRect(el, ctx.stage, lh) : null;
  if (r.h <= lh * 1.3 || line) {
    // 1 行だけの要素: 行送りを指定せず（PowerPoint の行送りは行の上に足されて文字が下へずれる）、
    // 枠を CSS の行ボックスの中の字面の高さに合わせて上揃えで置く。書体差で折り返しても下へ
    // 伸びるだけで上の要素に重ならない。横幅は書体差の分だけ余裕を持たせ、揃えの側へ広げる。
    // 余裕は、揃えの側ごとに字の幅の 8%（48px まで）と横に空いている幅（親の内容領域の端・横に並ぶ要素の手前まで）の
    // 広い方（中央揃えは左右の空きの狭い方を両側に取る）。
    // 8% だけでは「9:40」のような短い字で数 px しかなく、Yu Gothic の無い環境（代わりの書体・和欧間の空き）で折れた。
    const natural = fontSize * 1.2;
    // 字の行の高さの帯（箱が字より高いときは、字面の中ほどを中心にした行の高さ）の中ほどに置く。
    const band = line ? { y: line.y + line.h / 2 - lh / 2, h: lh } : { y: r.y, h: r.h };
    const y = band.y + Math.max(0, (band.h - natural) / 2);
    const align = paragraphOptions(el).align;
    const slack = Math.min(r.w * 0.08, 48) + halt;
    const room = container ? roomBeside(r, container, ctx.stage) : { left: 0, right: 0 };
    // 中央揃えはスライドの端で片側だけ切ると字の中心がずれるので、両側を同じ幅に収める。
    const centered = Math.min(Math.max(slack / 2, Math.min(room.left, room.right)), r.x, W_PX - r.x - r.w);
    const before = align === "center" ? Math.max(0, centered) : align === "right" ? Math.max(slack, room.left) : 0;
    const after = align === "center" ? before : align === "right" ? 0 : Math.max(slack, room.right);
    const left = Math.max(0, r.x - before);
    const right = Math.min(W_PX, r.x + r.w + after);
    // 1 行の要素に改行は要らない（ブラウザの行の見分けが付かない字の並びでも、1 行のまま置く）。
    dropPhraseBreaks(runs);
    ctx.slide.addText(runs, {
      ...box({ x: left, y, w: right - left, h: natural }),
      ...paragraphOptions(el),
      lineSpacing: undefined,
      valign: "top",
      margin: 0,
      fit: "none",
      // 折り返さない指定（数値の単位など）を含む 1 行と短いラベルは、書体差で幅が足りなくても PowerPoint でも
      // 折り返さない（「万円」が「万」と「円」に割れていた）。
      wrap: !keepsOneLine(el) && [...runs.map((run) => run.text ?? "").join("").replace(/\s/gu, "")].length > SHORT_LABEL_CHARS,
    });
  } else {
    const { lead } = lineMetrics(el);
    // 約物を半角で組んだ要素は、その分を揃えの側へ広げる（改行はブラウザの行で入れてあるので、広げても折り返しは変わらない）。
    // スライドの外へは広げない（約物を詰めない要素の箱はこれまでどおり）。
    const align = halt > 0 ? paragraphOptions(el).align : undefined;
    const before = align === "center" ? halt / 2 : align === "right" ? halt : 0;
    const room = container ? roomBeside(r, container, ctx.stage, 24) : { left: 0, right: 0 };
    const al = paragraphOptions(el).align;
    const side = Math.min(room.left, room.right, r.x, W_PX - r.x - r.w);
    const x0 = halt > 0 ? Math.min(r.x, Math.max(0, r.x - before)) : r.x;
    const right0 = r.x + r.w + 2 + (halt > 0 ? Math.max(0, Math.min(W_PX - (r.x + r.w + 2), halt - before)) : 0);
    const x = al === "center" ? Math.min(x0, r.x - side) : al === "right" ? Math.min(x0, Math.max(0, r.x - room.left)) : x0;
    const right = al === "center" ? Math.max(right0, r.x + r.w + side) : al === "right" ? right0 : Math.max(right0, Math.min(W_PX, r.x + r.w + room.right));
    // 改行を画面の行で固定するときだけ、延びた行の字が届く所まで枠を広げる（横の空き・要素そのものの地の内側まで）。
    // 改行を外したら元の幅で折り返させ、行が画面より長くならないようにする。
    const own = ownSurface(el, ctx.stage);
    const lo = own ? Math.max(x, Math.min(x0, own.x)) : x;
    const hi = own ? Math.min(right, Math.max(right0, own.x + own.w)) : right;
    const fit = phraseLinesFit(runs, nodes, { x: lo, w: hi - lo }, ctx, el);
    if (!fit?.fits) dropPhraseBreaks(runs);
    let fx = x0;
    let fr = right0;
    if (fit?.fits) {
      if (al === "center") {
        // 中央揃えは字の中心を動かさないよう、左右に同じだけ広げる。
        const mid = (x0 + right0) / 2;
        const half = Math.max(mid - x0, mid - fit.left, fit.right - mid);
        fx = mid - half;
        fr = mid + half;
      } else if (al === "right") fx = Math.min(x0, fit.left);
      else fr = Math.max(right0, fit.right);
    }
    const fw = fr - fx;
    ctx.slide.addText(runs, {
      ...box({ x: fx, y: r.y - lead, w: fw, h: r.h + lead }),
      ...paragraphOptions(el),
      valign: "top",
      margin: 0,
      fit: "none",
      wrap: true,
    });
  }
  ctx.report.texts += 1;
}

const PPTX_MIME = "application/vnd.openxmlformats-officedocument.presentationml.presentation";
const BULLET_SIZE = '<a:buSzPct val="100000"/>';

/// 段落の途中に紛れた `<a:pPr>` を取り除く。
///
/// pptxgenjs は段落内の 2 つ目以降のランの前にも `<a:pPr indent="0" marL="0"><a:buNone/></a:pPr>`
/// を書く（OOXML では pPr は段落の先頭にだけ置ける）。PowerPoint は読み飛ばすが LibreOffice などは
/// 段落の設定として適用し、太字を含む項目・項目内の改行で箇条書きの記号と字下げが消える。
export function stripStrayParagraphProps(xml: string): string {
  return xml.replace(/<a:pPr\b[^>]*?(?:\/>|>.*?<\/a:pPr>)/gs, (m, offset: number, all: string) =>
    all.endsWith("<a:p>", offset) ? m : "",
  );
}

/// 箇条書きの記号に色を付ける（pptxgenjs は記号の色を指定できず本文の色になる）。
///
/// 各スライドの XML で記号の宣言（`<a:buSzPct>`）は段落を足した順に並ぶので、その手前に
/// `<a:buClr>`（OOXML の並び順で buSzPct より前）を順に差し込む。数が合わないスライドは
/// 触らない（色が本文色に戻るだけで、壊れたファイルは作らない）。
function colorBullets(xml: string, colors: string[]): string {
  const parts = xml.split(BULLET_SIZE);
  if (colors.length === 0 || parts.length - 1 !== colors.length) return xml;
  return parts.reduce(
    (acc, part, j) =>
      j === 0 ? part : `${acc}<a:buClr><a:srgbClr val="${colors[j - 1]}"/></a:buClr>${BULLET_SIZE}${part}`,
    "",
  );
}

/// pptxgenjs の書き出しをスライドの XML 単位で整える（段落途中の pPr の除去・記号の色）。
async function fixupSlides(raw: ArrayBuffer, colors: string[][], gradients: (LinearGradient | null)[]): Promise<Blob> {
  const zip = await JSZip.loadAsync(raw);
  for (const [i, list] of colors.entries()) {
    const path = `ppt/slides/slide${i + 1}.xml`;
    const file = zip.file(path);
    if (!file) continue;
    const xml = await file.async("string");
    // 黒丸は本文と同じ大きさだと CSS の記号（小さめの丸）より目立つので縮める。
    const fixed = colorBullets(stripStrayParagraphProps(xml), list).replaceAll(
      `${BULLET_SIZE}<a:buChar char="&#x25CF;"/>`,
      '<a:buSzPct val="65000"/><a:buChar char="&#x25CF;"/>',
    );
    const gradient = gradients[i];
    const out = gradient ? fixed.replace(/<p:bg>[\s\S]*?<\/p:bg>/, gradientBackgroundXml(gradient)) : fixed;
    if (out !== xml) zip.file(path, out);
  }
  return zip.generateAsync({ type: "blob", mimeType: PPTX_MIME, compression: "DEFLATE" });
}

/// リスト（ul/ol・入れ子は字下げレベル）を箇条書きのネイティブテキストとして追加する。
function addListBlock(el: HTMLElement, ctx: Ctx) {
  const r = rectOf(el, ctx.stage);
  if (r.w <= 0 || r.h <= 0) return;
  const room = el.parentElement && el !== ctx.stage ? roomBeside(r, el.parentElement, ctx.stage, 24) : { left: 0, right: 0 };
  const own = ownSurface(el, ctx.stage);
  const wideRight = Math.min(r.x + Math.max(r.w + 2, Math.min(W_PX - r.x, r.w + room.right)), own ? Math.max(r.x + r.w + 2, own.x + own.w) : W_PX);
  const wide = { x: r.x, w: wideRight - r.x };
  const items: { li: HTMLElement; inline: PptxGenJS.TextProps[]; first: PptxGenJS.TextPropsOptions }[] = [];
  const visit = (list: HTMLElement, level: number) => {
    const ordered = list.tagName === "OL";
    for (const li of Array.from(list.children)) {
      if (!(li instanceof HTMLElement) || li.tagName !== "LI") continue;
      const nested = Array.from(li.children).filter(
        (c): c is HTMLElement => c instanceof HTMLElement && (c.tagName === "UL" || c.tagName === "OL"),
      );
      // 入れ子のリストを除いた li 本文だけをランにする（入れ子は次のレベルの段落になる）。
      const runs = textRuns(li, ctx, (c) => c.tagName === "UL" || c.tagName === "OL");
      const cs = getComputedStyle(li);
      ctx.bullets.push(cssColorToHex(getComputedStyle(li, "::marker").color) ?? ctx.theme.accent.slice(1).toUpperCase());
      const first = {
        bullet: ordered ? { type: "number" as const, indent: 30 } : { indent: 24, characterCode: "25CF" },
        indentLevel: level,
        paraSpaceAfter: px2pt(parseFloat(cs.marginBottom) || 0),
        ...paragraphOptions(li),
      };
      // li の中の <br> は段落を分けず（記号と字下げを保つ）同じ項目内の改行にする。
      const inline: PptxGenJS.TextProps[] = [];
      let soft = false;
      for (const run of runs) {
        if (run.options?.breakLine && (run.text ?? "") === "") {
          soft = inline.length > 0;
          continue;
        }
        // 文節の区切りを保つ改行（ブラウザの行）は同じオブジェクトのまま残す（枠に収まらなければ下で外す）。
        if (soft && run.options) run.options.softBreakBefore = true;
        inline.push(run);
        soft = false;
      }
      items.push({ li, inline, first });
      for (const n of nested) visit(n, level + 1);
    }
  };
  visit(el, 0);
  if (items.length === 0) return;
  // 文節の区切りの改行は、全項目が広げてよい範囲に収まるときだけ残し、枠は延びた行の届く所までだけ右へ広げる
  // （枠は箇条全体で 1 つなので、1 項目でも収まらなければ全項目の改行を外して元の幅で折り返させる）。
  // 枠を右へだけ広げるので、左揃えでない項目があれば残さない（中央・右揃えの字が右へずれる）。
  const fits = items.map(({ li, inline }) =>
    phraseLinesFit(
      inline,
      Array.from(li.childNodes).filter((c) => !(c instanceof HTMLElement && (c.tagName === "UL" || c.tagName === "OL"))),
      wide,
      ctx,
      li,
    ),
  );
  const leftAligned = items.every(({ li }) => paragraphOptions(li).align === "left");
  const keep = leftAligned && fits.some((f) => f?.fits) && fits.every((f) => f === null || f.fits);
  if (!keep) for (const { inline } of items) dropPhraseBreaks(inline);
  const reach = Math.max(r.x + r.w + 2, ...fits.map((f) => (keep && f ? f.right : 0)));
  const frame = { x: r.x, w: reach - r.x };
  const paragraphs: PptxGenJS.TextProps[] = [];
  for (const { inline, first } of items) {
    const text = inline.length > 0 ? inline : [{ text: " ", options: {} }];
    text.forEach((run, i) => {
      paragraphs.push({
        text: run.text,
        options: { ...run.options, ...(i === 0 ? first : {}), breakLine: i === text.length - 1 },
      });
    });
  }
  const last = paragraphs[paragraphs.length - 1];
  if (last.options) last.options.breakLine = false;
  const { lead } = lineMetrics(el);
  ctx.slide.addText(paragraphs, {
    ...box({ x: frame.x, y: r.y - lead, w: frame.w, h: r.h + lead }),
    valign: "top",
    margin: 0,
    fit: "none",
  });
  ctx.report.texts += 1;
}

/// 表をネイティブテーブルとして追加する（列幅・行高・セルごとの地色/文字色/太さ/罫線）。
function addTableBlock(el: HTMLTableElement, ctx: Ctx) {
  const r = rectOf(el, ctx.stage);
  const rows: PptxGenJS.TableRow[] = [];
  const rowH: number[] = [];
  let colW: number[] = [];
  // 列ごとの、折り返さない列（white-space: nowrap）に足す幅の余裕（インチ）。折り返す列は null。
  let slack: (number | null)[] = [];
  for (const tr of Array.from(el.rows)) {
    const cells: PptxGenJS.TableCell[] = [];
    const widths: number[] = [];
    const rowSlack: (number | null)[] = [];
    for (const cell of Array.from(tr.cells)) {
      const cs = getComputedStyle(cell);
      // 地と下の罫は、セルに無ければ行・行のまとまり・表に書かれたもの（画面ではセルの後ろに見える）を写す。
      const fill = [cell, tr, tr.parentElement, el]
        .map((e) => (e ? parseColor(getComputedStyle(e).backgroundColor) : null))
        .find((c) => c !== null);
      const ruled = (parseFloat(cs.borderBottomWidth) || 0) > 0 ? cs : getComputedStyle(tr);
      const bottom = parseFloat(ruled.borderBottomWidth) || 0;
      const bc = parseColor(ruled.borderBottomColor);
      const pad = [cs.paddingTop, cs.paddingRight, cs.paddingBottom, cs.paddingLeft].map((v) => px2pt(parseFloat(v) || 0));
      // pptxgenjs は先頭の値が 1 未満だと 4 つ全部をインチとして読む（上が 0 の余白で左右が
      // 何インチにもなる）。先頭を 1pt 以上にして常に pt として読ませる。
      pad[0] = Math.max(pad[0], 1);
      const runs = textRuns(cell, ctx);
      cells.push({
        text: runs.length > 0 ? runs : "",
        options: {
          fill: fill ? { color: fill.hex, transparency: fill.transparency } : undefined,
          colspan: cell.colSpan > 1 ? cell.colSpan : undefined,
          rowspan: cell.rowSpan > 1 ? cell.rowSpan : undefined,
          border: [
            { type: "none" },
            { type: "none" },
            bottom > 0 && bc ? { type: "solid", color: bc.hex, pt: px2pt(bottom) } : { type: "none" },
            { type: "none" },
          ],
          margin: pad as [number, number, number, number],
          valign: cs.verticalAlign === "middle" || cs.verticalAlign === "bottom" ? cs.verticalAlign : "top",
          ...paragraphOptions(cell),
        },
      });
      if (cell.colSpan === 1) {
        const w = px2in(cell.getBoundingClientRect().width);
        widths.push(w);
        rowSlack.push(cs.whiteSpace === "nowrap" ? Math.min(w * 0.08, px2in(parseFloat(cs.fontSize) || 0)) : null);
      }
    }
    if (cells.length > 0) {
      rows.push(cells);
      rowH.push(px2in(tr.getBoundingClientRect().height));
      if (widths.length > colW.length) {
        colW = widths;
        slack = rowSlack;
      }
    }
  }
  if (rows.length === 0) return;
  colW = nowrapSlack(colW, slack);
  ctx.slide.addTable(rows, {
    x: px2in(r.x),
    y: px2in(r.y),
    w: px2in(r.w),
    colW: colW.length > 0 ? colW : undefined,
    rowH,
    fontFace: ctx.theme.pptxBody,
  });
  ctx.report.tables += 1;
}

/// 工程表の期限（gantt-mark）の菱形。::after の絶対配置（right・top・margin-top）を要素の矩形に当てて図形にする。
function addGanttMark(el: HTMLElement, ctx: Ctx) {
  const cs = getComputedStyle(el, "::after");
  const fill = parseColor(cs.backgroundColor);
  const w = parseFloat(cs.width) || 0;
  const h = parseFloat(cs.height) || 0;
  if (!fill || w <= 0 || h <= 0) return;
  const r = rectOf(el, ctx.stage);
  const x = r.x + r.w - (parseFloat(cs.right) || 0) - w;
  const y = r.y + (parseFloat(cs.top) || 0) + (parseFloat(cs.marginTop) || 0);
  ctx.slide.addShape(ctx.pptx.ShapeType.diamond, {
    ...box({ x, y, w, h }),
    fill: { color: fill.hex, transparency: fill.transparency },
    line: { type: "none" },
  });
  ctx.report.shapes += 1;
}

/// 折り返さない列（data-tnarrow で中身の幅に詰めた期限・連絡先の列）は、描画面の幅ちょうどだと PowerPoint の字の幅の違いで
/// 2 行に折れ、行が書き出した高さを超える。その列に余裕（幅の 8%・1 字まで）を足し、足した分を最も広い折り返す列から引く。
function nowrapSlack(colW: number[], slack: (number | null)[]): number[] {
  const add = slack.reduce<number>((a, s) => a + (s ?? 0), 0);
  if (add === 0) return colW;
  const wide = colW.reduce((best, w, i) => (slack[i] === null && (best < 0 || w > colW[best]) ? i : best), -1);
  if (wide < 0 || colW[wide] - add <= colW[wide] / 2) return colW;
  return colW.map((w, i) => (i === wide ? w - add : w + (slack[i] ?? 0)));
}

/// object-fit: contain で描かれた画像の実際の矩形（要素の箱の中で縦横比を保って中央に収まる）。
/// 箱のまま貼ると、箱と縦横比の違う画像が pptx で引き伸ばされる。
function containedRect(el: HTMLImageElement, r: { x: number; y: number; w: number; h: number }) {
  const nw = el.naturalWidth;
  const nh = el.naturalHeight;
  if (getComputedStyle(el).objectFit !== "contain" || nw <= 0 || nh <= 0 || r.w <= 0 || r.h <= 0) return r;
  const scale = Math.min(r.w / nw, r.h / nh);
  const w = nw * scale;
  const h = nh * scale;
  return { x: r.x + (r.w - w) / 2, y: r.y + (r.h - h) / 2, w, h };
}

/// data: URL 画像をネイティブ画像として追加する。SVG（ドライブの SVG・読めない画像の印）は PNG にする
/// （pptx の SVG は新しい PowerPoint でしか開けない）。
async function addImageBlock(el: HTMLImageElement, ctx: Ctx) {
  const src = el.getAttribute("src") ?? "";
  if (!src.startsWith("data:image/")) return; // ドライブ参照は親側で data 化されている前提
  const r = containedRect(el, rectOf(el, ctx.stage));
  if (r.w <= 0 || r.h <= 0) return;
  // object-fit: cover（写真のレイアウト）は、枠を埋めるよう中央で切り抜く（箱に貼ると引き伸ばされる）。
  // pptxgenjs は w・h を画像の縦横比として読み、sizing の箱に合わせて切り抜く。
  const nw = el.naturalWidth;
  const nh = el.naturalHeight;
  const cover = getComputedStyle(el).objectFit === "cover" && nw > 0 && nh > 0;
  const placed = box(r);
  const sizing = cover
    ? { w: placed.w, h: placed.w * (nh / nw), sizing: { type: "cover" as const, w: placed.w, h: placed.h } }
    : {};
  const radius = parseFloat(getComputedStyle(el).borderTopLeftRadius) || 0;
  const data = src.startsWith("data:image/svg+xml")
    ? await withTimeout(svgUrlToPng(src, r.w, cover ? (r.w * nh) / nw : r.h)).catch(() => null)
    : src;
  if (!data) return;
  ctx.slide.addImage({
    data,
    ...placed,
    ...sizing,
    altText: el.getAttribute("alt") ?? "",
    rounding: radius >= Math.min(r.w, r.h) / 2,
  });
  ctx.report.images += 1;
}

/// 要素単位のラスタライズ（変換不能フォールバック・全体画像化はしない）。
/// SVG を PNG にする。html-to-image は SVG 要素そのものを渡すと完了しないため、計算済みの塗り・線を
/// 書き込んだ複製を画像として読み、canvas に描く。
const SVG_PAINT = ["fill", "stroke", "stroke-width", "opacity", "fill-opacity", "stroke-opacity"] as const;
async function svgToPng(svg: SVGSVGElement, w: number, h: number): Promise<string> {
  const clone = svg.cloneNode(true) as SVGSVGElement;
  const src = [svg, ...Array.from(svg.querySelectorAll("*"))];
  const dst = [clone, ...Array.from(clone.querySelectorAll("*"))];
  src.forEach((node, i) => {
    const cs = getComputedStyle(node);
    const target = dst[i] as SVGElement;
    for (const prop of SVG_PAINT) target.style.setProperty(prop, cs.getPropertyValue(prop));
    target.style.setProperty("color", cs.color);
  });
  clone.setAttribute("xmlns", "http://www.w3.org/2000/svg");
  clone.setAttribute("width", String(w));
  clone.setAttribute("height", String(h));
  return svgUrlToPng(
    `data:image/svg+xml;charset=utf-8,${encodeURIComponent(new XMLSerializer().serializeToString(clone))}`,
    w,
    h,
  );
}

/// HTML 要素を PNG にする。html-to-image の `toPng` は画像の読み込み後に `requestAnimationFrame` を待つが、
/// 書き出しの iframe は画面外の別オリジンなのでブラウザがフレームを止め、二度と返らなかった。
/// 複製と計算済みスタイルの埋め込み（`toSvg`）だけを使い、ラスタライズはフレームを待たずに行う。
/// 複製の外側の余白（margin）と位置のずらし（top・left など）は打ち消す。画像は要素の枠（rectOf）の位置に置くので、
/// 複製に要素自身の計算済みの余白・ずらしが残ると、枠の中で中身がその分ずれる（年表は上の余白 48px の分だけ線と点が
/// 下にずれ、写した見出しに重なった）。打ち消すのは要素自身の値だけで、子の余白はそのまま写る。
async function htmlToPng(el: HTMLElement, w: number, h: number): Promise<string> {
  return svgUrlToPng(await htmlToImage.toSvg(el, { width: w, height: h, style: { margin: "0", inset: "auto" } }), w, h);
}

/// SVG の data URL を 2 倍の解像度の PNG にする。
async function svgUrlToPng(url: string, w: number, h: number): Promise<string> {
  const img = new Image();
  img.src = url;
  await img.decode();
  const canvas = document.createElement("canvas");
  canvas.width = Math.ceil(w * 2);
  canvas.height = Math.ceil(h * 2);
  const g = canvas.getContext("2d");
  if (!g) throw new Error("canvas 2d が使えない");
  g.scale(2, 2);
  g.drawImage(img, 0, 0, w, h);
  return canvas.toDataURL("image/png");
}

/// 画像化が返らない要素でエクスポート全体を止めない上限。
const RASTER_TIMEOUT_MS = 10_000;
function withTimeout<T>(p: Promise<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const t = setTimeout(() => reject(new Error("画像化がタイムアウト")), RASTER_TIMEOUT_MS);
    p.then(
      (v) => {
        clearTimeout(t);
        resolve(v);
      },
      (e: unknown) => {
        clearTimeout(t);
        reject(e instanceof Error ? e : new Error(String(e)));
      },
    );
  });
}

/// textFallback: 画像化に失敗したとき、要素の文字をテキストボックスとして残すか。中身を後で別に写す
/// 呼び出し（地だけ・折れ線の線だけを画像にする）では残さない（同じ文字が二重に入る）。
async function addRasterized(el: HTMLElement | SVGSVGElement, ctx: Ctx, textFallback = true) {
  const r = rectOf(el, ctx.stage);
  if (r.w <= 0 || r.h <= 0) return;
  try {
    const dataUrl = await withTimeout(
      el instanceof SVGSVGElement ? svgToPng(el, r.w, r.h) : htmlToPng(el, r.w, r.h),
    );
    ctx.slide.addImage({ data: dataUrl, ...box(r) });
    ctx.report.rasterized += 1;
  } catch {
    // 画像化も失敗した要素は、テキストがあれば最後の手段でテキスト化する。
    if (textFallback && el instanceof HTMLElement && hasText(el)) addTextBlock(el, ctx);
  }
}

/// 画像化が要るのが地（背景のグラデーション・画像）だけか（変形・フィルタ・切り抜きが無い）。
function onlyBackgroundNeedsRaster(el: HTMLElement): boolean {
  const cs = getComputedStyle(el);
  return (
    cs.backgroundImage !== "none" && cs.transform === "none" && cs.filter === "none" && cs.clipPath === "none"
  );
}

/// 要素の地だけを画像にする（中身を一時的に見えなくして画像化し、すぐ戻す）。
async function addRasterizedBackground(el: HTMLElement, ctx: Ctx) {
  // 直下の SVG も隠す（隠さないと地の画像に焼き込まれ、後で子として別に描かれて二重になる）。
  const children = Array.from(el.children).filter(
    (c): c is HTMLElement | SVGElement => c instanceof HTMLElement || c instanceof SVGElement,
  );
  const saved = children.map((c) => c.style.visibility);
  // 直下の地の文は字の塗りだけを消す（color を消すと currentColor の罫線まで消える）。
  const fill = el.style.getPropertyValue("-webkit-text-fill-color");
  children.forEach((c) => (c.style.visibility = "hidden"));
  el.style.setProperty("-webkit-text-fill-color", "transparent");
  try {
    await addRasterized(el, ctx, false);
  } finally {
    children.forEach((c, i) => (c.style.visibility = saved[i] ?? ""));
    if (fill) el.style.setProperty("-webkit-text-fill-color", fill);
    else el.style.removeProperty("-webkit-text-fill-color");
  }
}

/// 折れ線グラフ・タイムラインの線と点だけを画像にする（`texts` に当たる文字・軸の罫は一時的に隠し、
/// 後で図形・テキストとして写す）。線と点は疑似要素で描いているので、要素の木をたどっても図形に
/// ならない。図ごと画像にすると文字が書き換えられない画像になるため、描いた線と点だけを画像にする。
async function addRasterizedLines(el: HTMLElement, ctx: Ctx, texts: string) {
  const hidden = Array.from(el.querySelectorAll<HTMLElement>(texts));
  const saved = hidden.map((t) => t.style.visibility);
  hidden.forEach((t) => (t.style.visibility = "hidden"));
  try {
    await addRasterized(el, ctx, false);
  } finally {
    hidden.forEach((t, i) => (t.style.visibility = saved[i] ?? ""));
  }
}

/// 構成比（ドーナツ）の輪と凡例の色見本だけを画像にする（項目名・値・凡例の罫は一時的に隠し、後で
/// テキスト・図形として写す）。輪は円錐グラデーションを輪の形に切り抜いて描き、色見本は疑似要素なので、
/// 要素の木をたどっても図形にならない。グラフごと画像にすると数値が書き換えられない画像になるため。
async function addRasterizedDonut(el: HTMLElement, ctx: Ctx) {
  const texts = Array.from(el.querySelectorAll<HTMLElement>(".donut-label, .donut-value"));
  const items = Array.from(el.querySelectorAll<HTMLElement>(".donut-item"));
  const saved = texts.map((t) => t.style.visibility);
  const borders = items.map((t) => t.style.borderBottomColor);
  texts.forEach((t) => (t.style.visibility = "hidden"));
  items.forEach((t) => (t.style.borderBottomColor = "transparent"));
  try {
    await addRasterized(el, ctx, false);
  } finally {
    texts.forEach((t, i) => (t.style.visibility = saved[i] ?? ""));
    items.forEach((t, i) => (t.style.borderBottomColor = borders[i] ?? ""));
  }
}

/// 体制図の線だけを画像にする（箱の地・枠と文字は一時的に消し、後で図形・テキストとして写す）。線は箱と行の
/// 疑似要素で描いているので、要素の木をたどっても図形にならない。箱ごと画像にすると、写した箱と重なった画像が残る。
async function addRasterizedOrg(el: HTMLElement, ctx: Ctx) {
  const texts = Array.from(el.querySelectorAll<HTMLElement>(".org-node > *"));
  const nodes = Array.from(el.querySelectorAll<HTMLElement>(".org-node"));
  const savedTexts = texts.map((t) => t.style.visibility);
  // 箱のインラインのスタイルは属性ごと控えて戻す（利用者が付けた地の色は background-color で書かれ、省略形の
  // background を控えて戻すと消えた）。
  const savedNodes = nodes.map((n) => n.getAttribute("style"));
  texts.forEach((t) => (t.style.visibility = "hidden"));
  nodes.forEach((n) => {
    n.style.setProperty("background", "transparent", "important");
    n.style.setProperty("border-color", "transparent", "important");
  });
  try {
    await addRasterized(el, ctx, false);
  } finally {
    texts.forEach((t, i) => (t.style.visibility = savedTexts[i] ?? ""));
    nodes.forEach((n, i) => {
      const saved = savedNodes[i];
      if (saved === null || saved === undefined) n.removeAttribute("style");
      else n.setAttribute("style", saved);
    });
  }
}

/// 要素がキャンバス全面を覆うか（位置と大きさが 1px 以内で一致する）。
function coversStage(el: HTMLElement, stage: HTMLElement): boolean {
  const a = el.getBoundingClientRect();
  const s = stage.getBoundingClientRect();
  return (
    Math.abs(a.left - s.left) <= 1 &&
    Math.abs(a.top - s.top) <= 1 &&
    Math.abs(a.width - s.width) <= 1 &&
    Math.abs(a.height - s.height) <= 1
  );
}

/// 要素を分類して pptx シェイプへ落とす（ブロックを含むコンテナは地を敷いてから再帰）。
async function walkElement(el: HTMLElement, ctx: Ctx): Promise<void> {
  if (isHidden(el)) return;
  // 構成比の片は、輪ごと addRasterizedDonut で画像にしてある。
  if (el.classList.contains("donut-slice")) return;
  const tag = el.tagName.toLowerCase();
  // 最上位のレイアウト（表紙・章扉・締め・メッセージ）の線形グラデーションの地は、スライド背景のネイティブな
  // グラデーションに写し、中身は通常どおりテキスト・図形にする（地のために題まで画像化しない）。
  // 背景にするのはキャンバス全面を覆う要素だけ（小さな箱のグラデーションを全面に広げない）。
  let gradientAsBackground = false;
  if (el.parentElement === ctx.stage && ctx.gradient === null && coversStage(el, ctx.stage)) {
    const g = parseLinearGradient(getComputedStyle(el).backgroundImage);
    if (g) {
      ctx.gradient = g;
      gradientAsBackground = true;
    }
  }
  if (needsRaster(el, gradientAsBackground)) {
    // 地だけがグラデーション・画像の入れ物（写真に重ねる見出しの帯など）は、地だけを画像にして
    // 中身はテキストのまま写す（地のために見出しまで画像化しない）。
    if (onlyBackgroundNeedsRaster(el) && hasBlockChild(el)) {
      await addRasterizedBackground(el, ctx);
      await walkChildren(el, ctx);
      return;
    }
    await addRasterized(el, ctx);
    return;
  }
  // 線・点・輪を疑似要素で描く図は、それだけを画像にし、文字は続けて要素をたどって写す。
  const drawn = el.classList;
  if (drawn.contains("gantt-mark")) {
    // 工程表の期限の菱形は疑似要素なので、同じ位置・色の菱形の図形にし、字はテキストとして写す
    // （画像にすると PowerPoint で色を変えられず、書き出しの報告にも画像として数えられる）。
    addGanttMark(el, ctx);
    if (hasText(el)) addTextBlock(el, ctx);
    return;
  }
  if (drawn.contains("line-chart") || drawn.contains("donut") || drawn.contains("timeline") || drawn.contains("org")) {
    if (drawn.contains("donut")) await addRasterizedDonut(el, ctx);
    else if (drawn.contains("org")) await addRasterizedOrg(el, ctx);
    else if (drawn.contains("timeline")) await addRasterizedLines(el, ctx, ".milestone > *");
    else await addRasterizedLines(el, ctx, ".line-value, .line-label");
    await walkChildren(el, ctx);
    return;
  }
  if (tag === "table") {
    addTableBlock(el as HTMLTableElement, ctx);
    return;
  }
  if (tag === "img") {
    await addImageBlock(el as HTMLImageElement, ctx);
    return;
  }
  if (tag === "br") return;
  addBoxShape(el, ctx);
  if (tag === "ul" || tag === "ol") {
    // 記号の無いリスト（目次など・番号は本文の span で書く）は箇条書きではなく行の並びなので、
    // 各行を地・罫線・テキストとして写す（箇条書きにすると自動番号が付き、罫線と行間が落ちる）。
    if (getComputedStyle(el).listStyleType === "none") {
      await walkChildren(el, ctx);
      return;
    }
    addListBlock(el, ctx);
    return;
  }
  if (!hasBlockChild(el)) {
    if (hasText(el)) addTextBlock(el, ctx);
    return;
  }
  await walkChildren(el, ctx);
}

/// ブロックの子は再帰し、その間に挟まるテキスト・インライン要素の並び（例: インラインブロックの
/// タグに続く本文）は並びごとに 1 つのテキストボックスにする（再帰だけだと地の文が落ちる）。
async function walkChildren(el: HTMLElement, ctx: Ctx): Promise<void> {
  let group: Node[] = [];
  const flush = () => {
    if (group.some((n) => (n.textContent ?? "").trim().length > 0)) addInlineGroup(group, el, ctx);
    group = [];
  };
  for (const child of Array.from(el.childNodes)) {
    if (child instanceof SVGSVGElement) {
      // SVG は HTMLElement ではないので、要素単位で画像化する（テキストにも図形にもできない）。
      flush();
      await addRasterized(child, ctx);
    } else if (child instanceof HTMLElement && isBlockLike(child)) {
      flush();
      await walkElement(child, ctx);
    } else if (child.nodeType === Node.TEXT_NODE || child instanceof HTMLElement) {
      group.push(child);
    }
  }
  flush();
}

/// 兄弟のインライン並びを、その並びが占める矩形にテキストボックスとして置く。
function addInlineGroup(nodes: Node[], parent: HTMLElement, ctx: Ctx) {
  const range = document.createRange();
  range.setStartBefore(nodes[0]);
  range.setEndAfter(nodes[nodes.length - 1]);
  const b = range.getBoundingClientRect();
  const s = ctx.stage.getBoundingClientRect();
  if (b.width <= 0 || b.height <= 0) return;
  const r = { x: b.left - s.left, y: b.top - s.top, w: b.width, h: b.height };
  placeText(inlineRuns(nodes, parent, ctx), r, parent, ctx, parent, nodes);
}

/// 枠のページ番号は、PowerPoint のスライド番号（フィールド）として置く（並べ替え・追加で番号が
/// 追従する）。計測した位置・書式で置き、テキストとしては写さないようステージから外す。
function addSlideNumber(stage: HTMLElement, ctx: Ctx) {
  fitEllipsis(stage);
  const el = stage.querySelector<HTMLElement>(":scope > .slide-chrome > .slide-page");
  if (!el) return;
  const r = rectOf(el, stage);
  const cs = getComputedStyle(el);
  const color = parseColor(cs.color);
  const { lead } = lineMetrics(el);
  ctx.slide.slideNumber = {
    // 右端に揃えるので、桁が増えても右へはみ出さないよう左へ幅を取る。
    x: px2in(r.x + r.w - 120),
    y: px2in(r.y - lead),
    w: px2in(120),
    h: px2in(r.h + lead * 2),
    fontFace: ctx.theme.pptxBody,
    fontSize: px2pt(parseFloat(cs.fontSize) || 14),
    color: color?.hex,
    bold: (parseInt(cs.fontWeight, 10) || 400) >= 600,
    align: "right",
    valign: "top",
    margin: 0,
  };
  // 場所は残したまま（フッターの幅が変わらないよう）、図形としては出さない。
  el.style.visibility = "hidden";
}

/// 画面では 1 行に収まらない分を「…」で切っている文字（フッター・工程表の帯など、`text-overflow:
/// ellipsis` の 1 行）は、pptx にも見えている分だけを書く（全文を書くとテキスト枠の中で折り返し、
/// 枠の下へはみ出す）。子要素を持たない文字だけの要素が対象。
function fitEllipsis(stage: HTMLElement) {
  for (const el of stage.querySelectorAll<HTMLElement>("*")) {
    if (el.childElementCount > 0 || el.scrollWidth <= el.clientWidth) continue;
    const cs = getComputedStyle(el);
    if (cs.textOverflow !== "ellipsis" || cs.whiteSpace !== "nowrap") continue;
    const text = el.textContent ?? "";
    let lo = 0;
    let hi = text.length;
    while (lo < hi) {
      const mid = Math.ceil((lo + hi) / 2);
      el.textContent = `${text.slice(0, mid).trimEnd()}…`;
      if (el.scrollWidth <= el.clientWidth) lo = mid;
      else hi = mid - 1;
    }
    el.textContent = `${text.slice(0, lo).trimEnd()}…`;
  }
}

/// デッキ全体を pptx（Blob）へ変換する。
export async function exportPptx(
  slides: ExportSlide[],
  title: string,
  theme: SlideTheme,
  sanitize: (html: string) => string,
  chrome?: Omit<SlideChrome, "page">,
): Promise<{ blob: Blob; report: ExportReport }> {
  const pptx = new PptxGenJS();
  pptx.defineLayout({ name: "SHIKI_16x9", width: px2in(W_PX), height: px2in(H_PX) });
  pptx.layout = "SHIKI_16x9";
  pptx.title = title;
  pptx.theme = { headFontFace: theme.pptxHeading, bodyFontFace: theme.pptxBody };

  const style = document.createElement("style");
  document.head.appendChild(style);
  const stage = document.createElement("div");
  stage.className = STAGE;
  document.body.appendChild(stage);

  const report: ExportReport = {
    slides: slides.length,
    texts: 0,
    tables: 0,
    images: 0,
    shapes: 0,
    rasterized: 0,
  };
  const bulletColors: string[][] = [];
  const gradients: (LinearGradient | null)[] = [];
  try {
    for (const [i, s] of slides.entries()) {
      const bgCss = safeBackground(s.bg);
      // 計測ステージは画面外に固定する（描画 CSS は 3 面共通・位置だけ上書き）。
      style.textContent = `${slideCss(`.${STAGE}`, theme, bgCss)}${slideChromeCss(`.${STAGE} > .slide-chrome`, theme, bgCss)}
        .${STAGE} { position: fixed !important; left: -100000px; top: 0; }`;
      const html = sanitize(s.html);
      // デッキの枠も同じ CSS で組んで計測する（閲覧・編集と同じ位置に出す）。
      stage.innerHTML = html + (chrome ? slideChromeHtml(html, { ...chrome, page: i + 1 }, Boolean(bgCss)) : "");
      // 短い文を大きく見せる段（閲覧・発表と同じ見積もり）。
      const fit = slideFit(html);
      if (fit) stage.setAttribute("data-fit", String(fit));
      else stage.removeAttribute("data-fit");
      // 長い数値を縮める段（閲覧・発表と同じ見積もり。書き出す端末の書体で測る）。
      const stat = statFit(html);
      if (stat) stage.setAttribute("data-stat", String(stat));
      else stage.removeAttribute("data-stat");
      // 文の短い表の列を狭める（閲覧・発表と同じ見積もり）。
      const narrow = tableNarrow(html).join(" ");
      if (narrow) stage.setAttribute("data-tnarrow", narrow);
      else stage.removeAttribute("data-tnarrow");
      // 値の短い比較表の値を中央にそろえる（閲覧・発表と同じ見積もり）。
      if (tableCenter(html)) stage.setAttribute("data-tcenter", "");
      else stage.removeAttribute("data-tcenter");
      // 横棒の値を棒の端に置くため、棒の右に取っておく幅（閲覧・発表と同じ見積もり）。
      const hval = hbarFit(html);
      if (hval) stage.setAttribute("data-hval", String(hval));
      else stage.removeAttribute("data-hval");
      // 段組の中のグラフを下端に収まる高さに低くする（閲覧・発表と同じ見積もり）。
      const cchart = colsChartFit(html);
      if (cchart) stage.setAttribute("data-cchart", String(cchart));
      else stage.removeAttribute("data-cchart");
      await document.fonts.ready;
      // 画像のロードを待つ（サイズ計測に必要）。
      await Promise.all(
        Array.from(stage.querySelectorAll("img")).map((img) => img.decode().catch(() => undefined)),
      );
      const slide = pptx.addSlide();
      if (s.hidden === true) slide.hidden = true;
      const bgHex = cssColorToHex(getComputedStyle(stage).backgroundColor) ?? theme.bg.replace("#", "").toUpperCase();
      slide.background = { color: bgHex };
      const ctx: Ctx = { pptx, slide, stage, theme, report, bgHex, bullets: [], gradient: null };
      bulletColors.push(ctx.bullets);
      addSlideNumber(stage, ctx);
      if (!hasBlockChild(stage) && hasText(stage)) {
        // 本文が素のテキストだけのスライド。
        addTextBlock(stage, ctx);
      } else {
        await walkChildren(stage, ctx);
      }
      if (s.notes.trim().length > 0) slide.addNotes(s.notes);
      gradients.push(ctx.gradient);
    }
    const raw = (await pptx.write({ outputType: "arraybuffer" })) as ArrayBuffer;
    const blob = await fixupSlides(raw, bulletColors, gradients);
    return { blob, report };
  } finally {
    stage.remove();
    style.remove();
  }
}
