// フォルダと使い方を選ぶ画面と、始める前に中身を 1 画面で見せる画面。
"use strict";

import { placement } from "../art.js";
import { COMMON, FOLDER } from "../copy.js";
import { h, name, sentences, shorten } from "../dom.js";
import { bytes, count, path } from "../format.js";
import { actions, button, guided, lead, title } from "./parts.js";

/** @typedef {import("../types.js").Host} Host */

/** @param {import("../types.js").FolderChooseData} data @param {Host} host */
function choose(data, host) {
  let selected = data.selected;
  const options = data.available.map((use) => {
    const copy = FOLDER.uses[use];
    const radio = h("input", {
      type: "radio",
      name: "use",
      value: use,
      id: `use-${use}`,
      checked: use === selected,
      "aria-labelledby": `use-${use}-title`,
      "aria-describedby": `use-${use}-body`,
      onchange: () => {
        selected = use;
      },
    });
    return h(
      "label",
      { class: "choice" },
      radio,
      h(
        "span",
        { class: "choice-face" },
        placement(use),
        h(
          "span",
          { class: "choice-text" },
          h("span", { class: "choice-name", id: `use-${use}-title` }, copy.title),
          h("span", { class: "choice-body", id: `use-${use}-body` }, copy.body),
        ),
      ),
    );
  });
  const pick = h(
    "button",
    { type: "button", class: "button primary", "data-command": "pick_folder" },
    FOLDER.pick,
  );
  pick.addEventListener("click", () => host.run("pick_folder", { use: selected }));
  return {
    element: guided(
      3,
      title(FOLDER.title),
      lead(FOLDER.lead),
      h(
        "fieldset",
        { class: `choices count-${options.length}` },
        h("legend", { class: "visually-hidden" }, FOLDER.legend),
        ...options,
      ),
      data.refused &&
        h(
          "div",
          { class: "notice", role: "alert" },
          h("p", { class: "notice-name" }, FOLDER.refused(name(shorten(data.refused.folder)))),
          h("p", { class: "notice-body" }, sentences(data.refused.reason)),
        ),
      actions(button(host, FOLDER.later, "skip_folder", { kind: "quiet" }), pick),
    ),
    escape: null,
  };
}

/** @param {string} kind @param {import("../dom.js").Child} value @param {import("../dom.js").Child} [note] */
function fact(kind, value, note) {
  return h(
    "div",
    { class: "fact" },
    h("dt", {}, kind),
    h("dd", {}, h("div", { class: "fact-value" }, value), note && h("div", { class: "fact-note" }, note)),
  );
}

/** @param {import("../types.js").FolderKeepData} data @param {Host} host */
function keep(data, host) {
  // 書き込みがまだ無い版では、見せたとおりの「読むだけ」を送る。
  let access = data.can_write ? data.access : "read";
  const note = h("p", { class: "fact-note", id: "access-note", "aria-live": "polite" });
  const showNote = () => note.replaceChildren(h("span", {}, FOLDER.accessNote[access]));
  showNote();

  const ability = data.can_write
    ? h(
        "fieldset",
        { class: "segmented", "aria-describedby": "access-note" },
        h("legend", { class: "visually-hidden" }, FOLDER.ability),
        ...["read", "write"].map((value) =>
          h(
            "label",
            {},
            h("input", {
              type: "radio",
              name: "access",
              value,
              checked: value === access,
              onchange: () => {
                access = /** @type {import("../types.js").Access} */ (value);
                showNote();
              },
            }),
            h("span", {}, FOLDER.access[value]),
          ),
        ),
      )
    : h("div", { class: "fact-value" }, FOLDER.access.read);

  const start = h("button", { type: "button", class: "button primary", "data-command": "start_keep" }, FOLDER.startKeep);
  start.addEventListener("click", () => host.run("start_keep", { access }));

  return {
    element: guided(
      3,
      title(FOLDER.keepTitle(name(shorten(data.folder.name)))),
      lead(FOLDER.confirmLead),
      h(
        "dl",
        { class: "facts" },
        fact(FOLDER.location, name(path(data.folder.location))),
        h("div", { class: "fact" }, h("dt", {}, FOLDER.ability), h("dd", {}, ability, note)),
        fact(FOLDER.people, FOLDER.onlyYou),
        fact(FOLDER.excluded, FOLDER.excludedValue(count(data.excluded_count)), FOLDER.excludedNote),
        fact(FOLDER.sent, FOLDER.sentValue),
        fact(FOLDER.quit, FOLDER.quitKeep),
      ),
      actions(button(host, COMMON.back, "back_to_choose", { kind: "quiet" }), start),
    ),
    escape: "back_to_choose",
  };
}

/** @param {import("../types.js").FolderSyncData} data @param {Host} host */
function sync(data, host) {
  const viewers = data.other_viewers === 0 ? FOLDER.onlyYou : FOLDER.others(count(data.other_viewers));
  return {
    element: guided(
      3,
      title(FOLDER.syncTitle(name(shorten(data.folder.name)))),
      lead(FOLDER.confirmLead),
      h(
        "dl",
        { class: "facts" },
        fact(FOLDER.content, FOLDER.contentValue(count(data.file_count), bytes(data.total_bytes))),
        fact(FOLDER.location, name(path(data.folder.location))),
        fact(FOLDER.drive, name(path(data.drive_path))),
        fact(FOLDER.viewers, viewers, FOLDER.viewersNote),
        fact(FOLDER.direction, FOLDER.directionValue, FOLDER.directionNote),
        fact(FOLDER.quit, FOLDER.quitSync),
        fact(FOLDER.lost, FOLDER.lostValue, FOLDER.lostNote),
      ),
      actions(
        button(host, COMMON.back, "back_to_choose", { kind: "quiet" }),
        button(host, FOLDER.startSync, "start_sync", { kind: "primary" }),
      ),
    ),
    escape: "back_to_choose",
  };
}

/**
 * @param {import("../types.js").FolderChooseData | import("../types.js").FolderKeepData
 *   | import("../types.js").FolderSyncData} data
 * @param {Host} host
 */
export function folder(data, host) {
  if (data.step === "choose") return choose(data, host);
  if (data.step === "keep") return keep(data, host);
  return sync(data, host);
}
