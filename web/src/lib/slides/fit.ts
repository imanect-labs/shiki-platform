// 短い文を大きく見せる（左右分割の本文・メッセージと締めの言い切り・引用）。
//
// 字を固定量で大きくすると、従来ぎりぎり収まっていた長い文が下端を越えて黙って切れる。かといって
// 描画して測ることもできない（閲覧・一覧・発表の枠はスクリプトの動かない砂箱で、親からは中を測れない）。
// そこで、HTML の文字から行数を見積もり、大きくしても余裕を持って収まるときだけ一段・二段大きくする。
// 見積もりは字の並びだけで決まる純粋な計算なので、どの描画面（閲覧・発表・一覧・エディタ・PDF・pptx）でも
// 同じ段になる。見積もりは常に多め（行は短く・字は広く）に取り、迷ったら大きくしない。

/// 大きくする段（0 = 従来の大きさ）。描画面の地（slideCss の root）に data-fit として付ける。
export type SlideFit = 0 | 1 | 2;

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
/// 結論の帯が続く横並びの手順を箱にしたときの見出し・文の大きさ（1 段は既定のまま、2 段で一段上げる）。
const ROW_STEP_TITLE = [22, 22, 24] as const;
const ROW_STEP_TEXT = [16, 16, 18] as const;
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
function lines(text: string, widthPx: number, fontPx: number, bold = false): number {
  let total = 0;
  for (const seg of text.split("\n")) {
    const px = textEm(seg, bold) * fontPx * 1.04;
    if (px <= widthPx * 0.97) {
      total += 1;
      continue;
    }
    const per = widthPx - fontPx * 2.5;
    if (per <= fontPx) return Number.POSITIVE_INFINITY;
    total += Math.ceil(px / per);
  }
  return total;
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
function bodyHeight(blocks: Element[], widthPx: number, fontPx: number, h3Px = 22): number | null {
  let h = 0;
  let prev: Element | null = null;
  for (const el of blocks) {
    if (plainP(el)) {
      const t = inlineText(el);
      if (t === null) return null;
      h += lines(t, widthPx, fontPx) * fontPx * 1.8 + 10;
    } else if (el.tagName === "P" && el.getAttribute("class") === "small") {
      // 小さい字の添え書き（14px）は段を上げても大きくしない（fitCss で除く）ので、その大きさのまま見積もる。
      const t = inlineText(el);
      if (t === null) return null;
      h += lines(t, widthPx, 14) * 14 * 1.8 + 10;
    } else if (el.tagName === "UL" || el.tagName === "OL") {
      // 行頭の記号の幅（padding-left 1.3em ＋ 項目の 0.2em）を除いた幅で折り返す。
      const inner = widthPx - fontPx * 1.5;
      for (const li of Array.from(el.children)) {
        if (li.tagName !== "LI") return null;
        const t = inlineText(li);
        if (t === null) return null;
        h += lines(t, inner, fontPx) * fontPx * 1.8 + 6;
      }
      h += 10;
    } else if (el.tagName === "H3") {
      const t = inlineText(el);
      if (t === null) return null;
      const after = prev && (prev.tagName === "P" || prev.tagName === "UL" || prev.tagName === "OL") ? 24 : 0;
      h += after + lines(t, widthPx, h3Px, true) * h3Px * 1.45 + 8;
    } else return null;
    prev = el;
  }
  return h;
}

const isFootnote = (el: Element) => el.classList.contains("footnote");

/// 中身が収まる高さの上限。注記（.footnote）は下端（bottom 56px・12px の字）に別に置かれ、中身は上下の
/// 中央に寄るので、注記の行が増えた分の 2 倍だけ中身の高さを詰める（中身の下端が注記に重ならないように）。
function limit(footnotes: Element[], widthPx: number): number {
  let rows = 0;
  for (const el of footnotes) rows = Math.max(rows, lines(el.textContent ?? "", widthPx, 12));
  const above = 2 * (720 / 2 - 56 - rows * 12 * 1.6 - 16);
  return Math.min(AVAILABLE - SLACK, above);
}

/// 3 段の候補のうち、上限に収まる最大の段。
function largest(max: number, height: (level: SlideFit) => number | null): SlideFit {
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
  // 色面 42% の残り（1280 × 0.58）から、左右の余白 72×2 を除いた幅。
  const width = 1280 * 0.58 - 144;
  const blocks = Array.from(body.children).filter((c) => !isFootnote(c));
  if (blocks.length === 0) return 0;
  const max = limit(Array.from(body.children).filter(isFootnote), width);
  return largest(max, (level) => bodyHeight(blocks, width, SPLIT_BODY[level], SPLIT_H3[level]));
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
/// 注記（下端から 56px・12px の字）が 2 行以上に折り返すと注記の上端が上がるので、中身はその 16px 上で止める。
function contentLimit(section: Element): number {
  const footnotes = Array.from(section.children).filter(isFootnote);
  let bottom = 72;
  if (footnotes.length) {
    let rows = 0;
    for (const el of footnotes) rows = Math.max(rows, lines(el.textContent ?? "", CONTENT_WIDTH, 12));
    bottom = Math.max(104, 56 + rows * 12 * 1.6 + 16);
  }
  return 720 - 80 - bottom - CONTENT_SLACK;
}

/// 本文スライドの頭（見出し・導入文）の高さと、その次の子の位置。見積もれなければ null。
/// 先頭の章の札（.eyebrow）は見出しの上の余白に重ねて置く（position: absolute）ので、高さに数えない。
function headHeight(kids: Element[]): { h: number; next: number } | null {
  let h = 0;
  let i = 0;
  if (kids[i]?.classList.contains("eyebrow")) {
    if (inlineText(kids[i]) === null) return null;
    i++;
  }
  if (kids[i]?.tagName !== "H2") return null;
  const title = inlineText(kids[i]);
  if (title === null) return null;
  h += lines(title, CONTENT_WIDTH, 32, true) * 32 * 1.4 + 32;
  i++;
  if (kids[i]?.classList.contains("lead")) {
    const t = inlineText(kids[i]);
    if (t === null) return null;
    h += lines(t, Math.min(CONTENT_WIDTH, 62 * 18), 18) * 18 * 1.8 + 20;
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
  const tallest = (level: 1 | 2): number | null => {
    let max = 0;
    for (const col of columns) {
      const h = bodyHeight(Array.from(col.children), width, body[level], COLS_H3[level]);
      if (h === null) return null;
      max = Math.max(max, h);
    }
    return max;
  };
  // 箱の上下の余白と罫は段ごとに COLS_BOX_PAD。
  const fits = (h: number | null, level: 1 | 2) => h !== null && head.h + h + COLS_BOX_PAD[level] + band <= contentLimit(section);
  // 文が短く、一段上げても 340px に収まるなら字を上げる（短い文が箱の上に寄り、下の 6 割が空いていた）。字を上げた箱は 240px を
  // 目安にし（design.ts の colsBox）、中身がそれより多ければ中身の高さまで伸びる。
  // 目次などクラスの付いた箇条は自前の字の大きさを持つので、字を上げる段にはしない（箱にするだけ）。
  const styledList = columns.some((col) => Array.from(col.children).some((el) => (el.tagName === "UL" || el.tagName === "OL") && el.getAttribute("class")));
  const larger = styledList ? null : tallest(2);
  if (larger !== null && larger + COLS_BOX_PAD[2] <= COLS_BOX && fits(larger, 2)) return 2;
  return fits(tallest(1), 1) ? 1 : 0;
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
function takeawayHeight(el: Element): number | null {
  const t = inlineText(el);
  return t === null ? null : lines(t, CONTENT_WIDTH - 62, 18, true) * 18 * 1.6 + 36 + 32;
}

/// 手順が本文の最後か、後ろに結論の帯だけが続くか。手順と帯（無ければ null）を返す。
function stepsAtEnd(kids: Element[], next: number, className: string): { steps: Element; band: Element | null } | null {
  const rest = kids.slice(next);
  const [steps, band] = rest;
  if (!steps || steps.tagName !== "DIV" || steps.className !== className || rest.length > 2) return null;
  if (band && !band.classList.contains("takeaway")) return null;
  return { steps, band: band ?? null };
}

/// 本文スライドの、横並びの手順の後に結論の帯が続くとき、手順を淡い地の箱にしてよいか（2 = 箱にして字を少し大きくする、
/// 1 = 箱にするだけで字は既定のまま）。箱の余白で文の幅が狭まるので、帯まで含めて下端に収まると見積もれたときだけにする。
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

/// 本文スライドの段組・手順を箱にしてよいか。
function contentFit(section: Element): SlideFit {
  const kids = Array.from(section.children).filter((c) => !isFootnote(c));
  if (!kids.every(plainStyle)) return 0;
  const head = headHeight(kids);
  if (!head) return 0;
  return contentColsFit(section, kids, head) || contentRowStepsFit(section, kids, head) || contentColumnStepsFit(section, kids, head);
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

/// 描画面の地に付ける属性（`data-fit="1"`）。0 段なら付けない。
export function fitAttr(fit: SlideFit): string {
  return fit ? ` data-fit="${fit}"` : "";
}

/// 段ごとの字の大きさ（slideCss の root に data-fit が付いたときだけ効く）。段が付くのは、見積もった段の
/// 中身が素の段落・箇条・小見出しだけのときなので、段落はクラスで選り分けない（エディタはなぞった要素に
/// 一時的なクラスを付け、外した後も空の class 属性が残る。`:not([class])` ではそこで大きさが戻った）。
export function fitCss(r: string): string {
  return ([1, 2] as const)
    .map(
      (level) => `
${r}[data-fit="${level}"] .layout-split > :not(.panel) > :is(ul, ol, p:not(.footnote, .small)) { font-size: ${SPLIT_BODY[level]}px; }
${r}[data-fit="${level}"] .layout-split > :not(.panel) > h3 { font-size: ${SPLIT_H3[level]}px; }
${r}[data-fit="${level}"] :is(.layout-message, .layout-center) .statement { font-size: ${STATEMENT[level]}px; }
${r}[data-fit="${level}"] .layout-message > .cols > :not(.grow) > :is(ul, ol, p:not(.small)) { font-size: ${MESSAGE_BODY[level]}px; }
${r}[data-fit="${level}"] .layout-quote > blockquote { font-size: ${QUOTE[level]}px; }
${r}[data-fit="${level}"] .layout-quote > .quote-by { font-size: ${QUOTE_BY[level]}px; }`,
    )
    .join("") +
    // 箱にした見出し付きの段組は 2 段だけ字を上げる（1 段は箱にするだけ）。添え書きは小さいまま。
    `
${r}[data-fit="2"] .layout-content > .cols > div > p:not(.small, .footnote), ${r}[data-fit="2"] .layout-content > .cols > div > :is(ul, ol):not([class]:not([class=""])) > li { font-size: ${COLS_BODY[2]}px; }
${r}[data-fit="2"] .layout-content > .cols:has(> :nth-child(3)) > div > p:not(.small, .footnote),
${r}[data-fit="2"] .layout-content > .cols:has(> :nth-child(3)) > div > :is(ul, ol):not([class]:not([class=""])) > li { font-size: ${COLS_BODY_NARROW[2]}px; }
${r}[data-fit="2"] .layout-content > .cols > div > h3 { font-size: ${COLS_H3[2]}px; }`;
}
