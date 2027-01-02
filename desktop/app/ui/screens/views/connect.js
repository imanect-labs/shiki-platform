// 最初の画面、ログイン待ち、リンクで届いた接続先、手での入力、つながらないとき。
"use strict";

import { COMMON, FAILURE, FIRST, LINK, LOGIN, MANUAL } from "../copy.js";
import { h, sentences } from "../dom.js";
import { actions, button, guided, lead, place, title } from "./parts.js";

/** @typedef {import("../types.js").Host} Host */

/** @param {import("../types.js").FirstData} data @param {Host} host */
export function first(data, host) {
  const foot = data.managed_address
    ? h(
        "div",
        { class: "foot" },
        h("p", { class: "note" }, FIRST.managed),
        h("p", { class: "note address-small" }, data.managed_address),
      )
    : h("div", { class: "foot" }, button(host, FIRST.company, "open_manual", { kind: "text" }));
  return {
    element: guided(
      1,
      title(FIRST.title),
      lead(FIRST.lead),
      button(host, FIRST.login, "login", { kind: "primary", big: true }),
      foot,
    ),
    escape: null,
  };
}

/** @param {import("../types.js").LoginData} data @param {Host} host */
export function login(data, host) {
  const server = data.server;
  return {
    element: guided(
      2,
      title(LOGIN.title),
      lead(server.kind === "cloud" ? LOGIN.leadCloud : LOGIN.leadServer),
      server.kind === "server" && place(COMMON.address, server, COMMON.cloud),
      h(
        "div",
        { class: "waiting", role: "status" },
        h("span", { class: "spinner", "aria-hidden": "true" }),
        h("p", {}, LOGIN.waiting),
      ),
      actions(
        button(host, COMMON.back, "cancel_login", { kind: "quiet" }),
        button(host, LOGIN.reopen, "reopen_login"),
      ),
    ),
    escape: "cancel_login",
  };
}

/** @param {import("../types.js").LinkData} data @param {Host} host */
export function link(data, host) {
  const state = data.link;
  /** @type {import("../types.js").ServerRef} */
  const next = { kind: "server", address: state.address };

  if (state.kind === "switch") {
    return {
      element: guided(
        4,
        title(LINK.switchTitle),
        lead(LINK.switchLead),
        place(LINK.current, state.current, COMMON.cloud),
        place(LINK.next, next, COMMON.cloud),
        h("p", { class: "note" }, LINK.consequence),
        actions(
          button(host, LINK.switch, "switch_server", { args: { address: state.address } }),
          // 目立たせるのも、Enter が効くのも、何も変えないほう。
          button(host, LINK.keep, "keep_current", { kind: "primary", autofocus: true }),
        ),
      ),
      escape: "keep_current",
    };
  }

  if (state.kind === "refused") {
    return {
      element: guided(
        4,
        title(LINK.refusedTitle),
        lead(LINK.refusedLead),
        place(LINK.managed, { kind: "server", address: state.managed_address }, COMMON.cloud),
        place(LINK.next, next, COMMON.cloud),
        actions(button(host, COMMON.close, "dismiss_link", { kind: "primary" })),
      ),
      escape: "dismiss_link",
    };
  }

  // 開いた直後のフォーカスは見出しに置く。打っていた途中の Enter で、つながないようにするため。
  return {
    element: guided(
      1,
      title(LINK.title),
      lead(LINK.lead),
      place(COMMON.address, next, COMMON.cloud),
      state.lookalike && h("p", { class: "caution" }, LINK.lookalike),
      h("p", { class: "note" }, LINK.quiet),
      actions(
        button(host, LINK.dismiss, "dismiss_link", { kind: "quiet" }),
        button(host, LINK.connect, "connect", { kind: "primary", args: { address: state.address } }),
      ),
    ),
    escape: "dismiss_link",
  };
}

/** @param {import("../types.js").ManualData} data @param {Host} host */
export function manual(data, host) {
  const input = h("input", {
    id: "address",
    type: "text",
    inputmode: "url",
    autocomplete: "off",
    autocapitalize: "off",
    autocorrect: "off",
    spellcheck: "false",
    placeholder: MANUAL.example,
    value: data.address,
    "aria-describedby": "address-error",
    "aria-invalid": data.error ? "true" : null,
    "data-autofocus": true,
  });
  const error = h("p", { id: "address-error", class: "error", role: "alert" }, sentences(data.error));
  input.addEventListener("input", () => {
    error.textContent = "";
    input.removeAttribute("aria-invalid");
  });
  const form = h(
    "form",
    {
      novalidate: true,
      onsubmit: (event) => {
        event.preventDefault();
        host.run("connect", { address: input.value.trim() });
      },
    },
    h("label", { for: "address" }, MANUAL.label),
    input,
    error,
    actions(
      button(host, COMMON.back, "cancel_setup", { kind: "quiet" }),
      h("button", { type: "submit", class: "button secondary", "data-command": "connect" }, LINK.connect),
    ),
  );
  return {
    element: guided(
      1,
      title(MANUAL.title),
      lead(MANUAL.lead),
      h("ol", { class: "steps" }, ...MANUAL.steps.map((step) => h("li", {}, step))),
      form,
    ),
    escape: "cancel_setup",
  };
}

/** @param {import("../types.js").FailureData} data @param {Host} host */
export function failure(data, host) {
  return {
    element: guided(
      1,
      title(FAILURE.title),
      // 起きたこと → 残っているもの（つなごうとした先）→ 次の一手、の順に並べる。
      h(
        "div",
        { class: "notice", role: "alert" },
        h("p", { class: "notice-name" }, sentences(data.failure.message)),
        data.failure.hint && h("p", { class: "notice-body" }, sentences(data.failure.hint)),
      ),
      place(FAILURE.tried, data.server, COMMON.cloud),
      actions(
        data.can_change && button(host, FAILURE.change, "open_manual"),
        button(host, COMMON.retry, "retry_connection", { kind: "primary" }),
      ),
    ),
    escape: null,
  };
}
