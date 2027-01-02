// どの画面でも使う部品。
"use strict";

import { crest } from "../art.js";
import { h } from "../dom.js";

/**
 * @param {import("../types.js").Host} host
 * @param {string} label
 * @param {string} command
 * @param {{ kind?: "primary" | "secondary" | "quiet" | "text", big?: boolean, args?: Record<string, unknown>,
 *   autofocus?: boolean }} [options]
 */
export function button(host, label, command, options = {}) {
  const { kind = "secondary", big = false, args, autofocus = false } = options;
  return h(
    "button",
    {
      type: "button",
      class: `button ${kind}${big ? " big" : ""}`,
      "data-command": command,
      "data-autofocus": autofocus,
      onclick: () => host.run(command, args),
    },
    label,
  );
}

/** 画面の見出し。開いたときのフォーカス先にもなる（読み上げが、何の画面かを最初に読む）。 */
export function title(content) {
  return h("h1", { tabindex: "-1" }, content);
}

export const lead = (content) => h("p", { class: "lead" }, content);

/**
 * 初回と接続の画面の枠。左（狭い窓では上）に絵、右に中身。
 * @param {number} lit 灯す紋の数
 * @param {...(import("../dom.js").Child | import("../dom.js").Child[])} children
 */
export function guided(lit, ...children) {
  const mark = h("div", { class: "lockup", "aria-hidden": "true" });
  mark.append(h("img", { src: "../logo.svg", alt: "", width: 28, height: 28 }), h("span", {}, "Shiki"));
  return h(
    "div",
    { class: "guided" },
    h("div", { class: "art", "aria-hidden": "true" }, crest(lit), h("span", { class: "wordmark" }, "Shiki")),
    h("main", {}, mark, h("div", { class: "column" }, ...children)),
  );
}

export const actions = (...children) => h("div", { class: "actions" }, ...children);

/** 長いアドレスは `.` と `/` の後で折る。文字は足さない。 */
function breakable(value) {
  // 後読みの正規表現は、古い WebKit で読み込みごと失敗するので使わない。
  const pieces = value.match(/[^./]*[./]|[^./]+$/g) ?? [value];
  return pieces.flatMap((piece, i) => (i === 0 ? [piece] : [h("wbr"), piece]));
}

/**
 * 接続先を、種類の名前と大きな文字で見せる。
 * @param {string} kind
 * @param {import("../types.js").ServerRef} server
 * @param {string} cloudName
 */
export function place(kind, server, cloudName) {
  const value = h("p", { class: "address" });
  if (server.kind === "cloud") {
    value.append(cloudName);
  } else {
    const [, scheme = "", rest = server.address] = /^([a-z]+:\/\/)?(.*)$/s.exec(server.address) ?? [];
    value.append(h("span", { class: "scheme" }, scheme), h("bdi", { dir: "ltr" }, ...breakable(rest)));
  }
  return h("div", { class: "place-block" }, h("p", { class: "kind" }, kind), value);
}
