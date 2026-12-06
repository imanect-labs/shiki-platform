/// 既存スライドのレイアウトを変える（中身を保ったまま別のひな形に組み直す）。
///
/// スライドの本文から「上見出し・見出し・リード・項目（見出し＋本文）・図表・結論の帯」を読み取り、
/// 選んだレイアウトのひな形の同じ役の場所へ入れ直す。入れる場所の無い役は、同じスライドの末尾に
/// 本文として残す（黙って消さない）。読み取れる中身が無い役は、ひな形の見本の文言を残す
/// （レイアウトを選んだ時点の形が見えるように）。
///
/// DOM の組み立てのみ。生 HTML を扱うので、スライド砂箱（apps オリジン）の中で呼ぶ（PIT-40）。
/// 結果は呼び出し側でサニタイズしてから描く。

import { SLIDE_LAYOUTS } from "./layouts";

/// 項目の本文 1 つ（段落・箇条書き）。
interface Piece {
  tag: "p" | "ul" | "ol";
  html: string;
}

/// 項目（カード・手順・箇条書きの 1 行など）。
interface Unit {
  title: string;
  body: Piece[];
}

/// スライドから読み取った中身（値は innerHTML / outerHTML）。
interface Outline {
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
const FIGURE = ".chart, .hbars, .gantt, table, figure, img, blockquote";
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
  hbars: { heading: "h2", lead: ".lead", takeaway: ".takeaway", figure: ".hbars" },
  gantt: { heading: "h2", lead: ".lead", figure: ".gantt" },
  breakdown: { heading: "h2", lead: ".lead", figure: "table" },
  table: { heading: "h2", lead: ".lead", figure: "table" },
  split: { heading: ".panel h2", eyebrow: ".panel .eyebrow", units: { container: "ul", kind: "li" }, rest: ":scope > div:last-child" },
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

/// 項目の本文にする（段落・箇条書き以外は段落にする・役のクラスは落とす）。
function pieceOf(el: Element): Piece | null {
  const tag = el.tagName.toLowerCase();
  const html = el.innerHTML.trim();
  if (!hasText(html)) return null;
  if (tag === "ul" || tag === "ol") return { tag, html };
  return { tag: "p", html };
}

/// 項目の要素（カード・列・手順）から見出しと本文を読む。
function unitOf(el: Element): Unit {
  const titleEl = el.querySelector(UNIT_TITLE);
  const body: Piece[] = [];
  for (const child of Array.from(el.querySelectorAll(":scope > *, :scope > div > *"))) {
    if (child === titleEl || child.tagName === "DIV" || child.classList.contains("step-num")) continue;
    if (child.contains(titleEl)) continue;
    const piece = pieceOf(child);
    if (piece) body.push(piece);
  }
  return { title: inner(titleEl) ?? "", body };
}

/// 列の中の「小見出し＋段落」の並び（2 カラム）を項目に分ける。
function pairsOf(col: Element): Unit[] {
  const units: Unit[] = [];
  for (const child of Array.from(col.children)) {
    if (child.tagName === "H3") units.push({ title: child.innerHTML.trim(), body: [] });
    else {
      const piece = pieceOf(child);
      if (!piece) continue;
      if (units.length === 0) units.push({ title: "", body: [] });
      units[units.length - 1].body.push(piece);
    }
  }
  return units;
}

/// 箇条書きの 1 行（目次の番号は落とす）。
function liUnit(li: Element): Unit {
  const copy = li.cloneNode(true) as Element;
  copy.querySelector(":scope > .agenda-num")?.remove();
  return { title: copy.innerHTML.trim(), body: [] };
}

/// スライドの中身を読み取る。
function outlineOf(root: Element): Outline {
  const used = new Set<Element>();
  const take = (sel: string) => {
    const el = Array.from(root.querySelectorAll(sel)).find((e) => !used.has(e) && ![...used].some((u) => u.contains(e)));
    if (el) used.add(el);
    return el;
  };
  const out: Outline = { units: [], blocks: [], paras: [], notes: [] };
  out.eyebrow = inner(take(".eyebrow"));
  out.num = inner(take(".section-num"));
  const headingEl = take("h1, h2") ?? take(".statement") ?? (root.classList.contains("layout-quote") ? take("blockquote") : undefined);
  out.heading = inner(headingEl);
  out.lead = inner(take(".lead"));
  out.takeaway = inner(take(".takeaway"));
  out.by = inner(take(".quote-by"));

  const walk = (parent: Element) => {
    for (const el of Array.from(parent.children)) {
      if (used.has(el) || [...used].some((u) => u.contains(el))) continue;
      if (el.matches(".footnote")) {
        out.notes.push(el.outerHTML);
        continue;
      }
      if (el.matches(FIGURE) || el.querySelector(".chart, .hbars, .gantt, table")) {
        if (el.matches(FIGURE)) out.blocks.push(el.outerHTML);
        else walk(el);
        continue;
      }
      if (el.matches("ul, ol")) {
        for (const li of Array.from(el.children)) if (li.tagName === "LI") out.units.push(liUnit(li));
        continue;
      }
      if (el.matches(".card, .step, .cols > div, .steps > div")) {
        if (el.querySelectorAll(":scope > h3").length > 1) out.units.push(...pairsOf(el));
        else if (el.querySelector(UNIT_TITLE)) out.units.push(unitOf(el));
        else walk(el);
        continue;
      }
      if (el.matches(".cols, .steps, .panel, div, section")) {
        walk(el);
        continue;
      }
      if (el.matches("h3")) {
        out.units.push({ title: el.innerHTML.trim(), body: [] });
        continue;
      }
      const piece = pieceOf(el);
      if (!piece) continue;
      // 小見出しの直後の段落は、その項目の本文にする。
      const last = out.units.at(-1);
      if (last && el.previousElementSibling?.tagName === "H3") last.body.push(piece);
      else out.paras.push(piece);
    }
  };
  walk(root);
  // 本文の無い項目（箇条書きの 1 行）に長い文があれば、本文の無い項目はそろって見出しではなく本文として運ぶ
  // （カードの見出しが文になって太字で並ぶのを避け、項目ごとに見た目がばらつかないようにする）。
  const bare = out.units.filter((u) => u.body.length === 0);
  if (bare.some((u) => u.title.replace(/<[^>]*>/g, "").trim().length > TITLE_MAX_CHARS)) {
    out.units = out.units.map((u) => (u.body.length === 0 ? { title: "", body: [{ tag: "p", html: u.title }] } : u));
  }
  return out;
}

const pieceHtml = (p: Piece) => `<${p.tag}>${p.html}</${p.tag}>`;
/// 本文を 1 行に寄せる（箇条書きの 1 行・数値の説明など）。
const inline = (body: Piece[]) =>
  body.map((p) => (p.tag === "p" ? p.html : p.html.replace(/<\/?li[^>]*>/g, " ").trim())).join(" ");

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
        el.innerHTML = u.body.length ? `${u.title ? `<strong>${u.title}</strong> ` : ""}${inline(u.body)}` : u.title;
        break;
      case "agenda":
        el.innerHTML = `<span class="agenda-num">${String(i + 1).padStart(2, "0")}</span>${u.title || inline(u.body)}`;
        break;
      case "stat": {
        set(el.querySelector(".stat-value"), u.title);
        const [label, ...rest] = u.body;
        set(el.querySelector(".stat-label"), label ? inline([label]) : "");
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
      col.innerHTML = units
        .slice(c * per, (c + 1) * per)
        .map((u) => `${u.title ? `<h3>${u.title}</h3>` : ""}${u.body.map(pieceHtml).join("")}`)
        .join("");
    });
    return;
  }
  container.replaceChildren(...units.map(make));
  void doc;
}

/// 役の場所に中身を入れる。中身が無ければ見本を残す（`drop` なら外す）。
function fill(root: Element, sel: string | undefined, html: string | undefined, drop: boolean): boolean {
  if (!sel) return false;
  const el = root.querySelector(sel);
  if (!el) return false;
  if (hasText(html)) el.innerHTML = html ?? "";
  else if (drop) el.remove();
  return true;
}

/// スライドの HTML を、指定したレイアウトに組み直した HTML。レイアウトが無ければ null。
export function relayout(html: string, layoutId: string, doc: Document = document): string | null {
  const layout = SLIDE_LAYOUTS.find((l) => l.id === layoutId);
  const slots = SLOTS[layoutId];
  if (!layout || !slots) return null;
  const src = doc.createElement("template");
  src.innerHTML = html;
  const top = src.content.firstElementChild;
  const source = src.content.children.length === 1 && top?.tagName === "SECTION" ? top : src.content;
  const outline = outlineOf(source as Element);

  const tpl = doc.createElement("template");
  tpl.innerHTML = layout.html;
  const root = tpl.content.firstElementChild;
  if (!root) return null;
  // 空のひな形（白紙）には、そのまま積む。
  const restEl = (slots.rest ? root.querySelector(slots.rest) : null) ?? root;
  const extra: string[] = [];

  if (!fill(root, slots.heading, outline.heading, false) && hasText(outline.heading)) {
    extra.push(`<h2>${outline.heading}</h2>`);
  }
  // 上見出し・番号・リード・結論・発言者は、中身が無ければひな形の見本ごと外す（見本の文言を残さない）。
  // ただし見出ししか無いスライドから選んだときは、形が分かるように見本を残す。
  const sparse = outline.units.length === 0 && outline.blocks.length === 0 && outline.paras.length === 0;
  // 見出しの前後に置くもの（上見出しは前・リードは後）は、場所が無ければ見出しの隣に足す。
  const headEl = root.querySelector(slots.heading);
  const beside = (where: "beforebegin" | "afterend", h: string) =>
    headEl ? headEl.insertAdjacentHTML(where, h) : root.insertAdjacentHTML(where === "beforebegin" ? "afterbegin" : "beforeend", h);
  if (!fill(root, slots.eyebrow, outline.eyebrow, true) && hasText(outline.eyebrow)) {
    beside("beforebegin", `<p class="eyebrow">${outline.eyebrow}</p>`);
  }
  if (!fill(root, slots.num, outline.num, false) && hasText(outline.num) && !hasText(outline.eyebrow)) {
    beside("beforebegin", `<p class="eyebrow">${outline.num}</p>`);
  }
  if (slots.samples && !sparse) root.querySelectorAll(slots.samples).forEach((el) => el.remove());
  const paras = [...outline.paras];
  const lead = outline.lead ?? (slots.lead ? paras.shift()?.html : undefined);
  if (!fill(root, slots.lead, lead, !sparse) && hasText(lead)) beside("afterend", `<p class="lead">${lead}</p>`);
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
    const idx = blocks.findIndex((b) => {
      const t = doc.createElement("template");
      t.innerHTML = b;
      return t.content.firstElementChild?.matches(slots.figure ?? "") ?? false;
    });
    if (figure && idx >= 0) {
      figure.outerHTML = blocks[idx];
      blocks.splice(idx, 1);
    }
  }
  extra.push(...blocks, ...paras.map(pieceHtml));

  const takeawayPlaced = fill(root, slots.takeaway, outline.takeaway, !sparse);
  if (!takeawayPlaced && hasText(outline.takeaway)) extra.push(`<p class="takeaway">${outline.takeaway}</p>`);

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

/// 項目を箇条書きにする（項目を並べる場所が無いレイアウト）。
function unitsAsList(units: Unit[]): string {
  const li = units.map((u) =>
    u.body.length ? `<li>${u.title ? `<strong>${u.title}</strong> ` : ""}${inline(u.body)}</li>` : `<li>${u.title}</li>`,
  );
  return `<ul>${li.join("")}</ul>`;
}
