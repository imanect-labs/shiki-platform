/// 外から貼り付けた文字を、スライドの書式に合わせて入れる。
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

/// style 属性が表す強調（Google ドキュメントなどは太字を span の font-weight で持つ）。
function styleMarks(el: Element): { add: Mark[]; plain: boolean } {
  const style = (el as HTMLElement).style;
  const add: Mark[] = [];
  if (!style) return { add, plain: false };
  const weight = style.fontWeight;
  if (weight === "bold" || weight === "bolder" || Number(weight) >= 600) add.push("strong");
  if (style.fontStyle === "italic" || style.fontStyle === "oblique") add.push("em");
  const deco = `${style.textDecorationLine} ${style.textDecoration}`;
  if (deco.includes("underline")) add.push("u");
  if (deco.includes("line-through")) add.push("s");
  // `<b style="font-weight:normal">`（Google ドキュメントが全体を包む）は太字にしない。
  const plain = weight === "normal" || weight === "400" || weight === "lighter";
  return { add, plain };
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
        raw.split("\n").forEach((line, i) => {
          if (i > 0) runs.push("\n");
          if (line) runs.push({ text: line, marks });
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
    const { add, plain } = styleMarks(el);
    const own = MARK_TAGS[tag] && !(plain && MARK_TAGS[tag] === "strong") ? [MARK_TAGS[tag]] : [];
    const next = Array.from(new Set([...marks, ...own, ...add]));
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

/// キャンバス文書の貼り付けを受け持つ（文書ごとに 1 度だけ呼ぶ）。文字を書いている要素の中への
/// 貼り付けだけを扱い、それ以外（要素の選択中など）はブラウザ・GrapesJS に任せる。
export function watchPaste(doc: Document, deps: { editable: () => boolean }) {
  doc.addEventListener(
    "paste",
    (e) => {
      const target = e.target instanceof Element ? e.target : (e.target as Node | null)?.parentElement;
      const host = target?.closest('[contenteditable="true"]');
      if (!host || !e.clipboardData) return;
      e.preventDefault();
      if (!deps.editable()) return;
      const single = SINGLE_LINE.has(host.tagName.toUpperCase());
      const html = e.clipboardData.getData("text/html");
      const text = e.clipboardData.getData("text/plain");
      const out = html ? cleanPastedHtml(html, single) : cleanPastedText(text, single);
      if (!out) return;
      // execCommand は元に戻す（⌘Z）の履歴に乗る。
      doc.execCommand("insertHTML", false, out);
    },
    true,
  );
}
