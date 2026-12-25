import { SANS, SERIF } from "./fonts";
import { keptRuns } from "./nobr";

// 短い文を大きく見せる（左右分割の本文・メッセージと締めの言い切り・引用）。
//
// 字を固定量で大きくすると、従来ぎりぎり収まっていた長い文が下端を越えて黙って切れる。かといって
// 描画して測ることもできない（閲覧・一覧・発表の枠はスクリプトの動かない砂箱で、親からは中を測れない）。
// そこで、HTML の文字から行数を見積もり、大きくしても余裕を持って収まるときだけ一段・二段大きくする。
// 見積もり（slideFit）は字の並びだけで決まる純粋な計算なので、どの描画面（閲覧・発表・一覧・エディタ・PDF・pptx）でも
// 同じ段になる。見積もりは常に多め（行は短く・字は広く）に取り、迷ったら大きくしない。
// 長い数値を縮める段（statFit）は、字の幅をその端末の書体でも測る（書体で数字の幅が大きく違うため）。同じ端末の
// 描画面どうしでは同じ段になるが、入っている書体の違う端末どうしでは段が変わりうる。

/// 大きくする段（0 = 従来の大きさ）。描画面の地（slideCss の root）に data-fit として付ける。
/// 3 段は結論の帯が続く横並びの手順だけが使う（contentRowStepsFit）。
export type SlideFit = 0 | 1 | 2 | 3;

/// 段ごとの字の大きさ（px）。0 段は従来の CSS の値と同じ。
const SPLIT_BODY = [18, 22, 26] as const;
/// 左右分割の本文の小見出し。本文だけ大きくすると、小見出し（22px）が箇条より小さくなり、見出しに見えなかった。
const SPLIT_H3 = [22, 24, 28] as const;
const STATEMENT = [36, 44, 52] as const;
const MESSAGE_BODY = [18, 20, 22] as const;
const QUOTE = [36, 44, 52] as const;
/// 引用の出典（引用だけ大きくすると、出典が小さく取り残されて見えた）。
const QUOTE_BY = [16, 18, 20] as const;
/// 箱にした見出し付きの段組の本文・小見出しの大きさ（0・1 段は既定のまま、2 段で一段上げる）。3 段以上の本文は狭いので別に持つ。
const COLS_BODY = [18, 18, 20] as const;
const COLS_BODY_NARROW = [16, 16, 18] as const;
const COLS_H3 = [22, 22, 24] as const;
/// 結論の帯が続く横並びの手順を箱にしたときの見出し・文の大きさ（1 段は既定のまま、2 段で一段上げ、3 段は帯の続かない
/// 箱の手順（design.ts の stepsRow）と同じ大きさにする。箱は帯の上まで伸ばすので、文が 1〜2 行の段は 2 段の字だと
/// 箱の下の 3 分の 1 が空いた）。
const ROW_STEP_TITLE = [22, 22, 24, 28] as const;
const ROW_STEP_TEXT = [16, 16, 18, 20] as const;
/// 本文の最後か結論の帯の前に置いた短い表（本文の行が 6 行まで）の字の大きさ。0 段は既定（design.ts の table）の 16px。
const TABLE_FONT = [16, 18, 20] as const;
/// 段ごとの表の字の大きさ。3 段（横並びの手順だけが使う）は表の字を上げない。
function tableFont(fit: SlideFit): number {
  return fit === 3 ? TABLE_FONT[0] : TABLE_FONT[fit];
}
/// 本文が箇条 1 つだけ（後ろに結論の帯 1 つまで）の本文スライドの、箇条の字の大きさ。0 段は既定（18px）。
/// 2〜3 項目の短い箇条が 18px のまま上に寄り、スライドの下半分が空いていた。2 段は 3 項目までで、結論の帯が続かないときに
/// 限る（4〜5 項目を大きくすると詰まった重い面になり、帯の 18px の太字より箇条が大きいと結論が弱く見える）。
const LIST_BODY = [18, 22, 24] as const;
/// 段ごとの箇条の項目の間（px）。字を上げて 2 行に折れた項目の切れ目が、行の間に埋もれないように広げる。
const LIST_GAP = [6, 12, 14] as const;
const LIST_LARGE_MAX = 3;
const LIST_MAX = 5;
/// 残りの高さへ広げる短い表の、本文の行の数ごとの高さの上限（px）。行の数がその値以下の表に当てる（design.ts の表の規則と共有する）。
export const TABLE_FILL_CAP: readonly (readonly [rows: number, cap: number])[] = [
  [2, 220],
  [3, 300],
  [4, 360],
  [5, 420],
  [6, 460],
];
/// 段の箱の目安の高さ（design.ts の colsBox の flex-basis）。
const COLS_BOX = 340;
/// 箱にした見出し付きの段の上下の余白と罫（上罫 3・下罫 1 を含む）。段ごと（design.ts の colsBox と合わせる）。
const COLS_BOX_PAD = [48, 48, 64] as const;

/// スライドの中身の高さ（720 − 上下の余白 72×2）と、大きくするときに残す余裕。
const AVAILABLE = 720 - 144;
const SLACK = 40;
/// 本文スライドの段組・手順を箱にするときに残す余裕。見積もりは行の折り返しを多めに数えるので、実 LLM のデッキの
/// 本文 82 枚の文を 3 字ずつ伸ばした 2,674 通りを描いて確かめたところ、余裕 0 でも下端を越えたのは 1px の 1 件だった。
/// 40px では文の短いスライドでも箱にできず、手順と帯の下が 140px ほど空いていた。1 行の見積もり違い（20px の字で
/// 36px）が重なっても注記・ページ番号に届かない分を残す。
const CONTENT_SLACK = 16;
/// 本文の幅（1280 − 左右の余白 96×2）。
const CONTENT_WIDTH = 1280 - 192;
/// 注記（.footnote）の字の大きさ（design.ts の .footnote もこれを使う）。12px では映したときに読めなかった。
export const FOOTNOTE_FONT = 14;

/// 文字の幅（em）。和文・全角は 1、欧文は書体による差を見込んで広めに取る。
function charWidth(code: number): number {
  if (code === 0x20 || code === 0xa0) return 0.34;
  if (code < 0x80) {
    if (code === 0x57 || code === 0x4d || code === 0x6d || code === 0x77) return 0.92; // W M m w
    if (code >= 0x41 && code <= 0x5a) return 0.72; // A-Z
    if (code >= 0x30 && code <= 0x39) return 0.62; // 0-9
    if (code >= 0x61 && code <= 0x7a) return 0.6; // a-z
    return 0.5; // 記号
  }
  // 欧文の拡張（アクセント付きなど）は欧文の大文字並みに見る。
  if (code < 0x2000) return 0.72;
  // 絵文字などの補助面は 1em を超えることがある。
  if (code > 0xffff) return 1.25;
  return 1;
}

const isWide = (code: number) => code >= 0x2e80;

/// 文の幅（em）。和文と欧文の境目には表示側で間隔が入る（text-autospace）ので、その分も足す。
function textEm(text: string, bold: boolean): number {
  let em = 0;
  let prevWide: boolean | null = null;
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0;
    if (code === 0x0a || code === 0x0d || code === 0x09) continue;
    const wide = isWide(code);
    const w = charWidth(code);
    // 太字は欧文が太るぶん広く取る（和文の字幅は変わらない）。
    em += bold && !wide ? w * 1.08 : w;
    if (prevWide !== null && prevWide !== wide && code !== 0x20) em += 0.25;
    prevWide = code === 0x20 ? prevWide : wide;
  }
  return em;
}

/// 文の行数。文節で折り返す（word-break: auto-phrase）ので、1 行あたり 2.5 字ほどの空きを見込む。
/// tight は左右分割の本文の見積もり（`tightLines`）。
function lines(text: string, widthPx: number, fontPx: number, bold = false, tight = false): number {
  let total = 0;
  for (const seg of text.split("\n")) {
    const px = textEm(seg, bold) * fontPx * (tight ? 1 : 1.04);
    if (px <= widthPx * (tight ? 1 : 0.97)) {
      total += 1;
      continue;
    }
    const per = widthPx - fontPx * (tight ? TIGHT_SLACK : 2.5);
    if (per <= fontPx) return Number.POSITIVE_INFINITY;
    total += tight ? tightLines(seg, per, fontPx, bold) : Math.ceil(px / per);
  }
  return total;
}

/// tight の 1 行の空き（字数）。和文の字の幅は表と実際が同じなので、和文の余裕はこの空きだけ。
const TIGHT_SLACK = 1.5;

/// 1.04 倍の上乗せをせず、1 行の空きを `TIGHT_SLACK` 字にした行数。閲覧・サムネイル・印刷では行末で分けない塊（日付・
/// 接頭語と数字など。`keptRuns`）を塊ごと次の行へ送るので、塊は分けずに行を詰める（行ごとに最も長い塊の幅を空けると、
/// 塊の多い文で行を多く数えすぎた）。
/// 描いた行数と比べ、行を少なく数えたものが無いことを確かめた（Chromium）: 和文・片仮名の長い語・欧文の製品名の混ざる
/// 箇条 489 通り、日付・数の範囲・接頭語と数字を 0〜30% 混ぜた箇条 1,206 行 × 5 組、同じく 4〜12 行の段落 333 行 × 3 組と
/// 太字の小見出し 189 行 × 3 組。空きを 1 字にすると 8 行の段落を 1 件少なく数え、隣り合う塊をまとめないと 1〜2 件
/// 少なく数えた。
function tightLines(seg: string, perPx: number, fontPx: number, bold: boolean): number {
  // 先頭からの幅（和欧の境目の空きを含めるため、切り出した片ではなく先頭からの差で測る）。
  const at = (i: number) => textEm(seg.slice(0, i), bold) * fontPx;
  let count = 1;
  let used = 0;
  const fill = (w: number) => {
    used += w;
    while (used > perPx) {
      count += 1;
      used -= perPx;
    }
  };
  // 隣り合う塊は 1 つの塊として数える（あいだでも折れうるが、まとめないと「1,234万5,678円2026年12月31日」のような続きで
  // 行を少なく数えた）。読点・句点で終わる塊の後ろはいつも折れるので、まとめない（「回し、毎月120件の」をまとめると、
  // 収まる箇条を 1 行多く数えた）。中黒で終わる塊（長い中黒の並びの「営業企画・」）の後ろと、漢字の語の頭から始めた
  // かなと句読点の塊（「に基づく判断で、」の「判断で、」）の前も折れるので、まとめない。
  const runs: { start: number; end: number }[] = [];
  for (const run of keptRuns(seg)) {
    const last = runs.at(-1);
    if (last && last.end === run.start && !run.wordStart && !/[、。，．・]$/u.test(seg.slice(last.start, last.end))) last.end = run.end;
    else runs.push({ ...run });
  }
  let from = 0;
  for (const run of runs) {
    fill(at(run.start) - at(from));
    const w = at(run.end) - at(run.start);
    if (used > 0 && used + w > perPx) {
      count += 1;
      used = 0;
    }
    fill(w);
    from = run.end;
  }
  fill(at(seg.length) - at(from));
  return count;
}

/// 文の中に置いてよい要素（これ以外が入っていたら見積もらない）。
const INLINE = new Set(["STRONG", "B", "EM", "I", "U", "S", "SPAN", "A", "BR", "SMALL", "SUB", "SUP", "MARK"]);

/// 要素の文（改行は \n）。インラインでない子を含めば null。前後の空白は全体を組んでから落とす
/// （子ごとに落とすと、子の末尾の改行が消えて別々の行がつながって見積もられる）。
function inlineText(el: Element): string | null {
  const raw = rawText(el);
  return raw === null ? null : raw.replace(/^ +| +$/g, "");
}

function rawText(el: Element): string | null {
  let out = "";
  for (const node of Array.from(el.childNodes)) {
    if (node.nodeType === 3) out += (node.textContent ?? "").replace(/\s+/g, " ");
    else if (node.nodeType === 1) {
      const child = node as Element;
      if (!INLINE.has(child.tagName)) return null;
      if (child.tagName === "BR") out += "\n";
      else {
        const t = rawText(child);
        if (t === null) return null;
        out += t;
      }
    }
  }
  return out;
}

const plainP = (el: Element) => el.tagName === "P" && !el.getAttribute("class");

/// 段落・箇条書き・小見出しの高さ（px）。見積もれないものがあれば null。
function bodyHeight(blocks: Element[], widthPx: number, fontPx: number, h3Px = 22, tight = false): number | null {
  let h = 0;
  let prev: Element | null = null;
  for (const el of blocks) {
    if (plainP(el)) {
      const t = inlineText(el);
      if (t === null) return null;
      h += lines(t, widthPx, fontPx, false, tight) * fontPx * 1.8 + 10;
    } else if (el.tagName === "P" && el.getAttribute("class") === "small") {
      // 小さい字の添え書き（14px）は段を上げても大きくしない（fitCss で除く）ので、その大きさのまま見積もる。
      const t = inlineText(el);
      if (t === null) return null;
      // 14px の行は詰めた見積もり（tight）で描いて比べていないので、従来の見積もりのまま。
      h += lines(t, widthPx, 14) * 14 * 1.8 + 10;
    } else if (el.tagName === "UL" || el.tagName === "OL") {
      // 行頭の記号の幅（padding-left 1.3em ＋ 項目の 0.2em）を除いた幅で折り返す。
      const inner = widthPx - fontPx * 1.5;
      for (const li of Array.from(el.children)) {
        if (li.tagName !== "LI") return null;
        const t = inlineText(li);
        if (t === null) return null;
        h += lines(t, inner, fontPx, false, tight) * fontPx * 1.8 + 6;
      }
      h += 10;
    } else if (el.tagName === "H3") {
      const t = inlineText(el);
      if (t === null) return null;
      const after = prev && (prev.tagName === "P" || prev.tagName === "UL" || prev.tagName === "OL") ? 24 : 0;
      h += after + lines(t, widthPx, h3Px, true, tight) * h3Px * 1.45 + 8;
    } else return null;
    prev = el;
  }
  return h;
}

const isFootnote = (el: Element) => el.classList.contains("footnote");

/// 中身が収まる高さの上限。注記（.footnote）は下端（bottom 56px・FOOTNOTE_FONT の字）に別に置かれ、中身は上下の
/// 中央に寄るので、注記の行が増えた分の 2 倍だけ中身の高さを詰める（中身の下端が注記に重ならないように）。
function limit(footnotes: Element[], widthPx: number): number {
  let rows = 0;
  for (const el of footnotes) rows = Math.max(rows, lines(el.textContent ?? "", widthPx, FOOTNOTE_FONT));
  const above = 2 * (720 / 2 - 56 - rows * FOOTNOTE_FONT * 1.6 - 16);
  return Math.min(AVAILABLE - SLACK, above);
}

/// 0〜2 段の候補のうち、上限に収まる最大の段（3 段は横並びの手順だけが contentRowStepsFit で決める）。
function largest(max: number, height: (level: 1 | 2) => number | null): SlideFit {
  const fits = (h: number | null) => h !== null && h <= max;
  if (fits(height(2))) return 2;
  if (fits(height(1))) return 1;
  return 0;
}

/// 見た目を変えない書式（色・地・揃え・下線）。これ以外（字の大きさ・行の高さ・余白など）を style で
/// 直接書いた要素があると、見積もりが実際の大きさとずれるので大きくしない。
const SAFE_STYLE = new Set(["color", "background", "background-color", "text-align", "text-decoration", "text-decoration-line"]);

function safeStyle(el: Element): boolean {
  const style = el.getAttribute("style");
  if (!style) return true;
  for (const decl of style.split(";")) {
    const prop = decl.split(":")[0]?.trim().toLowerCase();
    if (prop && !SAFE_STYLE.has(prop)) return false;
  }
  return true;
}

/// 要素とその中のすべての要素の style が、見た目を変えない書式だけか。
function plainStyle(root: Element): boolean {
  return [root, ...Array.from(root.querySelectorAll("[style]"))].every(safeStyle);
}

function splitFit(section: Element): SlideFit {
  // 色面 1 つと本文 1 つの組だけ（色面の無い 2 段は幅が違い、両方の段が大きくなる）。
  const cols = Array.from(section.children);
  const panels = cols.filter((c) => c.classList.contains("panel"));
  const body = cols.find((c) => !c.classList.contains("panel"));
  if (cols.length !== 2 || panels.length !== 1 || !body || body.tagName !== "DIV" || !plainStyle(body)) return 0;
  // 色面 42% の残り（1280 × 0.58）から、スライドの端の側の余白 96 と色面の側の余白 72 を除いた幅。
  const width = 1280 * 0.58 - 96 - 72;
  const blocks = Array.from(body.children).filter((c) => !isFootnote(c));
  if (blocks.length === 0) return 0;
  const max = limit(Array.from(body.children).filter(isFootnote), width);
  return largest(max, (level) => bodyHeight(blocks, width, SPLIT_BODY[level], SPLIT_H3[level], true));
}

function statementHeight(el: Element, widthPx: number, fontPx: number): number | null {
  const t = inlineText(el);
  if (t === null) return null;
  return lines(t, widthPx, fontPx, true) * fontPx * 1.45 + 16;
}

function messageFit(section: Element): SlideFit {
  const kids = Array.from(section.children).filter(
    (c, i) => !isFootnote(c) && !(i === 0 && c.classList.contains("eyebrow")),
  );
  if (!kids.every(plainStyle)) return 0;
  const max = limit(Array.from(section.children).filter(isFootnote), CONTENT_WIDTH);
  // 言い切りだけ（段組なし）。
  if (kids.length === 1 && kids[0].classList.contains("statement")) {
    return largest(max, (level) => statementHeight(kids[0], CONTENT_WIDTH, STATEMENT[level]));
  }
  // 言い切り（.grow）と補足の 3:2 の段組。
  const cols = kids.length === 1 && kids[0].classList.contains("cols") ? Array.from(kids[0].children) : null;
  if (!cols || cols.length !== 2 || !cols[0].classList.contains("grow")) return 0;
  const [lead, rest] = cols;
  const leadBlocks = Array.from(lead.children);
  if (leadBlocks.length !== 1 || !leadBlocks[0].classList.contains("statement")) return 0;
  const inner = CONTENT_WIDTH - 64;
  return largest(max, (level) => {
    const a = statementHeight(leadBlocks[0], (inner * 3) / 5, STATEMENT[level]);
    const b = bodyHeight(Array.from(rest.children), (inner * 2) / 5, MESSAGE_BODY[level]);
    return a === null || b === null ? null : Math.max(a, b);
  });
}

/// 締め（layout-center）の言い切りだけのスライド。メッセージスライドの言い切りと同じ段で大きくする
/// （36px の 1 行が色面の中央に小さく浮いて見えた）。
function centerFit(section: Element): SlideFit {
  const kids = Array.from(section.children).filter((c) => !isFootnote(c));
  if (kids.length !== 1 || !kids[0].classList.contains("statement") || !plainStyle(kids[0])) return 0;
  const max = limit(Array.from(section.children).filter(isFootnote), CONTENT_WIDTH);
  return largest(max, (level) => statementHeight(kids[0], CONTENT_WIDTH, STATEMENT[level]));
}

function quoteFit(section: Element): SlideFit {
  const kids = Array.from(section.children).filter((c) => !isFootnote(c));
  const quotes = kids.filter((c) => c.tagName === "BLOCKQUOTE");
  if (quotes.length !== 1 || !kids.every(plainStyle)) return 0;
  const max = limit(Array.from(section.children).filter(isFootnote), CONTENT_WIDTH);
  return largest(max, (level) => {
    const f = QUOTE[level];
    let h = 0;
    for (const el of kids) {
      const t = inlineText(el);
      if (t === null) return null;
      if (el === quotes[0]) h += lines(t, Math.min(24 * f, CONTENT_WIDTH), f, true) * f * 1.45 + 32;
      else if (el.classList.contains("quote-by")) h += lines(t, CONTENT_WIDTH, QUOTE_BY[level]) * QUOTE_BY[level] * 1.8;
      else if (el.classList.contains("eyebrow")) h += lines(t, CONTENT_WIDTH, 14 * 1.1, true) * 14 * 1.8 + 16;
      else if (el.tagName === "H2") h += lines(t, CONTENT_WIDTH, 32, true) * 32 * 1.4 + 20;
      else return null;
    }
    return h;
  });
}

/// 本文スライドの中身の高さ（720 − 上の余白 80 − 下の余白 72。注記があれば下の余白は 104）から、余裕を除いた上限。
/// 注記（下端から 56px・FOOTNOTE_FONT の字）が 2 行以上に折り返すと注記の上端が上がるので、中身はその 16px 上で止める。
function contentLimit(section: Element): number {
  const footnotes = Array.from(section.children).filter(isFootnote);
  let bottom = 72;
  if (footnotes.length) {
    let rows = 0;
    for (const el of footnotes) rows = Math.max(rows, lines(el.textContent ?? "", CONTENT_WIDTH, FOOTNOTE_FONT));
    bottom = Math.max(104, 56 + rows * FOOTNOTE_FONT * 1.6 + 16);
  }
  return 720 - 80 - bottom - CONTENT_SLACK;
}

/// 本文スライドの頭（見出し・導入文）の高さと、その次の子の位置。見積もれなければ null。
/// 先頭の章の札（.eyebrow）は見出しの上の余白に重ねて置く（position: absolute）ので、高さに数えない。
/// tight は行数を `tightLines` で見積もる（多めに数えないので、低くしすぎを避けたい見積もりで使う）。
function headHeight(kids: Element[], tight = false): { h: number; next: number } | null {
  let h = 0;
  let i = 0;
  if (kids[i]?.classList.contains("eyebrow")) {
    if (inlineText(kids[i]) === null) return null;
    i++;
  }
  if (kids[i]?.tagName !== "H2") return null;
  const title = inlineText(kids[i]);
  if (title === null) return null;
  h += lines(title, CONTENT_WIDTH, 32, true, tight) * 32 * 1.4 + 32;
  i++;
  if (kids[i]?.classList.contains("lead")) {
    const t = inlineText(kids[i]);
    if (t === null) return null;
    h += lines(t, Math.min(CONTENT_WIDTH, 62 * 18), 18, false, tight) * 18 * 1.8 + 20;
    i++;
  }
  return { h, next: i };
}

/// 本文スライドの、見出しで始まる段だけの段組を淡い地の箱にしてよいか（1 = 箱にする）。箱は内側の余白の分だけ
/// 文の幅が狭まり行が増えるので、見出し・導入文・段の中身を見積もって、箱にしても下端に収まるときだけ箱にする。
/// 段組は本文の最後（後ろは注記と、結論の帯 1 つだけ）、段は 2〜4 つで、どれも地の無い div が h3 で始まり、
/// 段落・箇条・小見出しだけを持つ。帯が続くときは帯まで含めて下端に収まるときだけにする。
function contentColsFit(section: Element, kids: Element[], head: { h: number; next: number }): SlideFit {
  const end = stepsAtEnd(kids, head.next, "cols");
  if (!end) return 0;
  const cols = end.steps;
  // 帯の上の間は、段組では 48px（takeawayHeight は手順の 32px で見積もる）。
  const takeaway = end.band ? takeawayHeight(end.band) : 0;
  if (takeaway === null) return 0;
  const band = end.band ? takeaway + 16 : 0;
  const columns = Array.from(cols.children);
  if (columns.length < 2 || columns.length > 4) return 0;
  // 段の幅（間 40px）から、箱の左右の余白 24×2 と罫 1×2 を除いた幅。3 段以上は字が 16px になる。
  const width = (CONTENT_WIDTH - 40 * (columns.length - 1)) / columns.length - 50;
  const body = columns.length >= 3 ? COLS_BODY_NARROW : COLS_BODY;
  if (columns.some((col) => col.tagName !== "DIV" || col.getAttribute("class") || col.firstElementChild?.tagName !== "H3")) return 0;
  // どの段も見出しと文 1 つ（段落か箇条）だけなら、見出しの段の高さを段どうしでそろえる（design.ts の colsHeadRow）ので、
  // 下端に収まるかは、最も高い見出しと最も高い文を足した高さでも見る（aligned）。行の数は多めに見積もるので、足すと
  // 多め同士が重なり、描くと下に 58px 空くスライドでも字を上げなくなった。足す方は多めに数えない見積もり（tight）で取り、
  // 段ごとの高さの最大（max）より低くはしない（従来より緩めない）。字を上げる目安（340px）は max で見る。
  const headRow = columns.every((col) => col.children.length === 2 && ["P", "UL", "OL"].includes(col.children[1].tagName));
  const tallest = (level: 1 | 2): { max: number; aligned: number } | null => {
    let max = 0;
    let head = 0;
    let text = 0;
    for (const col of columns) {
      const blocks = Array.from(col.children);
      const h = bodyHeight(blocks, width, body[level], COLS_H3[level]);
      if (h === null) return null;
      max = Math.max(max, h);
      if (headRow) {
        const top = bodyHeight(blocks.slice(0, 1), width, body[level], COLS_H3[level], true);
        const rest = bodyHeight(blocks.slice(1), width, body[level], COLS_H3[level], true);
        if (top === null || rest === null) return null;
        head = Math.max(head, top);
        text = Math.max(text, rest);
      }
    }
    return { max, aligned: headRow ? Math.max(max, head + text) : max };
  };
  // 箱の上下の余白と罫は段ごとに COLS_BOX_PAD。
  const fits = (h: number | null, level: 1 | 2) => h !== null && head.h + h + COLS_BOX_PAD[level] + band <= contentLimit(section);
  // 文が短く、一段上げても 340px に収まるなら字を上げる（短い文が小さい字のまま箱の上に寄っていた）。箱は字を上げても
  // 上げなくても中身の高さ（design.ts の colsBox）。
  // 目次などクラスの付いた箇条は自前の字の大きさを持つので、字を上げる段にはしない（箱にするだけ）。
  const styledList = columns.some((col) => Array.from(col.children).some((el) => (el.tagName === "UL" || el.tagName === "OL") && el.getAttribute("class")));
  const larger = styledList ? null : tallest(2);
  if (larger !== null && larger.max + COLS_BOX_PAD[2] <= COLS_BOX && fits(larger.aligned, 2)) return 2;
  return fits(tallest(1)?.aligned ?? null, 1) ? 1 : 0;
}

/// 手順の段（番号 p.step-num と、h3 で始まり段落だけを持つ div の組）の文の高さ（番号は含めない）。見積もれなければ null。
function stepHeight(item: Element, widthPx: number, titlePx: number, textPx: number): number | null {
  const [num, body, ...rest] = Array.from(item.children);
  if (item.className !== "step" || rest.length || num?.className !== "step-num" || body?.tagName !== "DIV") return null;
  const [title, ...texts] = Array.from(body.children);
  if (title?.tagName !== "H3" || !texts.every(plainP)) return null;
  const t = inlineText(title);
  if (t === null) return null;
  let h = lines(t, widthPx, titlePx, true) * titlePx * 1.45;
  for (const el of texts) {
    const text = inlineText(el);
    if (text === null) return null;
    h += lines(text, widthPx, textPx) * textPx * 1.6;
  }
  return h;
}

/// 結論の帯（左の罫 6・左右の余白 28×2、上下の余白 18×2）と、その上の間 32 の高さ。見積もれなければ null。
/// tight は `headHeight` と同じ。
function takeawayHeight(el: Element, tight = false): number | null {
  const t = inlineText(el);
  return t === null ? null : lines(t, CONTENT_WIDTH - 62, 18, true, tight) * 18 * 1.6 + 36 + 32;
}

/// 部品のすぐ後ろが結論の帯か（間に注記が 1 つまであってよい。design.ts の nextBand と同じ範囲）。
function bandAfter(el: Element, band: Element): boolean {
  const next = el.nextElementSibling;
  return next === band || (next !== null && isFootnote(next) && next.nextElementSibling === band);
}

/// 手順が本文の最後か、後ろに結論の帯だけが続くか。手順と帯（無ければ null）を返す。
function stepsAtEnd(kids: Element[], next: number, className: string): { steps: Element; band: Element | null } | null {
  const rest = kids.slice(next);
  const [steps, band] = rest;
  if (!steps || steps.tagName !== "DIV" || steps.className !== className || rest.length > 2) return null;
  if (band && (!band.classList.contains("takeaway") || !bandAfter(steps, band))) return null;
  return { steps, band: band ?? null };
}

/// 本文スライドの、横並びの手順の後に結論の帯が続くとき、手順を淡い地の箱にしてよいか（3 = 箱にして字を帯の続かない
/// 箱と同じ大きさにする、2 = 箱にして字を少し大きくする、1 = 箱にするだけで字は既定のまま）。箱の余白で文の幅が狭まるので、帯まで含めて下端に収まると見積もれたときだけにする。
/// 手順は 2〜4 段。（帯の無い横並びの手順は、見積もらずに箱にする。）
function contentRowStepsFit(section: Element, kids: Element[], head: { h: number; next: number }): SlideFit {
  const end = stepsAtEnd(kids, head.next, "steps row");
  if (!end?.band) return 0;
  const items = Array.from(end.steps.children);
  if (items.length < 2 || items.length > 4) return 0;
  // 段の幅（間 32px）から、箱の左右の余白 32×2 と罫 1×2 を除いた幅。
  const width = (CONTENT_WIDTH - 32 * (items.length - 1)) / items.length - 66;
  const tallest = (titlePx: number, textPx: number): number | null => {
    let max = 0;
    for (const item of items) {
      const h = stepHeight(item, width, titlePx, textPx);
      if (h === null) return null;
      max = Math.max(max, h);
    }
    return max;
  };
  const band = takeawayHeight(end.band);
  if (band === null) return 0;
  // 箱の上下の余白 32・28 と罫 1×2、番号 56 と番号の下 16、見出しの下 10。
  const fits = (h: number | null) => h !== null && head.h + h + 144 + band <= contentLimit(section);
  if (fits(tallest(ROW_STEP_TITLE[3], ROW_STEP_TEXT[3]))) return 3;
  if (fits(tallest(ROW_STEP_TITLE[2], ROW_STEP_TEXT[2]))) return 2;
  return fits(tallest(ROW_STEP_TITLE[1], ROW_STEP_TEXT[1])) ? 1 : 0;
}

/// 縦に並べた手順の 1 段の高さの上限（px）。段を残りの高さに均等に並べるときも、これより高くは伸ばさない。
const STEP_ROW_MAX = 150;

/// 本文スライドの、縦に並べた手順を残りの高さに均等に並べ、字を一段大きくしてよいか（1 = 並べる）。
/// 段は高さの上限（STEP_ROW_MAX）で止めるので、どの段の中身もその上限に収まり、帯まで含めて下端に収まると
/// 見積もれたときだけにする（収まらない段は次の段に重なる）。手順は 2〜6 段。
function contentColumnStepsFit(section: Element, kids: Element[], head: { h: number; next: number }): SlideFit {
  const end = stepsAtEnd(kids, head.next, "steps");
  if (!end) return 0;
  const items = Array.from(end.steps.children);
  if (items.length < 2 || items.length > 6) return 0;
  // 番号 48 と、番号と文の間 24 を除いた幅。
  const width = CONTENT_WIDTH - 72;
  let total = 1;
  for (const item of items) {
    const text = stepHeight(item, width, 24, 18);
    if (text === null) return 0;
    // 見出しの下 6、段の上下の余白 12×2 と下の罫 1。
    const h = Math.max(48, text + 6) + 25;
    if (h > STEP_ROW_MAX) return 0;
    total += h;
  }
  const band = end.band ? takeawayHeight(end.band) : 0;
  if (band === null) return 0;
  return head.h + total + band <= contentLimit(section) ? 1 : 0;
}

/// セルがまたぐ列の数（colspan。無ければ 1）。1〜99 の整数（前後の ASCII の空白だけ許す。ブラウザは和文の空白や NBSP を
/// 読み飛ばさず 1 列として描くので、それらを含む値は見積もらない）でなければ null。
function colSpan(cell: Element): number | null {
  const raw = cell.getAttribute("colspan");
  if (raw === null) return 1;
  const m = /^[\t\n\f\r ]*([1-9]\d?)[\t\n\f\r ]*$/.exec(raw);
  return m ? Number(m[1]) : null;
}

/// 表の行（tr）の、見積もれるセル（th・td で文だけを持ち、行をまたがない。列は colspan でまたいでよい）。見積もれなければ null。
function tableCells(row: Element): Element[] | null {
  if (row.tagName !== "TR") return null;
  const cells = Array.from(row.children);
  for (const cell of cells) {
    if (cell.tagName !== "TH" && cell.tagName !== "TD") return null;
    if (cell.hasAttribute("rowspan") || colSpan(cell) === null) return null;
    if (inlineText(cell) === null) return null;
  }
  return cells;
}

/// 強調の行（tbody の tr.accent）のある表で、両端のセルの外側に取る余白（px）。地が表の罫の幅に収まるので、字が地の縁に
/// 付かないよう、どの行も両端のセルの内側を空ける（design.ts）。
export const TABLE_ACCENT_EDGE = 12;

/// 表の列の幅（px・セルの左右の余白を除く）。design.ts の表の列の幅（先頭の列 26%・項目と金額だけの表の項目 68%・
/// 文の列が混ざる表の途中の数値の列 16% とそのときの先頭の列 20%、残りは等分）と、セルの左右の余白（16px。表の両端の外側は 0、
/// 強調の行のある表では TABLE_ACCENT_EDGE。2 列目以降の数値の列の直後の文の列は、左を 32px 空ける）に合わせる。
function tableWidths(first: Element[], rows: Element[][], centered = false): number[] {
  const n = first.length;
  const isNum = (cell: Element | undefined) => cell?.classList.contains("num") ?? false;
  const pct: (number | null)[] = Array.from({ length: n }, () => null);
  pct[0] = n === 2 && rows.some((r) => isNum(r[1])) ? 0.68 : 0.26;
  if (first.slice(1).some((cell) => !isNum(cell))) {
    for (let i = 1; i < n - 1; i++) if (isNum(first[i])) pct[i] = 0.16;
    if (pct.slice(1).some((x) => x !== null)) pct[0] = 0.2;
  }
  // 値を中央にそろえる表（centeredTable）は、値の列を等分する（途中の数値の列の 16% を外す。行の見出しの列はそのまま）。
  if (centered) for (let i = 1; i < n; i++) pct[i] = null;
  const fixed = pct.reduce<number>((a, b) => a + (b ?? 0), 0);
  const free = pct.filter((x) => x === null).length;
  const rest = free ? Math.max(0, 1 - fixed) / free : 0;
  const pads = cellPads(first, rows);
  return pct.map((x, i) => CONTENT_WIDTH * (x ?? rest) - pads[i]);
}

/// 列ごとのセルの左右の余白の和（px）。左右 16px で、表の両端の外側は 0（強調の行のある表では TABLE_ACCENT_EDGE）。
/// 2 列目以降の数値の列の直後の文の列は、左を 32px 空ける（design.ts の th・td の padding と、先頭・最後の列・数値の列の後ろ・
/// 強調の行のある表の規則）。
function cellPads(first: Element[], rows: Element[][]): number[] {
  const n = first.length;
  const edge = rows.some((cells) => cells[0]?.parentElement?.matches("tbody > tr.accent")) ? TABLE_ACCENT_EDGE : 0;
  const isNum = (cell: Element | undefined) => cell?.classList.contains("num") ?? false;
  return first.map((cell, i) => {
    const left = i === 0 ? edge : i >= 2 && isNum(first[i - 1]) && !isNum(cell) ? 32 : 16;
    return left + (i === n - 1 ? edge : 16);
  });
}

/// 列の幅を見積もる表の行。thead と tbody だけでできていて、どのセルも文だけを持ち、行や列をまたがない 2〜6 列の表に限る。
/// values が偽なら、数値の列（num）と強調の行（tbody の tr.accent）の無い表に限る（文の短い列を狭める表。数値の列のある表は
/// design.ts で列の幅を別に決めている）。真なら、それらのある表も読む（列の幅を中身に合わせる表。強調の行は太字で見積もる）。
/// 字の大きさなどを書き換えた表や、tag のように class で余白・字の大きさの変わる要素を含む表は、1 行の幅を見積もれないので選ばない。
function tableRows(table: Element, values: boolean): Element[][] | null {
  const other = values ? '[class]:not(th, td, tbody > tr[class="accent"])' : "[class]:not(th, td)";
  if (!plainStyle(table) || table.querySelector(other)) return null;
  const groups = Array.from(table.children);
  if (!groups.every((g) => g.tagName === "THEAD" || g.tagName === "TBODY")) return null;
  const rows: Element[][] = [];
  for (const group of groups) {
    for (const row of Array.from(group.children)) {
      const cells = tableCells(row);
      if (!cells) return null;
      rows.push(cells);
    }
  }
  const n = rows[0]?.length ?? 0;
  if (rows.length < 2 || n < 2 || n > 6) return null;
  const plain = (cell: Element) => colSpan(cell) === 1 && (values || !cell.classList.contains("num"));
  return rows.every((r) => r.length === n && r.every(plain)) ? rows : null;
}

/// 列ごとの、1 行で組んだときの最も長いセルの文の幅（px・太字で見積もる）。改行（br）を含むセルは、改行で分けた最も長い行で見る。
function oneLineWidths(rows: Element[][], fontPx: number): number[] {
  return rows[0].map((_, c) => {
    let max = 0;
    for (const row of rows) {
      for (const seg of (inlineText(row[c]) ?? "").split("\n")) max = Math.max(max, textEm(seg, true) * fontPx * 1.04);
    }
    return max;
  });
}

/// 期限・担当・○× のように文の短い列（0 始まり）。等分の幅の 6 割に、短い表の最も大きい字でも 1 行で収まる列を選ぶ。
/// ほかの列に折り返すセルがあるときだけ選ぶ（どの列も 1 行に収まる表は等分のまま、列の頭をそろえて見せる）。
/// 行の見出し（先頭の列）が短い表は選ばない（先頭の列まで中身の幅に詰まり、行の見出しが細い列に押し込まれる）。
function narrowColumns(rows: Element[][]): number[] {
  const widths = tableWidths(rows[0], rows);
  const longest = oneLineWidths(rows, TABLE_FONT[TABLE_FONT.length - 1]);
  // どのセルも空の列（挿入したばかりの列）のある表は詰めない（中身の幅に詰まり、つかめないほど細くなる）。
  if (longest.some((w) => w === 0)) return [];
  const short = longest.map((w, c) => w <= widths[c] * 0.6);
  if (short[0]) return [];
  const narrow = short.flatMap((x, c) => (x ? [c] : []));
  if (narrow.length === 0) return [];
  // 改行（br）で分けた行は折り返しに数えない。
  const wraps = rows.some((row) =>
    row.some((cell, c) => {
      const text = inlineText(cell) ?? "";
      return !narrow.includes(c) && lines(text, widths[c], TABLE_FONT[0], true) > text.split("\n").length;
    }),
  );
  return wraps ? narrow : [];
}

/// 文の短い列を狭めた表・列の幅を中身に合わせた表の列の幅（px・セルの左右の余白を除く。design.ts の data-tnarrow の表は table-layout: auto）。
/// どの列も 1 行に収まれば、余りを 1 行の文の幅に比例して足す。収まらなければ、狭めた列（折り返さない）は 1 行の文の幅にし、
/// ほかの列で残りを 1 行の文の幅に比例して分ける。
function narrowWidths(rows: Element[][], narrow: number[], fontPx: number): number[] {
  const longest = oneLineWidths(rows, fontPx).map((w) => Math.max(w, 1));
  const room = CONTENT_WIDTH - cellPads(rows[0], rows).reduce((a, b) => a + b, 0);
  const total = longest.reduce((a, b) => a + b, 0);
  if (total <= room) return longest.map((w) => (w * room) / total);
  const fixed = narrow.reduce((a, c) => a + longest[c], 0);
  const share = total - fixed;
  return longest.map((w, c) => (narrow.includes(c) ? w : ((room - fixed) * w) / share));
}

/// 列の幅を中身に合わせる表か。決まった列の幅（tableWidths）では、表を描く字の大きさ（px）で折り返すセルがあり、列の幅を 1 行の
/// 文の幅に比例して分ければ、短い表の最も大きい字でもどのセルも 1 行に収まる表に限る（等分や 26% の行の見出しの列のままでは、
/// 短い行の見出しの右が大きく空く横で、強調の行の太字や長い列見出しが 2 行に折れた）。PowerPoint の字の幅の違いでも折れないよう、
/// 1 行の文の幅の和が本文の幅の 95% までの表に限る（16px でだけ収まる長い文の表は、ほかの列が文字数の幅まで細る）。
function contentColumns(rows: Element[][], px: number): boolean {
  const longest = oneLineWidths(rows, TABLE_FONT[TABLE_FONT.length - 1]);
  // どのセルも空の列（挿入したばかりの列）のある表は合わせない（中身の幅に詰まり、つかめないほど細くなる）。
  if (longest.some((w) => w === 0)) return false;
  const room = CONTENT_WIDTH - cellPads(rows[0], rows).reduce((a, b) => a + b, 0);
  if (longest.reduce((a, b) => a + b, 0) > room * 0.95) return false;
  const widths = tableWidths(rows[0], rows);
  // 改行（br）で分けた行は折り返しに数えない。
  return rows.some((row) =>
    row.some((cell, c) => {
      const text = inlineText(cell) ?? "";
      return lines(text, widths[c], px, true) > text.split("\n").length;
    }),
  );
}

/// 表の値（2 列目から）のセルで、値を中央にそろえてよい短さ（字の数）。文の値は「あり」「対応済み」のような印の長さまで、
/// 数値は単位を含めて 6 字まで。
const CENTER_TEXT_MAX = 4;
const CENTER_NUM_MAX = 6;

/// 値を中央にそろえて値の列を等分する表か（design.ts の data-tcenter）。「あり」「なし」のような短い文の列の右に数値の列が
/// 続く比較表では、左寄せの文と右寄せの数値の間が 500px ほど空き、表の右端の数値が行から離れて見えた。値のセルがどれも
/// 短い（文は CENTER_TEXT_MAX 字・数値は CENTER_NUM_MAX 字まで・改行なし）、本文の行が 2 行以上の表に限る（「初年度に集中」の
/// ような文の列は、文の列に幅を回す従来の列の幅のまま）。数値の列は、数字を含むセルの数字の並び（数字を 0 に置き換えた形）が
/// そろい、全角の数字の無い列に限る（桁の違う数値を中央にそろえると位がずれる）。見出しの行は thead か th だけの先頭の行で、
/// それが無い表は先頭の行も値として見る。行や列をまたぐセル・合計の行（tfoot）のある表は rows に来ない（tableRows）。
/// 表・行に寄せを書いた表は、書いた寄せを残すため当てない。
function centeredTable(table: Element, rows: Element[][]): boolean {
  const n = rows[0]?.length ?? 0;
  if (n < 3) return false;
  const inlineAlign = (el: Element) => /text-align/i.test(el.getAttribute("style") ?? "");
  if ([table, ...Array.from(table.querySelectorAll("thead, tbody, tr"))].some(inlineAlign)) return false;
  const headed = table.children[0]?.tagName === "THEAD" || rows[0].every((c) => c.tagName === "TH");
  const body = headed ? rows.slice(1) : rows;
  if (body.length < 2) return false;
  const text = (cell: Element) => (inlineText(cell) ?? "").trim();
  const isNumCell = (cell: Element) => cell.classList.contains("num");
  // 数値の列: 見出しに num があるか、空でない値がすべて num で、num の値が 1 つ以上ある列（空の列は数値の列にしない）。
  const isNum = (c: number) =>
    (headed && isNumCell(rows[0][c])) ||
    (body.some((r) => text(r[c]) && isNumCell(r[c])) && body.every((r) => !text(r[c]) || isNumCell(r[c])));
  const kinds = rows[0].map((_, c) => c > 0 && isNum(c));
  // 文の値の列の右に数値の列がある表に限る（数値の列の右に文の列が続くだけなら、間は 32px で空かない）。
  const textThenNum = kinds.some((num, c) => c > 0 && !num && kinds.slice(c + 1).some(Boolean));
  if (!textThenNum) return false;
  for (let c = 1; c < n; c++) {
    const cells = body.map((r) => text(r[c]));
    const max = kinds[c] ? CENTER_NUM_MAX : CENTER_TEXT_MAX;
    if (cells.some((t) => t.includes("\n") || [...t].length > max)) return false;
    if (kinds[c]) {
      const numbers = cells.filter((t) => /[0-9０-９]/.test(t));
      if (numbers.some((t) => /[０-９]/.test(t))) return false;
      if (new Set(numbers.map((t) => t.replace(/[0-9]/g, "0"))).size > 1) return false;
    }
  }
  return true;
}

/// 表の列の決め方（data-tnarrow に並べる値）。文の短い列を狭める表はその列の番号（1 始まり）、列の幅を中身に合わせるだけの
/// 表は [0]（どの列も折り返しを止めない）、決まった列の幅のままの表は []。px は表を描く字の大きさ（中身に合わせるかを決める）。
function tableColumns(table: Element, px: number): number[] {
  const plain = tableRows(table, false);
  const narrow = plain ? narrowColumns(plain) : [];
  if (narrow.length) return narrow.map((c) => c + 1);
  const rows = tableRows(table, true);
  return rows && contentColumns(rows, px) ? [0] : [];
}

/// スライドの HTML から、表の列の決め方（tableColumns）を決める。本文スライドに表が 1 つだけ、本文の幅いっぱいに置いたときに限る。
/// 表は slideFit の段の字の大きさで描く（字を上げない表は 16px）ので、その大きさで決める。
export function tableNarrow(html: string, doc: Document | undefined = globalThis.document): number[] {
  if (!doc) return [];
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  const sections = Array.from(tpl.content.children).filter((c) => c.tagName === "SECTION");
  if (sections.length !== 1 || !sections[0].classList.contains("layout-content")) return [];
  const tables = sections[0].querySelectorAll("table");
  if (tables.length !== 1 || tables[0].parentElement !== sections[0]) return [];
  return tableColumns(tables[0], tableFont(slideFit(html, doc)));
}

/// 描画面の地に付ける属性（`data-tnarrow="2 3"`・中身に合わせるだけなら `data-tnarrow="0"`）。決まった列の幅のままなら付けない。
export function narrowAttr(cols: number[]): string {
  return cols.length ? ` data-tnarrow="${cols.join(" ")}"` : "";
}

/// スライドの HTML から、表の値を中央にそろえて値の列を等分するか（centeredTable）を決める。tableNarrow と同じく、本文スライドに
/// 表が 1 つだけ、本文の幅いっぱいに置いたときに限り、列の幅を中身に合わせる表（tableNarrow が列を返す表）は除く。
export function tableCenter(html: string, doc: Document | undefined = globalThis.document): boolean {
  if (!doc) return false;
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  const sections = Array.from(tpl.content.children).filter((c) => c.tagName === "SECTION");
  if (sections.length !== 1 || !sections[0].classList.contains("layout-content")) return false;
  const tables = sections[0].querySelectorAll("table");
  if (tables.length !== 1 || tables[0].parentElement !== sections[0]) return false;
  const rows = tableRows(tables[0], true);
  if (!rows || !centeredTable(tables[0], rows)) return false;
  return tableColumns(tables[0], tableFont(slideFit(html, doc))).length === 0;
}

/// 描画面の地に付ける属性（`data-tcenter`）。値を中央にそろえない表なら付けない。
export function centerAttr(on: boolean): string {
  return on ? " data-tcenter" : "";
}

/// 本文スライドの、本文の最後か結論の帯の前に置いた短い表（本文の行が 6 行まで）の字を大きくしてよいか。
/// こうした表は行を残りの高さ（2 行まで 220px・3 行 300px・4 行 360px・5 行 420px・6 行 460px が上限）へ広げるので、行が少ないと 16px の字が広い行の中に
/// 小さく浮いて見えた。字を上げても表がその上限と下端に収まると見積もれたときだけ、一段（18px）・二段（20px）大きくする。
function contentTableFit(section: Element, kids: Element[], head: { h: number; next: number }): SlideFit {
  const rest = kids.slice(head.next);
  const [table, band] = rest;
  if (!table || table.tagName !== "TABLE" || rest.length > 2) return 0;
  // 注記（kids から除いてある）は下端に別に置くので、表と帯の間に 1 つあっても帯は表のすぐ下に来る（bandAfter）。
  if (band && (!band.classList.contains("takeaway") || !bandAfter(table, band))) return 0;
  const groups = Array.from(table.children);
  const bodies = groups.filter((g) => g.tagName === "TBODY");
  const heads = groups.filter((g) => g.tagName === "THEAD");
  if (bodies.length !== 1 || heads.length > 1 || groups.length !== bodies.length + heads.length) return 0;
  if (heads.length && groups[0] !== heads[0]) return 0;
  const headRows = heads.length ? Array.from(heads[0].children) : [];
  const bodyRows = Array.from(bodies[0].children);
  if (headRows.length > 1 || bodyRows.length < 1 || bodyRows.length > 6) return 0;
  const rows: Element[][] = [];
  for (const row of [...headRows, ...bodyRows]) {
    const cells = tableCells(row);
    if (!cells) return 0;
    rows.push(cells);
  }
  // 列の幅は先頭の行で決まる（table-layout: fixed）ので、先頭の行は列をまたがない。ほかの行は合計の行のように
  // 列をまたいでよいが、またいだ列の数を足すと先頭の行の列の数にそろう。
  const spans = rows.map((r) => r.map((cell) => colSpan(cell) ?? 1));
  const n = rows[0].length;
  if (n < 2 || spans[0].some((x) => x !== 1) || spans.some((r) => r.reduce((a, b) => a + b, 0) !== n)) return 0;
  // 文の短い列を狭めた表・列の幅を中身に合わせた表（tableNarrow と同じ判定）は、字の大きさの段ごとに列の幅が変わる。
  // 中身に合わせるかもその段の字の大きさで決まる。
  // 値を中央にそろえる表（tableCenter と同じ判定）は、中身に合わせない段で値の列を等分する。
  const plainRows = tableRows(table, true);
  const centered = Boolean(plainRows && centeredTable(table, plainRows));
  const even = tableWidths(rows[0], rows, centered);
  const widthsAt = (px: number) => {
    const cols = tableColumns(table, px);
    return cols.length ? narrowWidths(rows, cols.filter((c) => c > 0).map((c) => c - 1), px) : even;
  };
  if (TABLE_FONT.some((px) => widthsAt(px).some((w) => w <= 0))) return 0;
  /// 行 i の c 番目のセルの文の幅。またいだ列の幅と、その間のセルの左右の余白（16px×2）を足す。
  const cellWidthsAt = (widths: number[]) =>
    rows.map((cells, i) => {
      let col = 0;
      return cells.map((_, c) => {
        const span = spans[i][c];
        const w = widths.slice(col, col + span).reduce((a, b) => a + b, 0) + 32 * (span - 1);
        col += span;
        return w;
      });
    });
  // 見出しの行は上の余白 0・下 12 と太い下罫 3、本文の行は上下の余白 12×2 と下罫 1（5 行以上の表は余白を 8×2 に詰める）。
  // 太字の行もあるので、すべて太字で見積もる。
  const rowPad = bodyRows.length >= 5 ? 17 : 25;
  const height = (level: 0 | 1 | 2): number => {
    const px = TABLE_FONT[level];
    const cellWidths = cellWidthsAt(widthsAt(px));
    let h = 0;
    rows.forEach((cells, i) => {
      const tallest = Math.max(...cells.map((cell, c) => lines(inlineText(cell) ?? "", cellWidths[i][c], px, true)));
      h += tallest * px * 1.6 + (i < headRows.length ? 15 : rowPad);
    });
    return h;
  };
  const cap = TABLE_FILL_CAP.find(([rows]) => bodyRows.length <= rows)?.[1];
  if (cap === undefined) return 0;
  // 帯の上の間は、表では 48px（takeawayHeight は手順の 32px で見積もる）。帯が無ければ表の下の余白 32px。
  const takeaway = band ? takeawayHeight(band) : 0;
  if (takeaway === null) return 0;
  const after = band ? takeaway + 16 : 32;
  return largest(contentLimit(section), (level) => {
    const h = height(level);
    return h <= cap - SLACK ? head.h + h + after : null;
  });
}

/// 本文スライドの、本文が素の箇条 1 つだけ（後ろは注記と結論の帯 1 つまで）のとき、箇条の字を上げる段。
/// 見出し・導入文・箇条・帯を見積もり、上げても下端に収まるときだけ上げる。目次などクラスの付いた箇条は
/// 自前の字の大きさを持つので上げない。
function contentListFit(section: Element, kids: Element[], head: { h: number; next: number }): SlideFit {
  const rest = kids.slice(head.next);
  const [list, band] = rest;
  if (!list || (list.tagName !== "UL" && list.tagName !== "OL") || list.getAttribute("class") || rest.length > 2) return 0;
  if (band && (!band.classList.contains("takeaway") || !bandAfter(list, band))) return 0;
  const items = list.children.length;
  if (items < 1 || items > LIST_MAX) return 0;
  // 帯の上の間は、箇条では 48px（takeawayHeight は手順の 32px で見積もる）。
  const takeaway = band ? takeawayHeight(band) : 0;
  if (takeaway === null) return 0;
  const after = band ? takeaway + 16 : 0;
  return largest(contentLimit(section), (level) => {
    if (level === 2 && (items > LIST_LARGE_MAX || band)) return null;
    const h = bodyHeight([list], CONTENT_WIDTH, LIST_BODY[level]);
    // 長い片仮名の語などで折り返しを少なく見積もっても帯の上の間が縮まないよう、上げた字の 1 行分を余らせる。
    const spare = LIST_BODY[level] * 1.8;
    return h === null ? null : head.h + h + items * (LIST_GAP[level] - LIST_GAP[0]) + spare + after;
  });
}

/// 本文スライドの段組・手順を箱にしてよいか（短い表・箇条は字を大きくしてよいか）。
function contentFit(section: Element): SlideFit {
  const kids = Array.from(section.children).filter((c) => !isFootnote(c));
  if (!kids.every(plainStyle)) return 0;
  const head = headHeight(kids);
  if (!head) return 0;
  return (
    contentColsFit(section, kids, head) ||
    contentRowStepsFit(section, kids, head) ||
    contentColumnStepsFit(section, kids, head) ||
    contentTableFit(section, kids, head) ||
    contentListFit(section, kids, head)
  );
}

/// スライドの HTML から、字を大きくする段を決める。対象外のレイアウト・見積もれない中身は 0。
export function slideFit(html: string, doc: Document | undefined = globalThis.document): SlideFit {
  if (!doc) return 0;
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  const sections = Array.from(tpl.content.children).filter((c) => c.tagName === "SECTION");
  if (sections.length !== 1) return 0;
  const section = sections[0];
  // スライド全体に書いた書式（行の高さ・余白など）は中の文すべてに効くので、それも確かめる。
  if (!safeStyle(section)) return 0;
  if (section.classList.contains("layout-split")) return splitFit(section);
  if (section.classList.contains("layout-message")) return messageFit(section);
  if (section.classList.contains("layout-quote")) return quoteFit(section);
  if (section.classList.contains("layout-center")) return centerFit(section);
  if (section.classList.contains("layout-content")) return contentFit(section);
  return 0;
}

/// 数値のカードの数値を縮める段（0 = 従来の大きさ）。描画面の地に data-stat として付ける。
export type StatFit = 0 | 1 | 2 | 3 | 4;

/// 段ごとの数値の大きさ（カードの中の幅に対する割合・cqi）。0 段は design.ts の既定（min(96px, 30cqi)）と同じ。
/// 割合で決めるので、段組の列数・カードの幅によらず、同じ段なら数値がカードの幅に占める割合は同じになる。
const STAT_CQI = [30, 26, 22, 19, 16] as const;
/// 数値のカードの数値の字間（design.ts の letter-spacing と合わせる）と、単位の大きさ・前の間（数値に対する比）。
const STAT_TRACKING = -0.03;
const STAT_UNIT = 0.3;
const STAT_UNIT_GAP = 0.12 * STAT_UNIT;
/// 数値の大きさの上限（px）と、段組の間・カードの左右の余白（design.ts の .cols の gap・.card の padding と合わせる）。
const STAT_MAX_PX = 96;
const COLS_GAP = 40;
const CARD_PAD_X = 28 * 2;

/// 数値の字の幅（em）。数字・区切りは書体による差を見込んで、描いて測った幅（数字 0.56・区切り 0.29）より広めに取る。
/// % は和文に近い幅（0.93）なので、記号の既定（0.5）では足りない。
function statCharEm(code: number): number {
  if (code >= 0x30 && code <= 0x39) return 0.6;
  if (code === 0x2c || code === 0x2e) return 0.32;
  if (code === 0x25) return 0.96;
  return charWidth(code);
}

/// 数値のカードの数値・単位の太さ（design.ts の font-weight と合わせる）。
const STAT_WEIGHT = 600;

let statCtx: CanvasRenderingContext2D | null | undefined;

/// 描く環境の書体で測った字の幅（em・字間を含まない）。測れない環境（canvas の無い環境）では null。
/// 数字の幅は書体で 1 割以上違う（入っている書体によっては、太字の数字が 0.7em ほどになる）。字の幅の表だけでは
/// 見積もりが足りず単位の前で折れたので、測れる環境では測った幅と表の幅の大きい方を取る。見出しの書体はテーマで
/// 変わるので、ゴシックと明朝の両方で測って大きい方を取る。同じ端末の描画面はどれも同じ書体で描くので、段もそろう。
function measuredEm(doc: Document, text: string, weight: number): number | null {
  if (statCtx === undefined) {
    try {
      statCtx = doc.createElement("canvas").getContext("2d");
    } catch {
      statCtx = null;
    }
  }
  if (!statCtx) return null;
  let em = 0;
  for (const stack of [SANS, SERIF]) {
    statCtx.font = `${weight} 100px ${stack}`;
    em = Math.max(em, statCtx.measureText(text).width / 100);
  }
  return em;
}

/// 字の並び（空白の連なりは 1 字の空白にしたもの）の幅（em）。
function statTextEm(text: string, tracking: number, doc: Document, weight = STAT_WEIGHT): number {
  const chars = Array.from(text);
  const table = chars.reduce((em, ch) => em + statCharEm(ch.codePointAt(0) ?? 0), 0);
  const measured = chars.length ? measuredEm(doc, text, weight) : null;
  return Math.max(table, measured ?? 0) + tracking * chars.length;
}

/// 数値の字の組み方（字間・単位の大きさと前の間は数値の字の大きさに対する比）。
/// autospace は、数値の中の和文と英数字の境に描画面が入れる間（text-autospace・1/8em）を見込むか。
type ValueStyle = { tracking: number; unit: number; unitGap: number; weight: number; autospace?: boolean };
/// 数値のカードの数値も、単位の span に入れない和文（3分10秒・2万9,400）は数字との境に間が入る（単位の span は
/// design.ts で間を止めている）。見込まないと、「3分10秒」は収まると見積もった段で 3 か所の間（0.375em）だけはみ出して
/// 「秒」が次の行へ折れた。
const STAT_STYLE: ValueStyle = { tracking: STAT_TRACKING, unit: STAT_UNIT, unitGap: STAT_UNIT_GAP, weight: STAT_WEIGHT, autospace: true };
/// 和文と英数字の境（text-autospace が 1/8em の間を入れる所）の数。
const AUTOSPACE_EDGE = /[A-Za-z0-9][\p{scx=Han}\p{scx=Hiragana}\p{scx=Katakana}]|[\p{scx=Han}\p{scx=Hiragana}\p{scx=Katakana}][A-Za-z0-9]/gu;
function autospaceEm(text: string): number {
  // 境は 1 字ずつ重ねて数える（「1万2」の 2 か所を取りこぼさない）。
  let n = 0;
  for (let i = 0; i + 1 < text.length; i++) if (text.slice(i, i + 2).match(AUTOSPACE_EDGE)) n++;
  return n / 8;
}

/// 数値（単位を含む）の幅（数値の字の大きさを 1 とした em）。見積もれない中身（改行・字の大きさの指定など）なら null。
function statEm(value: Element, doc: Document, style: ValueStyle = STAT_STYLE): number | null {
  const raw = rawText(value);
  // 小さい字（small・sub・sup）は大きさの比を決めにくいので見積もらない。
  if (raw === null || raw.includes("\n") || !plainStyle(value) || value.querySelector("small, sub, sup")) return null;
  const units = Array.from(value.querySelectorAll(".unit"));
  // 空白の連なりは 1 字の空白として描かれ、描かれないのは値の先頭と末尾の空白だけ。数値と単位の間の空白は、
  // 数値の後ろにあれば数値の大きさで、単位の先頭にあれば単位の大きさで 1 字として描かれる（そこが折り返しの位置になる）。
  const collapse = (t: string) => t.replace(/\s+/g, " ");
  let numText = collapse(units.reduce((t, u) => t.replace(u.textContent ?? "", ""), value.textContent ?? "")).trimStart();
  let unitText = collapse(units.map((u) => u.textContent ?? "").join("")).trimEnd();
  if (!unitText.trim()) {
    numText = numText.trimEnd();
    unitText = "";
  } else if (numText.endsWith(" ") || !numText) {
    unitText = unitText.trimStart();
  }
  const unitEm = unitText ? style.unitGap + statTextEm(unitText, 0, doc, style.weight) * style.unit : 0;
  return statTextEm(numText, style.tracking, doc, style.weight) + (style.autospace ? autospaceEm(numText) : 0) + unitEm;
}

/// カードの中の幅（px）。本文スライドの本文直下・段組のカードだけ見積もり、ほかの置き場所は null。
function statCardWidth(card: Element): number | null {
  const parent = card.parentElement;
  if (!parent) return null;
  if (parent.classList.contains("layout-content")) return CONTENT_WIDTH - CARD_PAD_X;
  if (!parent.classList.contains("cols") || !parent.parentElement?.classList.contains("layout-content")) return null;
  const cols = Array.from(parent.children);
  if (!cols.every(safeStyle)) return null;
  // 段は等分（.grow は 2 倍）。
  const weight = (el: Element) => (el.classList.contains("grow") ? 2 : 1);
  const total = cols.reduce((sum, el) => sum + weight(el), 0);
  return ((CONTENT_WIDTH - COLS_GAP * (cols.length - 1)) * weight(card)) / total - CARD_PAD_X;
}

/// 数値の幅（em）が、カードの中の幅に収まる段。数値は min(96px, 割合) なので、幅の分からないカードは上限を見込まない。
/// 幅の 97% までに収める（数値は中央に揃えるので、左右の余白が少し減るだけで済む）。
function statLevel(em: number, widthPx: number | null): number {
  const fits = (cqi: number) =>
    widthPx === null ? cqi * em <= 97 : Math.min(STAT_MAX_PX, (cqi * widthPx) / 100) * em <= widthPx * 0.97;
  const level = STAT_CQI.findIndex(fits);
  return level < 0 ? STAT_CQI.length - 1 : level;
}

/// 数値のカードの数値が、数の途中や単位の前で折れずにカードの幅に収まる段。スライドの数値はすべて同じ段にし、
/// 隣り合うカードの数値の大きさをそろえる。一番小さい段でも収まらなければ一番小さい段にする。
export function statFit(html: string, doc: Document | undefined = globalThis.document): StatFit {
  if (!doc) return 0;
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  let level = 0;
  for (const value of Array.from(tpl.content.querySelectorAll(":is(.card, .card-accent) > .stat-value"))) {
    const em = statEm(value, doc);
    if (em !== null && value.parentElement) level = Math.max(level, statLevel(em, statCardWidth(value.parentElement)));
  }
  return level as StatFit;
}

/// 横棒の値の字の組み方（design.ts の .hbar-value・.unit と合わせる。単位は 0.6em で、前に単位の 0.08em の間）。
const HBAR_STYLE: ValueStyle = { tracking: 0, unit: 0.6, unitGap: 0.08 * 0.6, weight: 800, autospace: true };
/// 横棒の値の幅を取っておく刻み（値の字の大きさに対する em）と、その上限の段（20em。文で書いた長い値も越えない）。
const HBAR_VALUE_STEP = 0.25;
const HBAR_VALUE_MAX = 80;

/// 見積もれない横棒の値（改行・字の大きさの指定など）の幅（em）。行ごとに、単位も値の大きさのまま測った一番広い行。
function hbarLinesEm(value: Element, doc: Document): number {
  const copy = value.cloneNode(true) as Element;
  for (const br of Array.from(copy.querySelectorAll("br"))) br.replaceWith("\n");
  const lines = (copy.textContent ?? "").split("\n").map((t) => t.replace(/\s+/g, " ").trim());
  return Math.max(0, ...lines.map((t) => statTextEm(t, 0, doc, HBAR_STYLE.weight) + autospaceEm(t)));
}

/// 横棒の値を棒の端に置くため、棒の右に取っておく幅（値の字の大きさの HBAR_VALUE_STEP em を 1 とした段）。スライドの
/// 横棒の値のうち一番広いものに合わせる（一番長い棒の値でも、図の右端を越えない）。横棒が無ければ 0（付けない）。
/// スライドに横棒を 2 つ置いたときも、広い方の値に合わせる（狭い値の横棒は棒が少し短くなるが、どちらも右端を越えない）。
export function hbarFit(html: string, doc: Document | undefined = globalThis.document): number {
  if (!doc) return 0;
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  let em = 0;
  for (const value of Array.from(tpl.content.querySelectorAll(".hbar > .hbar-value"))) {
    em = Math.max(em, statEm(value, doc, HBAR_STYLE) ?? hbarLinesEm(value, doc));
  }
  return em ? Math.min(HBAR_VALUE_MAX, Math.ceil(em / HBAR_VALUE_STEP)) : 0;
}

/// 描画面の地に付ける属性（`data-hval="13"`）。0 なら付けない。
export function hbarAttr(fit: number): string {
  return fit ? ` data-hval="${fit}"` : "";
}

/// 縦棒・折れ線の 100% の高さ（px。design.ts のグラフの既定）。
export const CHART_BAR_MAX = 240;
/// 段組の中の縦棒・折れ線を低くするときの、100% の高さの下限と刻み（px）。
export const COLS_CHART_MIN = 120;
export const COLS_CHART_STEP = 8;
/// 段組の段の中の、グラフの外の高さ（px。描いて測った値）。縦棒は値の行・ラベル 1 行・軸・下の余白で 86、折れ線は 99。
/// 小見出し 1 行で 67（2 行目からは 22px×1.45 の行ずつ）、ラベルは 2 行目から 16px×1.5 の行ずつ、
/// グラフの下の段落は 18px×1.8 の行と上の間 11。
const COLS_CHART_FRAME = { bar: 86, line: 99 } as const;
const COLS_H3_FIRST = 67;

/// 縦棒・折れ線の列のラベル（16px）の行数。列が細く文節の折り返しを見込めない（lines が Infinity）ときは、字の幅を
/// 列の幅で割った行数とする（ラベルは短い語で、細い列では字の途中で折れる）。
function labelLines(text: string, widthPx: number): number {
  const n = lines(text, widthPx, 16);
  if (Number.isFinite(n)) return n;
  return text.split("\n").reduce((sum, seg) => sum + Math.max(1, Math.ceil((textEm(seg, false) * 16 * 1.04) / (widthPx * 0.97))), 0);
}

/// 段組の段のうち、縦棒か折れ線を持つ段の高さを「棒の 100% の高さ × r ＋ h」として見積もる。h はグラフの外の高さ、
/// r は最も高い棒（目標の線を含む）の割合で、縦棒の段の高さは最も高い棒で決まる（折れ線は常に 1）。小見出し・グラフ・
/// 段落の並び（小見出しは先頭に 1 つまで、グラフは 1 つ、段落はグラフの後ろ）だけを見積もり、グラフが無い段は r = 0、
/// 見積もれない段は null。
function colsChartFixed(col: Element, widthPx: number): { h: number; r: number } | null {
  const kids = Array.from(col.children);
  const at = kids.findIndex((k) => k.classList.contains("chart") || k.classList.contains("line-chart"));
  if (at < 0) return { h: 0, r: 0 };
  const chart = kids[at];
  const line = chart.classList.contains("line-chart");
  const before = kids.slice(0, at);
  if (before.length > 1 || (before.length === 1 && before[0].tagName !== "H3")) return null;
  let h = line ? COLS_CHART_FRAME.line : COLS_CHART_FRAME.bar;
  if (before.length === 1) {
    const t = inlineText(before[0]);
    if (t === null) return null;
    h += COLS_H3_FIRST + (lines(t, widthPx, 22, true) - 1) * 22 * 1.45;
  }
  const cols = Array.from(chart.children).filter((c) => c.classList.contains(line ? "line-col" : "chart-col"));
  if (cols.length === 0) return null;
  let labelRows = 1;
  for (const c of cols) {
    const label = c.querySelector(line ? ":scope > .line-label" : ":scope > .chart-label");
    const t = label ? inlineText(label) : "";
    if (t === null) return null;
    if (t) labelRows = Math.max(labelRows, labelLines(t, widthPx / cols.length));
  }
  h += (labelRows - 1) * 16 * 1.5;
  for (const p of kids.slice(at + 1)) {
    const t = p.tagName === "P" && !p.getAttribute("class") ? inlineText(p) : null;
    if (t === null) return null;
    h += lines(t, widthPx, 18) * 18 * 1.8 + 11;
  }
  if (line) return { h, r: 1 };
  // 棒の既定（h-N の無い棒）は 50%。目標の線も、その高さまで段を押し上げる。
  const pct = (el: Element | null) => {
    const m = el ? Array.from(el.classList).map((c) => /^h-(\d+)$/.exec(c)).find(Boolean) : null;
    return m ? Math.min(100, Number(m[1])) : 50;
  };
  let top = 0;
  for (const c of cols) top = Math.max(top, pct(c.querySelector(":scope > .chart-bar")));
  const target = chart.querySelector(":scope > .chart-target");
  if (target) top = Math.max(top, pct(target));
  return { h, r: top / 100 };
}

/// 本文スライドの段組の中の縦棒・折れ線の、100% の棒の高さ（px）。見出し・導入文・結論の帯と合わせて下端に収まらないと
/// 見積もったときだけ、収まる高さを COLS_CHART_STEP 刻み・COLS_CHART_MIN までで返す。収まるなら 0（既定の高さ）。
/// 段組の段は高さを自分で縮められず、2 行の導入文・小見出し・帯を合わせると、帯が下の余白に食い込んだ。
/// 帯の上の間（32px）は縮められるので、見積もりの誤差はそこで吸う。グラフの無い段は数えない（その段が高いときは、
/// グラフを低くしても段組は低くならない）。行数を見積もれない文（Infinity）があれば、低くせずに 0 を返す。
export function colsChartFit(html: string, doc: Document | undefined = globalThis.document): number {
  if (!doc) return 0;
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  const sections = Array.from(tpl.content.children).filter((c) => c.tagName === "SECTION");
  if (sections.length !== 1 || !sections[0].classList.contains("layout-content")) return 0;
  const section = sections[0];
  const kids = Array.from(section.children).filter((c) => !isFootnote(c));
  if (!safeStyle(section) || !kids.every(plainStyle)) return 0;
  // 見出し・導入文・帯の行数は多めに数えない見積もりにする（1 行の導入文を 2 行と数え、グラフを低くしすぎた）。
  const head = headHeight(kids, true);
  if (!head) return 0;
  const rest = kids.slice(head.next);
  const [cols, band] = rest;
  if (!cols || cols.tagName !== "DIV" || cols.className !== "cols" || rest.length > 2) return 0;
  if (band && (!band.classList.contains("takeaway") || !bandAfter(cols, band))) return 0;
  const columns = Array.from(cols.children);
  if (columns.length < 2 || columns.length > 4) return 0;
  if (columns.some((c) => c.tagName !== "DIV" || !["", "grow"].includes(c.getAttribute("class") ?? ""))) return 0;
  // 段は等分（.grow は 2 倍）。段の間は 40px。
  const weight = (el: Element) => (el.classList.contains("grow") ? 2 : 1);
  const total = columns.reduce((sum, el) => sum + weight(el), 0);
  const charts: { h: number; r: number }[] = [];
  for (const col of columns) {
    const c = colsChartFixed(col, ((CONTENT_WIDTH - COLS_GAP * (columns.length - 1)) * weight(col)) / total);
    if (c === null || !Number.isFinite(c.h)) return 0;
    if (c.r > 0) charts.push(c);
  }
  if (charts.length === 0) return 0;
  // 帯の前は段組の下の余白 16 と、帯の上の間（takeawayHeight に含めた 32）。
  const takeaway = band ? takeawayHeight(band, true) : 0;
  if (takeaway === null) return 0;
  const room = contentLimit(section) + CONTENT_SLACK - head.h - (band ? 16 + takeaway : 0);
  if (!Number.isFinite(room)) return 0;
  // 各段が room に収まる、100% の棒の高さの上限。
  const fit = Math.min(...charts.map((c) => (room - c.h) / c.r));
  if (fit >= CHART_BAR_MAX) return 0;
  return Math.max(COLS_CHART_MIN, Math.floor(fit / COLS_CHART_STEP) * COLS_CHART_STEP);
}

/// 描画面の地に付ける属性（`data-cchart="168"`）。0 なら付けない。
export function colsChartAttr(px: number): string {
  return px ? ` data-cchart="${px}"` : "";
}

/// 描画面の地に付ける属性（`data-stat="1"`）。0 段なら付けない。
export function statAttr(fit: StatFit): string {
  return fit ? ` data-stat="${fit}"` : "";
}

/// 描画面の地に付ける属性（`data-fit="1"`）。0 段なら付けない。
export function fitAttr(fit: SlideFit): string {
  return fit ? ` data-fit="${fit}"` : "";
}

/// 段ごとの字の大きさ（slideCss の root に data-fit・data-stat が付いたときだけ効く）。data-fit の段が付くのは、見積もった段の
/// 中身が素の段落・箇条・小見出しだけのときなので、段落はクラスで選り分けない（エディタはなぞった要素に
/// 一時的なクラスを付け、外した後も空の class 属性が残る。`:not([class])` ではそこで大きさが戻った）。
/// クラスの無い箇条（空の class 属性と、エディタがなぞった・選んだ要素に一時的に付ける gjs- のクラスだけのものを含む）。
/// 目次・手順などクラスの付いた箇条（エディタが選ぶと "steps gjs-selected" になる）は除く。
const PLAIN_LIST = ':not([class]:not([class=""]):not([class^="gjs-"]))';

export function fitCss(r: string): string {
  // 数値のカードの数値を縮める段（statFit）。
  const stat = STAT_CQI.slice(1)
    .map((cqi, i) => `
${r}[data-stat="${i + 1}"] :is(.card, .card-accent) > .stat-value { font-size: min(96px, ${cqi}cqi); }`)
    .join("");
  // 横棒の値の幅を取っておく段（hbarFit）。
  const hval = Array.from({ length: HBAR_VALUE_MAX }, (_, i) => `
${r}[data-hval="${i + 1}"] .hbars { --hbar-reserve: calc(${(i + 1) * HBAR_VALUE_STEP} * var(--hbar-value-size)); }`).join("");
  return ([1, 2] as const)
    .map(
      (level) => `
${r}[data-fit="${level}"] .layout-split > :not(.panel) > :is(ul, ol, p:not(.footnote, .small)) { font-size: ${SPLIT_BODY[level]}px; }
${r}[data-fit="${level}"] .layout-split > :not(.panel) > h3 { font-size: ${SPLIT_H3[level]}px; }
${r}[data-fit="${level}"] :is(.layout-message, .layout-center) .statement { font-size: ${STATEMENT[level]}px; }
${r}[data-fit="${level}"] .layout-message > .cols > :not(.grow) > :is(ul, ol, p:not(.small)) { font-size: ${MESSAGE_BODY[level]}px; }
${r}[data-fit="${level}"] .layout-quote > blockquote { font-size: ${QUOTE[level]}px; }
${r}[data-fit="${level}"] .layout-quote > .quote-by { font-size: ${QUOTE_BY[level]}px; }
${r}[data-fit="${level}"] .layout-content > table { font-size: ${TABLE_FONT[level]}px; }
${r}[data-fit="${level}"] .layout-content > :is(ul, ol)${PLAIN_LIST} { font-size: ${LIST_BODY[level]}px; }
${r}[data-fit="${level}"] .layout-content > :is(ul, ol)${PLAIN_LIST} > li { margin-bottom: ${LIST_GAP[level]}px; }`,
    )
    .join("") +
    // 箱にした見出し付きの段組は 2 段だけ字を上げる（1 段は箱にするだけ）。添え書きは小さいまま。
    `
${r}[data-fit="2"] .layout-content > .cols > div > p:not(.small, .footnote), ${r}[data-fit="2"] .layout-content > .cols > div > :is(ul, ol):not([class]:not([class=""])) > li { font-size: ${COLS_BODY[2]}px; }
${r}[data-fit="2"] .layout-content > .cols:has(> :nth-child(3)) > div > p:not(.small, .footnote),
${r}[data-fit="2"] .layout-content > .cols:has(> :nth-child(3)) > div > :is(ul, ol):not([class]:not([class=""])) > li { font-size: ${COLS_BODY_NARROW[2]}px; }
${r}[data-fit="2"] .layout-content > .cols > div > h3 { font-size: ${COLS_H3[2]}px; }` +
    stat +
    hval;
}
