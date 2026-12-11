/// 既存スライドのレイアウトを変える（中身を保ったまま別のひな形に組み直す）。
///
/// スライドの本文から「上見出し・見出し・リード・項目（見出し＋本文）・図表・結論の帯」を読み取り、
/// 選んだレイアウトのひな形の同じ役の場所へ入れ直す。入れる場所の無い役は、同じスライドの末尾に
/// 本文として残す（黙って消さない）。読み取れる中身が無い役は、ひな形の見本の文言を残す
/// （レイアウトを選んだ時点の形が見えるように）。
///
/// DOM の組み立てのみ。生 HTML を扱うので、スライド砂箱（apps オリジン）の中で呼ぶ（PIT-40）。
/// 結果は呼び出し側でサニタイズしてから描く。

import { barsFor, CHART_KINDS, CHART_PARTS, CHART_ROWS_MAX, CHART_TARGET, SHARE_START_PREFIX, sharesFor } from "./chart-data";
import { SLIDE_LAYOUTS } from "./layouts";

/// 項目の本文 1 つ（段落・箇条書き）。
interface Piece {
  tag: "p" | "ul" | "ol";
  html: string;
  /// 要素に直接付いていた見た目（ツールバーの色・太字・揃えは style 属性に入る）。
  style?: string;
}

/// 項目（カード・手順・箇条書きの 1 行など）。
interface Unit {
  title: string;
  body: Piece[];
  /// 箇条書きの 1 行から来た（並べ直すときも箇条書きに戻せる）。
  list?: boolean;
}

/// スライドから読み取った中身（値は innerHTML / outerHTML）。
interface Outline {
  /// 役の要素に直接付いていた見た目（style 属性・色や揃えの指定）。
  styles: Partial<Record<"eyebrow" | "heading" | "lead" | "takeaway", string>>;
  eyebrow?: string;
  num?: string;
  heading?: string;
  lead?: string;
  units: Unit[];
  /// 図表など、形のまま運ぶもの（outerHTML）。
  blocks: string[];
  /// 項目に属さない段落。
  paras: Piece[];
  takeaway?: string;
  by?: string;
  /// 出典などの注記（outerHTML・スライドの下端に置く決まりの要素）。
  notes: string[];
}

/// 項目の見出しにする長さの上限（これより長い 1 文は見出しではなく本文として運ぶ）。
const TITLE_MAX_CHARS = 16;

/// 図表として形のまま運ぶ要素。
const FIGURE = ".chart, .line-chart, .hbars, .donut, .timeline, .org, .gantt, table, figure, img, blockquote";
/// 項目の見出しになる要素（項目の中で最初のもの）。
const UNIT_TITLE = "h3, .heading-bar, .stat-value";

/// 項目の並べ方（ひな形のどこに・どの形で入れるか）。
type UnitKind = "li" | "agenda" | "card" | "pillar" | "stat" | "step" | "pairs";

interface Slots {
  heading: string;
  eyebrow?: string;
  num?: string;
  lead?: string;
  takeaway?: string;
  by?: string;
  /// 項目の入れ物と、その形。
  units?: { container: string; kind: UnitKind };
  /// 図表の場所（中身の図表で差し替える）。
  figure?: string;
  /// 入れる場所の無い中身を足す場所（省略時は最上位の要素）。
  rest?: string;
  /// 中身を入れたら外す見本（役の場所以外に置かれた見本の文言）。
  samples?: string;
  /// 画像の枠（中身の最初のドライブの画像を入れる。無ければ空の枠のまま）。
  image?: string;
}

/// レイアウトごとの役の場所（ひな形のセレクタ）。
const SLOTS: Record<string, Slots> = {
  title: { heading: "h1", lead: ".lead" },
  section: { heading: "h1", num: ".section-num", lead: ".lead" },
  agenda: { heading: "h2", units: { container: "ol.agenda", kind: "agenda" } },
  message: {
    heading: ".statement",
    eyebrow: ".eyebrow",
    lead: ".cols > div:last-child > p:first-child",
    rest: ".cols > div:last-child",
    samples: ".cols > div:last-child > p:not(:first-child)",
  },
  content: { heading: "h2", lead: ".lead", units: { container: "ul", kind: "li" } },
  "two-col": { heading: "h2", lead: ".lead", units: { container: ".cols", kind: "pairs" } },
  cards: { heading: "h2", lead: ".lead", units: { container: ".cols", kind: "card" } },
  pillars: { heading: "h2", lead: ".lead", takeaway: ".takeaway", units: { container: ".cols", kind: "pillar" } },
  stats: { heading: "h2", eyebrow: ".eyebrow", lead: ".lead", takeaway: ".takeaway", units: { container: ".cols", kind: "stat" } },
  steps: { heading: "h2", units: { container: ".steps", kind: "step" } },
  chart: { heading: "h2", lead: ".lead", takeaway: ".takeaway", figure: ".chart" },
  "line-chart": { heading: "h2", lead: ".lead", takeaway: ".takeaway", figure: ".line-chart" },
  donut: { heading: "h2", lead: ".lead", takeaway: ".takeaway", figure: ".donut" },
  timeline: { heading: "h2", lead: ".lead", takeaway: ".takeaway", figure: ".timeline" },
  org: { heading: "h2", lead: ".lead", takeaway: ".takeaway", figure: ".org" },
  hbars: { heading: "h2", lead: ".lead", takeaway: ".takeaway", figure: ".hbars" },
  gantt: { heading: "h2", lead: ".lead", takeaway: ".takeaway", figure: ".gantt" },
  breakdown: { heading: "h2", lead: ".lead", figure: "table" },
  table: { heading: "h2", lead: ".lead", figure: "table" },
  split: { heading: ".panel h2", eyebrow: ".panel .eyebrow", units: { container: "ul", kind: "li" }, rest: ":scope > div:last-child" },
  photo: {
    heading: "h2",
    eyebrow: ".eyebrow",
    lead: ".lead",
    units: { container: "ul", kind: "li" },
    rest: ":scope > div:first-child",
    image: ".image-slot",
  },
  cover: { heading: "h1", lead: ".lead", rest: ".cover-text", image: ".image-slot" },
  quote: { heading: "blockquote", by: ".quote-by" },
  closing: { heading: "h1", lead: ".lead" },
  blank: { heading: "h2" },
};

/// レイアウトを変えられるか（ひな形と役の場所の両方がある）。
export function canRelayout(layoutId: string): boolean {
  return layoutId in SLOTS && SLIDE_LAYOUTS.some((l) => l.id === layoutId);
}

const inner = (el: Element | null | undefined) => (el ? el.innerHTML.trim() : undefined);
const hasText = (html: string | undefined) => Boolean(html && html.replace(/<[^>]*>/g, "").trim());
/// 文字か、文字の無い中身（画像・図）があるか。
const hasContent = (html: string | undefined) => hasText(html) || /<(img|svg|picture|video)\b/i.test(html ?? "");
/// 形のまま運ぶ、文字の無い中身（画像・図）。
const MEDIA = "img, svg, picture, video";

/// 項目の本文にする（段落・箇条書き以外は段落にする・役のクラスは落とし、見た目の style は残す）。
function pieceOf(el: Element): Piece | null {
  const tag = el.tagName.toLowerCase();
  const html = el.innerHTML.trim();
  if (!hasContent(html)) return null;
  const style = el.getAttribute("style") ?? undefined;
  return { tag: tag === "ul" || tag === "ol" ? tag : "p", html, ...(style ? { style } : {}) };
}

/// 文の中に置く要素（入れ物の直下に文字と並んで書かれたら、文字とまとめて 1 段落にする）。
const INLINE = new Set(["strong", "b", "em", "i", "u", "s", "span", "a", "br", "code", "mark", "small", "sub", "sup"]);
const escapeText = (t: string) => t.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

/// 図表の要素（\`<figure>\` などで包まれていれば中の図表）。
const FIGURE_CORE = ".chart, .line-chart, .hbars, .donut, .timeline, .org, .gantt, table";
const figureIn = (el: Element | null | undefined): Element | null =>
  el ? (el.matches(FIGURE_CORE) ? el : el.querySelector(FIGURE_CORE)) : null;

/// 項目の要素（カード・手順）から見出しと本文を読む（見出しが無ければ本文だけ）。入れ物（div・
/// 見出しを包む要素）は深さを問わず中へたどり、包まれた本文も拾う（図の本体は本文にしない）。
function unitOf(el: Element): Unit {
  const titleEl = el.querySelector(UNIT_TITLE);
  const body: Piece[] = [];
  const collect = (parent: Element) => {
    for (const child of Array.from(parent.children)) {
      if (child === titleEl || child.classList.contains("step-num") || child.matches(FIGURE_CORE)) continue;
      const wraps = titleEl ? child.contains(titleEl) : false;
      if (child.tagName === "DIV" || (wraps && child.tagName !== "P")) {
        collect(child);
        continue;
      }
      if (wraps) continue;
      if (child.matches(MEDIA)) body.push({ tag: "p", html: child.outerHTML });
      else {
        const piece = pieceOf(child);
        if (piece) body.push(piece);
      }
    }
  };
  collect(el);
  return { title: inner(titleEl) ?? "", body };
}

/// 箇条書きの 1 行（目次の番号は落とす・入れ子の箇条書きは本文にする）。
function liUnit(li: Element): Unit {
  const copy = li.cloneNode(true) as Element;
  copy.querySelector(":scope > .agenda-num")?.remove();
  const body: Piece[] = [];
  for (const nested of Array.from(copy.querySelectorAll(":scope > ul, :scope > ol"))) {
    const piece = pieceOf(nested);
    if (piece) body.push(piece);
    nested.remove();
  }
  return { title: copy.innerHTML.trim(), body, list: true };
}

/// スライドの中身を読み取る。
function outlineOf(root: Element): Outline {
  const used = new Set<Element>();
  const take = (sel: string) => {
    const el = Array.from(root.querySelectorAll(sel)).find((e) => !used.has(e) && ![...used].some((u) => u.contains(e)));
    if (el) used.add(el);
    return el;
  };
  const out: Outline = { styles: {}, units: [], blocks: [], paras: [], notes: [] };
  const role = (key: keyof Outline["styles"], el: Element | undefined) => {
    const style = el?.getAttribute("style");
    if (style) out.styles[key] = style;
    return inner(el);
  };
  out.eyebrow = role("eyebrow", take(".eyebrow"));
  out.num = inner(take(".section-num"));
  const isQuote = root instanceof Element && root.classList.contains("layout-quote");
  out.heading = role("heading", take("h1, h2") ?? take(".statement") ?? (isQuote ? take("blockquote") : undefined));
  out.lead = role("lead", take(".lead"));
  out.takeaway = role("takeaway", take(".takeaway"));
  out.by = inner(take(".quote-by"));

  const walk = (parent: Element) => {
    // 小見出し（h3）に続く段落・箇条書きは、次の見出しや図までその項目の本文にする。
    let open: Unit | null = null;
    // 入れ物の直下に書かれた文字（と文中の要素）は、続く分をまとめて 1 段落にする（読み落とさない）。
    let run = "";
    const flush = () => {
      if (hasText(run)) {
        const piece: Piece = { tag: "p", html: run.trim() };
        if (open) open.body.push(piece);
        else out.paras.push(piece);
      }
      run = "";
    };
    for (const node of Array.from(parent.childNodes)) {
      if (node.nodeType === 3) {
        run += escapeText(node.textContent ?? "");
        continue;
      }
      if (node.nodeType !== 1) continue;
      const el = node as Element;
      if (used.has(el) || [...used].some((u) => u.contains(el))) continue;
      // 空の画像の枠は運ばない（行き先のレイアウトに枠があれば、そちらの枠が残る）。中身があれば読む。
      if (el.matches(".image-slot") && !hasContent(el.innerHTML)) continue;
      if (INLINE.has(el.tagName.toLowerCase()) && !el.querySelector(MEDIA)) {
        run += el.outerHTML;
        continue;
      }
      flush();
      if (el.matches(".footnote")) {
        out.notes.push(el.outerHTML);
        continue;
      }
      if (el.matches(`${FIGURE}, ${MEDIA}, hr`) || el.querySelector(FIGURE_CORE)) {
        open = null;
        if (el.matches(`${FIGURE}, ${MEDIA}, hr`)) out.blocks.push(el.outerHTML);
        else walk(el);
        continue;
      }
      if (el.matches("h3")) {
        open = { title: el.innerHTML.trim(), body: [] };
        out.units.push(open);
        continue;
      }
      if (el.matches("ul, ol") && !open) {
        for (const li of Array.from(el.children)) if (li.tagName === "LI") out.units.push(liUnit(li));
        continue;
      }
      if (el.matches(".card, .step")) {
        open = null;
        if (el.querySelectorAll(":scope > h3").length > 1) walk(el);
        else out.units.push(unitOf(el));
        continue;
      }
      if (el.matches("div, section")) {
        // 列（.cols の子など）は中身を順に読む（カードを積んだ列・小見出しの並んだ列も、項目ごとに分ける）。
        // 小見出し 1 つと本文だけの列は、その列で 1 項目にする。
        open = null;
        const simple = !el.querySelector(".card, .step, table") && el.querySelectorAll(UNIT_TITLE).length === 1;
        if (simple && el.parentElement?.matches(".cols, .steps")) out.units.push(unitOf(el));
        else walk(el);
        continue;
      }
      const piece = el.matches(MEDIA) ? { tag: "p" as const, html: el.outerHTML } : pieceOf(el);
      if (!piece) continue;
      if (open) open.body.push(piece);
      else out.paras.push(piece);
    }
    flush();
  };
  walk(root);
  // 本文の無い項目（箇条書きの 1 行）に長い文があれば、本文の無い項目はそろって見出しではなく本文として運ぶ
  // （カードの見出しが文になって太字で並ぶのを避け、項目ごとに見た目がばらつかないようにする）。
  const bare = out.units.filter((u) => u.body.length === 0);
  if (bare.some((u) => u.title.replace(/<[^>]*>/g, "").trim().length > TITLE_MAX_CHARS)) {
    out.units = out.units.map((u) =>
      u.body.length === 0 ? { title: "", body: [{ tag: "p", html: u.title }], list: u.list } : u,
    );
  }
  return out;
}

const pieceHtml = (p: Piece) => `${open(p.tag, null, p.style)}${p.html}</${p.tag}>`;
/// 本文を 1 行に寄せる（箇条書きの 1 行・数値の説明など）。
const inline = (body: Piece[]) =>
  body.map((p) => (p.tag === "p" ? styled(p) : p.html.replace(/<\/?li[^>]*>/g, " ").trim())).join(" ");
/// 段落の中身を文中に置くときも、段落に付いていた見た目は残す。
const styled = (p: Piece) => (p.style ? `${open("span", null, p.style)}${p.html}</span>` : p.html);

/// ひな形の項目の見本を、読み取った項目で置き換える。
function fillUnits(doc: Document, container: Element, kind: UnitKind, units: Unit[]) {
  const proto = container.firstElementChild?.cloneNode(true) as Element | undefined;
  if (!proto) return;
  const set = (el: Element | null, html: string) => {
    if (el) el.innerHTML = html;
  };
  const make = (u: Unit, i: number): Element => {
    const el = proto.cloneNode(true) as Element;
    switch (kind) {
      case "li":
        el.innerHTML = liInner(u);
        break;
      case "agenda":
        el.innerHTML = `<span class="agenda-num">${String(i + 1).padStart(2, "0")}</span>${
          u.title && u.body.length ? `${u.title}<span class="muted">　${inline(u.body)}</span>` : u.title || inline(u.body)
        }`;
        break;
      case "stat": {
        set(el.querySelector(".stat-value"), u.title);
        const [label, ...rest] = u.body;
        if (label) set(el.querySelector(".stat-label"), inline([label]));
        else el.querySelector(".stat-label")?.remove();
        el.querySelectorAll(":scope > p:not([class])").forEach((p) => p.remove());
        for (const p of rest) el.insertAdjacentHTML("beforeend", pieceHtml(p));
        break;
      }
      case "step": {
        set(el.querySelector(".step-num"), String(i + 1));
        const box = el.querySelector(":scope > div") ?? el;
        box.innerHTML = `${u.title ? `<h3>${u.title}</h3>` : ""}${u.body.map(pieceHtml).join("")}`;
        break;
      }
      case "pillar":
        el.innerHTML = `${u.title ? `<p class="heading-bar">${u.title}</p>` : ""}${u.body.map(pieceHtml).join("")}`;
        break;
      case "card":
        el.innerHTML = `${u.title ? `<h3>${u.title}</h3>` : ""}${u.body.map(pieceHtml).join("")}`;
        break;
      case "pairs":
        break;
    }
    return el;
  };
  if (kind === "pairs") {
    // 小見出し＋本文の組を 2 列に振り分ける（前の列を多めに）。
    const cols = Array.from(container.children);
    const per = Math.ceil(units.length / Math.max(cols.length, 1));
    cols.forEach((col, c) => {
      // 箇条書きの 1 行・本文の無い項目は小見出しにせず、続くものをまとめて箇条書きにする。
      let html = "";
      let list: string[] = [];
      const flush = () => {
        if (list.length) html += `<ul>${list.join("")}</ul>`;
        list = [];
      };
      for (const u of units.slice(c * per, (c + 1) * per)) {
        if (u.list || u.body.length === 0) {
          list.push(`<li>${liInner(u)}</li>`);
          continue;
        }
        flush();
        html += `${u.title ? `<h3>${u.title}</h3>` : ""}${u.body.map(pieceHtml).join("")}`;
      }
      flush();
      col.innerHTML = html;
    });
    return;
  }
  container.replaceChildren(...units.map(make));
  void doc;
}

/// 役の場所に中身を入れる。中身が無ければ見本を残す（`drop` なら外す）。`style` は元の要素の見た目。
function fill(root: Element, sel: string | undefined, html: string | undefined, drop: boolean, style?: string): boolean {
  if (!sel) return false;
  const el = root.querySelector(sel);
  if (!el) return false;
  if (hasContent(html)) {
    el.innerHTML = html ?? "";
    if (style) el.setAttribute("style", style);
  } else if (drop) el.remove();
  return true;
}

/// 役の要素の開始タグ（元の見た目を引き継ぐ）。
const open = (tag: string, cls: string | null, style: string | undefined) =>
  `<${tag}${cls ? ` class="${cls}"` : ""}${style ? ` style="${style.replace(/"/g, "&quot;")}"` : ""}>`;

/// 縦棒・折れ線・横棒・構成比のグラフを相互に組み替える（値・名前・長さ・比較相手の印を保つ）。棒どうしは
/// 長さを引き継ぎ、構成比との間は長さ（割合）を数値から決め直す（構成比の割合は棒の長さと比べ方が違う）。
/// 構成比へは数値から割合を決められ、項目が表で扱える数（CHART_ROWS_MAX）以内のときだけ組み替える
/// （それより多い内訳は輪の色を見分けられない）。できなければ null。
function convertFigure(block: Element, to: string, doc: Document): Element | null {
  const from = CHART_KINDS.find((k) => block.matches(`.${k}`));
  const into = CHART_KINDS.find((k) => to === `.${k}`);
  if (!from || !into) return null;
  const src = CHART_PARTS[from];
  const size = new RegExp(`(?:^|\\s)${src.prefix}-(\\d+)(?:\\s|$)`);
  const rows = Array.from(block.children)
    .filter((c) => c.classList.contains(src.item))
    .map((c) => ({
      dim: c.classList.contains("dim"),
      value: c.querySelector(`.${src.value}`)?.innerHTML ?? "",
      label: c.querySelector(`.${src.label}`)?.innerHTML ?? "",
      text: c.querySelector(`.${src.value}`)?.textContent ?? "",
      size: size.exec(c.querySelector(`.${src.bar}`)?.className ?? "")?.[1],
    }));
  if (rows.length === 0) return null;
  const p = CHART_PARTS[into];
  const texts = rows.map((r) => r.text);
  const shares = into === "donut" && rows.length <= CHART_ROWS_MAX ? sharesFor(texts) : null;
  if (into === "donut" && !shares) return null;
  // 目標の線は縦棒にだけ描くので組み替えると外れる。棒の長さは目標を含めた尺度で決めてあったので、値から決め直す
  // （最大の棒が 100 に届かず、低く描かれたままになる）。
  const scaledWithTarget = from === "chart" && block.querySelector(`:scope > .${CHART_TARGET}`) !== null;
  const bars = (from === "donut" || scaledWithTarget) && into !== "donut" ? barsFor(texts) : null;
  const sizeOf = (i: number): string => {
    if (shares) {
      const at = shares.start[i] > 0 ? ` ${SHARE_START_PREFIX}-${shares.start[i]}` : "";
      return (shares.share[i] > 0 ? ` p-${shares.share[i]}` : "") + at;
    }
    if (from === "donut") return bars ? ` ${p.prefix}-${bars[i]}` : "";
    // 値から決め直せなければ（単位が揃わないなど）、元の長さを残す（目標を含めた尺度のままだが、50% に揃えるよりよい）。
    if (scaledWithTarget && bars) return ` ${p.prefix}-${bars[i]}`;
    return rows[i].size ? ` ${p.prefix}-${rows[i].size}` : "";
  };
  const t = doc.createElement("template");
  t.innerHTML = `<div class="${into}">${rows
    .map((r, i) => {
      const label = `<p class="${p.label}">${r.label}</p>`;
      const bar = `<div class="${p.bar}${sizeOf(i)}"></div>`;
      const value = `<p class="${p.value}">${r.value}</p>`;
      const parts =
        into === "hbars" ? label + bar + value : into === "donut" ? bar + label + value : value + bar + label;
      return `<div class="${p.item}${r.dim ? " dim" : ""}">${parts}</div>`;
    })
    .join("")}</div>`;
  return t.content.firstElementChild;
}

/// スライドの HTML を、指定したレイアウトに組み直した HTML。レイアウトが無ければ null。
export function relayout(html: string, layoutId: string, doc: Document = document): string | null {
  const layout = SLIDE_LAYOUTS.find((l) => l.id === layoutId);
  const slots = SLOTS[layoutId];
  if (!layout || !slots) return null;
  const src = doc.createElement("template");
  src.innerHTML = html;
  const top = src.content.firstElementChild;
  const single = src.content.children.length === 1 && top?.tagName === "SECTION" ? top : null;
  // 最上位が 1 つの section でなければ（素の HTML）、断片ごと読む。
  const outline = outlineOf(single ?? (src.content as unknown as Element));

  const tpl = doc.createElement("template");
  tpl.innerHTML = layout.html;
  const root = tpl.content.firstElementChild;
  if (!root) return null;
  // 元のスライド全体に付いていた見た目（style）は引き継ぐ。
  const sectionStyle = single?.getAttribute("style");
  if (sectionStyle) root.setAttribute("style", sectionStyle);
  const restEl = (slots.rest ? root.querySelector(slots.rest) : null) ?? root;
  const extra: string[] = [];
  const { styles } = outline;
  // 引用のレイアウトへは、持ち込んだ引用を引用の場所に入れ、見出しはその上に添える（引用が 2 つ並ばないように）。
  const quoteIdx = slots.heading === "blockquote" ? outline.blocks.findIndex((b) => /^<blockquote\b/i.test(b)) : -1;
  if (quoteIdx >= 0) {
    const t = doc.createElement("template");
    t.innerHTML = outline.blocks[quoteIdx];
    const quoted = t.content.firstElementChild?.innerHTML ?? "";
    outline.blocks.splice(quoteIdx, 1);
    if (hasText(outline.heading) && !hasText(outline.eyebrow)) {
      outline.eyebrow = outline.heading;
      if (!styles.eyebrow && styles.heading) styles.eyebrow = styles.heading;
    } else if (hasText(outline.heading)) {
      // 上見出しが既にあれば、元の見出しは本文として残す（引用で上書きして消さない）。
      extra.push(`${open("p", null, styles.heading)}${outline.heading}</p>`);
    }
    outline.heading = quoted;
    delete styles.heading;
  }

  if (!fill(root, slots.heading, outline.heading, false, styles.heading) && hasText(outline.heading)) {
    extra.push(`${open("h2", null, styles.heading)}${outline.heading}</h2>`);
  }
  // 上見出し・番号・リード・結論・発言者は、中身が無ければひな形の見本ごと外す（見本の文言を残さない）。
  // ただし見出ししか無いスライドから選んだときは、形が分かるように見本を残す。
  const sparse =
    quoteIdx < 0 && outline.units.length === 0 && outline.blocks.length === 0 && outline.paras.length === 0;
  // 見出しの前後に置くもの（上見出しは前・リードは後）は、場所が無ければ見出しの隣に足す。
  const headEl = root.querySelector(slots.heading);
  const beside = (where: "beforebegin" | "afterend", h: string) =>
    headEl ? headEl.insertAdjacentHTML(where, h) : root.insertAdjacentHTML(where === "beforebegin" ? "afterbegin" : "beforeend", h);
  if (!fill(root, slots.eyebrow, outline.eyebrow, true, styles.eyebrow) && hasText(outline.eyebrow)) {
    beside("beforebegin", `${open("p", "eyebrow", styles.eyebrow)}${outline.eyebrow}</p>`);
  }
  // 章番号の見本は、上見出しを持ち込んだら外す（番号が 2 つ並ばないように）。
  if (!fill(root, slots.num, outline.num, hasText(outline.eyebrow)) && hasText(outline.num) && !hasText(outline.eyebrow)) {
    beside("beforebegin", `<p class="eyebrow">${outline.num}</p>`);
  }
  if (slots.samples && !sparse) root.querySelectorAll(slots.samples).forEach((el) => el.remove());
  const paras = [...outline.paras];
  // リードの場所が空なら、最初の素の段落（文字だけ・部品のクラスや画像を含まない）をリードにする。
  const plain = (q: Piece | undefined) => q?.tag === "p" && hasText(q.html) && !/<(img|svg)\b|class=/i.test(q.html);
  const leadPiece = outline.lead === undefined && slots.lead && plain(paras[0]) ? paras.shift() : undefined;
  const lead = outline.lead ?? leadPiece?.html;
  const leadStyle = styles.lead ?? leadPiece?.style;
  if (!fill(root, slots.lead, lead, !sparse, leadStyle) && hasText(lead)) {
    beside("afterend", `${open("p", "lead", leadStyle)}${lead}</p>`);
  }
  if (!fill(root, slots.by, outline.by, !sparse) && hasText(outline.by)) extra.push(`<p>${outline.by}</p>`);

  if (slots.units) {
    const container = root.querySelector(slots.units.container);
    if (container && outline.units.length > 0) fillUnits(doc, container, slots.units.kind, outline.units);
    // 項目の無いスライドから選んだら、見本の項目は外す（中身が見出しだけなら形が分かるように残す）。
    else if (container && !sparse) container.remove();
    else if (!container && outline.units.length > 0) extra.push(unitsAsList(outline.units));
  } else if (outline.units.length > 0) {
    extra.push(unitsAsList(outline.units));
  }

  const blocks = [...outline.blocks];
  if (slots.figure) {
    const figure = root.querySelector(slots.figure);
    const parsed = blocks.map((b) => {
      const t = doc.createElement("template");
      t.innerHTML = b;
      return t.content.firstElementChild;
    });
    // 同じ種類の図表があればそれで差し替え、縦棒と横棒は組み替える。別の種類の図表しか無ければ、
    // 見本の図（架空の値）は外し、持ち込んだ図表をそのまま残す。図表が無ければ見本を残す（形が分かるように）。
    // `<figure>` などで包まれた図表は、中の図表で判定する（包みと説明文は保ったまま差し替える）。
    const cores = parsed.map(figureIn);
    const same = cores.findIndex((el) => el?.matches(slots.figure ?? "") ?? false);
    const convertible = cores.findIndex((el) => (el ? convertFigure(el, slots.figure ?? "", doc) !== null : false));
    if (figure && same >= 0) {
      figure.outerHTML = blocks[same];
      blocks.splice(same, 1);
    } else if (figure && convertible >= 0) {
      const wrapper = parsed[convertible] as Element;
      const core = cores[convertible] as Element;
      const converted = convertFigure(core, slots.figure, doc);
      if (converted) {
        if (core === wrapper) figure.replaceWith(converted);
        else {
          core.replaceWith(converted);
          figure.replaceWith(wrapper);
        }
      }
      blocks.splice(convertible, 1);
    } else if (figure && cores.some((el) => el !== null)) {
      figure.remove();
    }
  }
  if (slots.image) {
    // 画像の枠には、持ち込んだ最初のドライブの画像を入れる（大きさはレイアウトが決めるので、
    // 手で変えた大きさは外す）。
    const slotEl = root.querySelector(slots.image);
    const at = blocks.findIndex((b) => /^<img\b[^>]*\bdata-shiki-node=/i.test(b));
    if (slotEl && at >= 0) {
      const t = doc.createElement("template");
      t.innerHTML = blocks[at];
      const img = t.content.firstElementChild;
      if (img) {
        img.removeAttribute("style");
        slotEl.replaceWith(img);
        blocks.splice(at, 1);
      }
    }
  }
  extra.push(...blocks, ...paras.map(pieceHtml));

  const takeawayPlaced = fill(root, slots.takeaway, outline.takeaway, !sparse, styles.takeaway);
  if (!takeawayPlaced && hasText(outline.takeaway)) {
    extra.push(`${open("p", "takeaway", styles.takeaway)}${outline.takeaway}</p>`);
  }

  if (extra.length > 0) {
    // 結論の帯は最後に置く決まりなので、帯があればその前に足す。
    const band = restEl === root ? root.querySelector(":scope > .takeaway") : null;
    for (const h of extra) {
      if (band) band.insertAdjacentHTML("beforebegin", h);
      else restEl.insertAdjacentHTML("beforeend", h);
    }
  }
  // 注記は最上位の末尾（下端に置く決まりの要素なので、色面の中などに入れない）。
  for (const n of outline.notes) root.insertAdjacentHTML("beforeend", n);
  return root.outerHTML;
}

/// 箇条書きの 1 行の中身（見出しと本文。入れ子の箇条書きは入れ子のまま）。
function liInner(u: Unit): string {
  const prose = u.body.some((p) => p.tag === "p");
  const title = u.title ? (prose ? `<strong>${u.title}</strong> ` : u.title) : "";
  return title + u.body.map((p) => (p.tag === "p" ? styled(p) : pieceHtml(p))).join(" ");
}

/// 項目を箇条書きにする（項目を並べる場所が無いレイアウト）。
function unitsAsList(units: Unit[]): string {
  return `<ul>${units.map((u) => `<li>${liInner(u)}</li>`).join("")}</ul>`;
}
