// データから画面を描く入口。本物のコマンドをつなぐときも、この 1 つを呼ぶ。
"use strict";

import { failure, first, link, login, manual } from "./views/connect.js";
import { folder } from "./views/folder.js";
import { sync } from "./views/sync.js";

/** @typedef {(data: any, host: import("./types.js").Host) => { element: HTMLElement, escape: string | null }} View */

/** @type {Record<string, View>} */
const VIEWS = { first, login, link, manual, failure, folder, sync };

/** @type {AbortController | null} */
let keys = null;

/**
 * 同期の設定は、開いたまま状態が変わる。描き直しても、本人が選んだ丸とフォーカスの位置は変えない。
 * 状態の枠の操作だけは、同じ操作のときに限る（`command`）。
 * ほかの画面は、毎回最初から出す（新しいアドレスの「つなぐ」に、前のフォーカスが残らないように）。
 * @param {HTMLElement} root
 */
function remember(root) {
  const radios = [...root.querySelectorAll("input[type=radio]:checked")].map((input) => radio(input));
  const active = document.activeElement;
  if (!(active instanceof HTMLElement) || !root.contains(active)) return { radios, focus: null, command: null };
  const focus = active.matches("input[type=radio]")
    ? radio(active)
    : active.dataset.focus
      ? `[data-focus="${active.dataset.focus}"]`
      : active.dataset.command
        ? `[data-command="${active.dataset.command}"]`
        : active.id
          ? `#${CSS.escape(active.id)}`
          : "h1";
  const command = active.dataset.focus ? (active.dataset.command ?? "") : null;
  return { radios, focus, command };
}

/** @param {Element} input */
const radio = (input) =>
  `input[name="${CSS.escape(input.getAttribute("name") ?? "")}"][value="${CSS.escape(input.getAttribute("value") ?? "")}"]`;

/** 状態が変わったことを読み上げる場所。描き直しても残るように、画面の外に 1 つだけ置く。 */
function announce(text) {
  let region = document.getElementById("announce");
  if (!region) {
    region = document.createElement("p");
    region.id = "announce";
    region.className = "visually-hidden";
    region.setAttribute("role", "status");
    document.body.appendChild(region);
  }
  region.textContent = text;
}

/** 読み上げの区切り。見出しの種類の名前は状態をまたいで同じものがあるので、状態そのもので比べる。 */
const statusOf = (/** @type {HTMLElement} */ element) =>
  element.querySelector(".status")?.getAttribute("data-state") ?? "";

/**
 * 2 度押しの 2 回目と、押したままの Enter は捨てる。同じ要求が 2 回飛んだり、
 * 替わった画面の操作まで進んだりしないようにする。
 * @param {HTMLElement} root
 * @param {AbortSignal} signal
 */
function onlyOnce(root, signal) {
  root.addEventListener(
    "click",
    (event) => {
      if (event.detail < 2 || !(event.target instanceof Element) || !event.target.closest("button")) return;
      event.preventDefault();
      event.stopPropagation();
    },
    { capture: true, signal },
  );
  document.addEventListener(
    "keydown",
    (event) => {
      if (event.key === "Enter" && event.repeat) event.preventDefault();
    },
    { signal },
  );
}

/**
 * @param {HTMLElement} root
 * @param {import("./types.js").ScreenData} data
 * @param {import("./types.js").Host} host
 */
export function mount(root, data, host) {
  const { element, escape } = VIEWS[data.screen](data, host);
  const update = data.screen === "sync" && root.dataset.screen === "sync";
  const kept = update ? remember(root) : null;
  const before = update ? statusOf(root) : "";

  root.replaceChildren(element);
  root.dataset.screen = data.screen;

  keys?.abort();
  keys = new AbortController();
  onlyOnce(root, keys.signal);
  document.addEventListener(
    "keydown",
    (event) => {
      // 日本語の変換を取り消す Esc では、画面を戻さない。
      if (event.key !== "Escape" || event.isComposing || event.keyCode === 229 || event.repeat) return;
      // 入力欄に文があるときは戻らない。打ったアドレスは、画面を替えると残らない。
      if (event.target instanceof HTMLInputElement && event.target.type === "text" && event.target.value) return;
      if (escape) host.run(escape);
    },
    { signal: keys.signal },
  );

  if (kept) {
    for (const selector of kept.radios) {
      const input = element.querySelector(selector);
      if (input instanceof HTMLInputElement && !input.checked) input.click();
    }
    let target = kept.focus && (element.querySelector(kept.focus) ?? element.querySelector("h1"));
    // 状態の枠の操作が別のものに替わったら、枠に置く。打った Enter が、押すつもりのない操作にならないように。
    if (target && kept.command !== null && target.getAttribute("data-command") !== (kept.command || null)) {
      target = element.querySelector(".status");
    }
    if (target instanceof HTMLElement) target.focus({ preventScroll: true });
    // 件数が進むだけでは読まない。状態の種類が変わったときに 1 回読む。
    if (statusOf(element) !== before) announce(element.querySelector(".status-text")?.textContent ?? "");
    return;
  }
  announce("");
  const target = element.querySelector("[data-autofocus]") ?? element.querySelector("h1");
  if (!(target instanceof HTMLElement)) return;
  target.focus({ preventScroll: true });
  // 小さい窓で、フォーカスした操作が下に隠れたままにならないようにする。
  target.scrollIntoView({ block: "nearest" });
}
