/// 外から貼り付けた・ドロップした文字を、スライドの書式に合わせて入れる。
///
/// ブラウザ既定の貼り付けは、元の文書の書式（フォント・大きさ・色・余白の付いた span / div、表、画像）を
/// そのまま本文へ持ち込み、デッキの見た目を崩す。ここでは強調（太字・斜体・下線・取り消し線）と改行だけを
/// 残し、文字は本文の書式に揃える。貼り付けられる HTML は敵対的な入力として扱い、`<template>` で
/// 読む（画像を読み込まず、スクリプトも動かない）。書き出すのは決めた 4 種のタグと `<br>` と、
/// エスケープした文字だけ。

type Mark = "strong" | "em" | "u" | "s";

const MARK_TAGS: Record<string, Mark> = {
  B: "strong",
  STRONG: "strong",
  I: "em",
  EM: "em",
  U: "u",
  INS: "u",
  S: "s",
  STRIKE: "s",
  DEL: "s",
};

/// 区切りとして改行を置く要素（中身の前後で行が変わる）。
const BLOCKS = new Set([
  "ADDRESS",
  "ARTICLE",
  "ASIDE",
  "BLOCKQUOTE",
  "DD",
  "DIV",
  "DL",
  "DT",
  "FIGCAPTION",
  "FIGURE",
  "FOOTER",
  "H1",
  "H2",
  "H3",
  "H4",
  "H5",
  "H6",
  "HEADER",
  "HR",
  "LI",
  "MAIN",
  "NAV",
  "OL",
  "P",
  "PRE",
  "SECTION",
  "TABLE",
  "TBODY",
  "THEAD",
  "TFOOT",
  "TR",
  "UL",
]);

/// 中身ごと捨てる要素（文字として読ませない）。
const DROP = new Set(["SCRIPT", "STYLE", "TEMPLATE", "NOSCRIPT", "TITLE", "HEAD", "META", "LINK", "OBJECT", "IFRAME", "SVG"]);

const escapeText = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

/// style 属性が表す強調の付け外し（Google ドキュメントなどは太字を span の font-weight で持つ）。
/// `<b style="font-weight:normal">`（Google ドキュメントが全体を包む）や、祖先の強調を子で打ち消す
/// `font-weight:normal`・`text-decoration:none` は外す側に数える。
function styleMarks(el: Element): { add: Mark[]; remove: Mark[] } {
  const style = (el as HTMLElement).style;
  const add: Mark[] = [];
  const remove: Mark[] = [];
  if (!style) return { add, remove };
  const weight = style.fontWeight;
  if (weight === "bold" || weight === "bolder" || Number(weight) >= 600) add.push("strong");
  if (weight === "normal" || weight === "lighter" || (Number(weight) > 0 && Number(weight) < 600)) remove.push("strong");
  if (style.fontStyle === "italic" || style.fontStyle === "oblique") add.push("em");
  if (style.fontStyle === "normal") remove.push("em");
  const deco = `${style.textDecorationLine} ${style.textDecoration}`;
  if (deco.includes("underline")) add.push("u");
  if (deco.includes("line-through")) add.push("s");
  if (/(^|\s)none(\s|$)/.test(deco)) remove.push("u", "s");
  return { add, remove };
}

/// 貼り付ける HTML を、強調と改行だけの HTML にする。`singleLine` なら改行は空白にする（見出しなど）。
export function cleanPastedHtml(html: string, singleLine: boolean): string {
  const tpl = document.createElement("template");
  tpl.innerHTML = html;
  // 文字と強調の並び。改行は "\n" の印で持ち、最後にまとめて整える。
  type Run = { text: string; marks: Mark[] } | "\n";
  const runs: Run[] = [];
  const walk = (node: Node, marks: Mark[], pre: boolean) => {
    if (node.nodeType === Node.TEXT_NODE) {
      const raw = node.textContent ?? "";
      const text = pre ? raw : raw.replace(/[\s ]+/g, " ");
      if (pre) {
        // 整形済みの文字は、行頭の字下げを詰めないよう改行しない空白にする（タブは 4 つ分）。
        raw.split("\n").forEach((line, i) => {
          if (i > 0) runs.push("\n");
          const kept = line.replace(/^[ \t]+/, (w) => w.replace(/\t/g, "    ").replace(/ /g, "\u00a0"));
          if (kept) runs.push({ text: kept, marks });
        });
      } else if (text) {
        runs.push({ text, marks });
      }
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const el = node as Element;
    const tag = el.tagName.toUpperCase();
    if (DROP.has(tag)) return;
    if (tag === "BR") {
      runs.push("\n");
      return;
    }
    if (tag === "IMG") return;
    const block = BLOCKS.has(tag);
    if (block) runs.push("\n");
    // 番号付きの箇条書きは、番号を文字として残す（行に平らにしても順序が読めるように）。
    const list = el.parentElement;
    if (tag === "LI" && list?.tagName.toUpperCase() === "OL") {
      const items = Array.from(list.children).filter((c) => c.tagName.toUpperCase() === "LI");
      const start = Number.parseInt(list.getAttribute("start") ?? "1", 10);
      runs.push({ text: `${(Number.isFinite(start) ? start : 1) + items.indexOf(el)}. `, marks: [] });
    }
    const { add, remove } = styleMarks(el);
    const own = MARK_TAGS[tag] ? [MARK_TAGS[tag]] : [];
    const next = Array.from(new Set([...marks, ...own, ...add])).filter((m) => !remove.includes(m));
    const inPre = pre || tag === "PRE";
    el.childNodes.forEach((c) => walk(c, next, inPre));
    // 表のセルは横に並ぶ文字なので、空白で区切る。
    if (tag === "TD" || tag === "TH") runs.push({ text: " ", marks: [] });
    if (block) runs.push("\n");
  };
  tpl.content.childNodes.forEach((c) => walk(c, [], false));

  // 行に分け、各行の前後の空白と空行を落とす。
  const lines: Exclude<Run, "\n">[][] = [[]];
  for (const r of runs) {
    if (r === "\n") lines.push([]);
    else lines[lines.length - 1].push(r);
  }
  const rendered = lines
    .map((line) => {
      let out = "";
      let open: Mark[] = [];
      const parts = line.map((r) => ({ ...r }));
      if (parts.length) {
        parts[0].text = parts[0].text.replace(/^ +/, "");
        parts[parts.length - 1].text = parts[parts.length - 1].text.replace(/ +$/, "");
      }
      for (const p of parts) {
        if (!p.text) continue;
        const want = (["strong", "em", "u", "s"] as Mark[]).filter((m) => p.marks.includes(m));
        if (want.join() !== open.join()) {
          out += open.map((m) => `</${m}>`).reverse().join("");
          out += want.map((m) => `<${m}>`).join("");
          open = want;
        }
        out += escapeText(p.text);
      }
      out += open.map((m) => `</${m}>`).reverse().join("");
      return out;
    })
    .filter((l) => l.replace(/<[^>]+>/g, "").trim() !== "");
  return rendered.join(singleLine ? " " : "<br>");
}

/// 文字だけの貼り付け（text/plain）を HTML にする。
export function cleanPastedText(text: string, singleLine: boolean): string {
  const lines = text
    .replace(/\r\n?/g, "\n")
    .split("\n")
    .map((l) => l.replace(/[\t  ]+/g, " ").trim())
    .filter(Boolean)
    .map(escapeText);
  return lines.join(singleLine ? " " : "<br>");
}

const SINGLE_LINE = new Set(["H1", "H2", "H3", "H4", "H5", "H6"]);

/// 画面上の位置の文字の間（キャレット）。
function caretAt(doc: Document, x: number, y: number): Range | null {
  const d = doc as Document & {
    caretRangeFromPoint?: (x: number, y: number) => Range | null;
    caretPositionFromPoint?: (x: number, y: number) => { offsetNode: Node; offset: number } | null;
  };
  if (d.caretRangeFromPoint) return d.caretRangeFromPoint(x, y);
  const pos = d.caretPositionFromPoint?.(x, y);
  if (!pos) return null;
  const range = doc.createRange();
  range.setStart(pos.offsetNode, pos.offset);
  range.collapse(true);
  return range;
}

/// 貼り付け・ドロップされた中身を、書いている要素に合わせた HTML にする。HTML から文字が残らなければ
/// （画像・SVG の中の文字だけなど）、文字だけの中身で入れる。
function cleaned(data: DataTransfer, host: Element): string {
  const single = SINGLE_LINE.has(host.tagName.toUpperCase());
  const html = data.getData("text/html");
  return (html && cleanPastedHtml(html, single)) || cleanPastedText(data.getData("text/plain"), single);
}

/// 整えた中身をキャレットへ入れる（execCommand なので ⌘Z の履歴に乗る）。強調の無い行は文字として
/// 入れる（insertHTML はキャレットのある太字・色の外へ出してしまうが、insertText はその書式を引き継ぐ）。
function insertLine(doc: Document, line: string) {
  if (!line) return;
  const decode = (s: string) => s.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&");
  if (/<(strong|em|u|s)>/.test(line)) doc.execCommand("insertHTML", false, line);
  else doc.execCommand("insertText", false, decode(line));
}

/// 次の描画フレームまで待つ。
const frame = (doc: Document) =>
  new Promise<void>((resolve) => (doc.defaultView ?? window).requestAnimationFrame(() => resolve()));

/// 行ごとに強調を閉じて書き出しているので、<br> で分けても強調のタグは行をまたがない。
async function insert(doc: Document, out: string, host: Element, deps: Deps) {
  const lines = out.split("<br>");
  if (host.tagName.toUpperCase() !== "LI" || lines.length === 1) {
    if (/<(strong|em|u|s)>/.test(out)) doc.execCommand("insertHTML", false, out);
    else
      lines.forEach((line, i) => {
        if (i > 0) doc.execCommand("insertLineBreak");
        insertLine(doc, line);
      });
    return;
  }
  // 箇条書きの項目へ複数行を入れるときは、行ごとに項目を分ける（項目の中の改行にしない）。分けるのは
  // 項目の Enter と同じ処理（list-keys）に任せ、次の項目で編集が始まってから次の行を入れる（始まる前に
  // 入れた文字は、編集の切り替えで部品に読み込まれない・実測）。
  let item = host;
  for (const [i, line] of lines.entries()) {
    if (i > 0) {
      const Key = doc.defaultView?.KeyboardEvent ?? KeyboardEvent;
      const at = doc.getSelection()?.anchorNode ?? item;
      at.dispatchEvent(new Key("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      const prev = item;
      for (let n = 0; n < 30; n++) {
        await frame(doc);
        const editing = deps.editingEl();
        if (editing && editing !== prev && editing.tagName.toUpperCase() === "LI") {
          item = editing;
          break;
        }
      }
      if (item === prev) return;
    }
    insertLine(doc, line);
  }
}

/// 書いている要素（contenteditable）。キャンバスは別の iframe なので、そこの要素はこのバンドルの
/// `Element` の instanceof にならない。nodeType で見分ける。
const editingHost = (target: EventTarget | null): Element | null => {
  const node = target as Node | null;
  const el = node?.nodeType === Node.ELEMENT_NODE ? (node as Element) : (node?.parentElement ?? null);
  return el?.closest('[contenteditable="true"]') ?? null;
};

/// キャンバス文書の貼り付けと、外からのドロップを受け持つ（文書ごとに 1 度だけ呼ぶ）。文字を書いている
/// 要素の中だけを扱い、それ以外（要素の選択中の貼り付けなど）はブラウザ・GrapesJS に任せる。文字以外の
/// 場所への外からのドロップは GrapesJS の設定（allowExternalDrop: false）で受けない。
type Deps = {
  editable: () => boolean;
  /// いま文字を書いている要素（GrapesJS の編集中の部品の要素）。
  editingEl: () => Element | null;
};

export function watchPaste(doc: Document, deps: Deps) {
  doc.addEventListener(
    "paste",
    (e) => {
      const host = editingHost(e.target);
      if (!host || !e.clipboardData) return;
      // GrapesJS の文字編集も同じ文書で貼り付けを受け、文字だけの貼り付けを HTML として入れる（エスケープ
      // しない）。こちらで引き受けたら、そこへは渡さない。
      e.preventDefault();
      e.stopImmediatePropagation();
      if (!deps.editable()) return;
      const out = cleaned(e.clipboardData, host);
      if (!out) return;
      // 選択が書いている要素の外へ及ぶとき（編集の始まる前の ⌘A は文書全体を選ぶ）は、その要素の中身に
      // 絞る（貼り付けでほかの要素を消さない）。
      const sel = doc.getSelection();
      if (sel?.rangeCount && !host.contains(sel.getRangeAt(0).commonAncestorContainer)) {
        const range = doc.createRange();
        range.selectNodeContents(host);
        sel.removeAllRanges();
        sel.addRange(range);
      }
      void insert(doc, out, host, deps);
    },
    true,
  );
  // キャンバスの中から始めたドラッグ（書いている文字の移動）はブラウザに任せる。
  let inside = false;
  doc.addEventListener("dragstart", () => (inside = true), true);
  doc.addEventListener("dragend", () => (inside = false), true);
  doc.addEventListener(
    "drop",
    (e) => {
      if (inside) {
        inside = false;
        return;
      }
      const host = editingHost(e.target);
      if (!host || !e.dataTransfer) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      if (!deps.editable()) return;
      const out = cleaned(e.dataTransfer, host);
      const range = caretAt(doc, e.clientX, e.clientY);
      if (!out || !range || !host.contains(range.startContainer)) return;
      const sel = doc.getSelection();
      sel?.removeAllRanges();
      sel?.addRange(range);
      void insert(doc, out, host, deps);
    },
    true,
  );
}
