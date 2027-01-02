// DOM を組み立てる小さな道具。ファイル名やアドレスは外から来る値なので、必ず文字として入れる（HTML として解釈しない）。
"use strict";

/** 文の切れ目。画面の文で `|` を書いた所だけで改行させる（日本語が語の途中で折れないように）。 */
export class Phrases {
  /** @param {(string | Node | null)[]} parts `null` が切れ目 */
  constructor(parts) {
    this.parts = parts;
  }

  /** 読み上げ用の名前などに使う、切れ目を除いた文字。 */
  toString() {
    return this.parts.map((part) => (part === null ? "" : typeof part === "string" ? part : part.textContent)).join("");
  }
}

/**
 * タグ付きテンプレート。`|` を切れ目にするのは地の文だけで、差し込んだ値の中の `|` はそのまま出す。
 * @param {TemplateStringsArray} strings
 * @param {...(string | number | Node)} values
 */
export function ph(strings, ...values) {
  /** @type {(string | Node | null)[]} */
  const parts = [];
  strings.forEach((literal, index) => {
    glue(literal, index > 0)
      .split("|")
      .forEach((piece, i) => {
        if (i > 0) parts.push(null);
        if (piece) parts.push(piece);
      });
    if (index < values.length) {
      const value = values[index];
      parts.push(typeof value === "object" ? value : String(value));
    }
  });
  return new Phrases(parts);
}

/**
 * アプリから届く文には切れ目が無いので、句読点の後と丸括弧の前を切れ目にする。
 * macOS の WebKit は、そのままだと語の途中で折る。
 * @param {string} text
 */
export function sentences(text) {
  const clauses = glue(text, false).match(/（?[^、。（]*[、。]|（?[^、。（]+|（/g) ?? [];
  return new Phrases(clauses.flatMap((clause, i) => (i === 0 ? [clause] : [null, clause])));
}

/** 英数字と後ろの助詞、数と後ろの単位の間では折らない（空白を、折れない空白にする）。 */
function glue(literal, afterValue) {
  const inside = literal.replace(/([A-Za-z0-9/]) (?=[ぁ-ん個件人])/g, "$1\u00a0");
  return afterValue ? inside.replace(/^ (?=[ぁ-ん個件人])/, "\u00a0") : inside;
}

/** @typedef {Node | Phrases | string | number | false | null | undefined} Child */

/** @param {Node} parent @param {Child | Child[]} child */
function append(parent, child) {
  if (Array.isArray(child)) {
    for (const item of child) append(parent, item);
  } else if (child instanceof Phrases) {
    // 切れ目だけで折るのは、切れ目を書いた文だけ。
    if (parent instanceof HTMLElement) parent.classList.add("phrased");
    for (const part of child.parts) parent.appendChild(part === null ? document.createElement("wbr") : toNode(part));
  } else if (child !== false && child !== null && child !== undefined) {
    parent.appendChild(toNode(child));
  }
}

/** @param {Node | string | number} value */
function toNode(value) {
  return value instanceof Node ? value : document.createTextNode(String(value));
}

/** @param {Element} element @param {Record<string, unknown>} attributes */
function set(element, attributes) {
  for (const [name, value] of Object.entries(attributes)) {
    if (value === false || value === null || value === undefined) continue;
    if (name.startsWith("on") && typeof value === "function") {
      element.addEventListener(name.slice(2), /** @type {EventListener} */ (value));
    } else {
      element.setAttribute(name, value === true ? "" : String(value));
    }
  }
}

/**
 * @template {keyof HTMLElementTagNameMap} T
 * @param {T} tag
 * @param {Record<string, unknown>} [attributes]
 * @param {...(Child | Child[])} children
 * @returns {HTMLElementTagNameMap[T]}
 */
export function h(tag, attributes = {}, ...children) {
  const element = document.createElement(tag);
  set(element, attributes);
  for (const child of children) append(element, child);
  return element;
}

/**
 * @param {string} tag
 * @param {Record<string, unknown>} [attributes]
 * @param {...SVGElement} children
 */
export function svg(tag, attributes = {}, ...children) {
  const element = document.createElementNS("http://www.w3.org/2000/svg", tag);
  set(element, attributes);
  for (const child of children) element.appendChild(child);
  return element;
}

/** 長い名前は中ほどを「…」にする。拡張子が見えるように、末尾は長めに残す。 */
export function shorten(name, head = 10, tail = 12) {
  const letters = Array.from(name);
  if (letters.length <= head + tail + 1) return name;
  return `${letters.slice(0, head).join("")}…${letters.slice(-tail).join("")}`;
}

/** 外から来た名前。文の向きを変える文字が混じっても、周りの文に及ばないようにする。 */
export function name(value, attributes = {}) {
  return h("bdi", attributes, value);
}
