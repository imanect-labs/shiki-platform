// 同期の設定。状態と次の操作は先頭の枠にまとめる。枠の位置と高さを固定して、下の一覧が上下しないようにする。
"use strict";

import { FOLDER, SYNC } from "../copy.js";
import { h, name, shorten } from "../dom.js";
import { bytes, count, dateTime, path, time } from "../format.js";
import { button, title } from "./parts.js";

/** @typedef {import("../types.js").Host} Host */
/** @typedef {import("../types.js").SyncStatus} SyncStatus */

/** 枠の中の長いフォルダ名は省く。全体は下の一覧に出る。 */
const inStatus = (folder) => name(shorten(folder, 6, 6), { title: folder });

/** @param {SyncStatus} status */
function words(status) {
  switch (status.kind) {
    case "latest":
      return SYNC.latest(time(status.checked_at));
    case "syncing":
      return SYNC.syncing(count(status.done), count(status.total), bytes(status.remaining_bytes));
    case "paused":
      return SYNC.paused;
    case "bulk_delete":
      return SYNC.bulk(inStatus(status.folder), count(status.missing), count(status.total));
    case "conflict":
      return SYNC.conflict(count(status.count));
    case "offline":
      return SYNC.offline(time(status.checked_at));
    case "held":
      return SYNC.held(count(status.count));
    case "permission":
      return SYNC.permission(inStatus(status.folder));
    case "signed_out":
      return SYNC.signedOut;
  }
}

/**
 * 次にすること。最新と同期中は、することが無いので、止める操作を控えめに置く。
 * @param {SyncStatus} status
 * @param {"mac" | "windows"} platform
 * @param {Host} host
 * @param {() => void} openConflicts
 */
function next(status, platform, host, openConflicts) {
  switch (status.kind) {
    case "latest":
    case "syncing":
      return button(host, SYNC.actions.pause, "pause_sync", { kind: "quiet" });
    case "paused":
      return button(host, SYNC.actions.resume, "resume_sync", { kind: "primary" });
    case "bulk_delete":
      return button(host, SYNC.actions.review, "review_bulk_delete", { kind: "primary" });
    case "conflict":
      return h("button", { type: "button", class: "button primary", onclick: openConflicts }, SYNC.actions.openList);
    case "offline":
      return button(host, SYNC.actions.retry, "retry_sync", { kind: "primary" });
    case "held":
      return button(host, SYNC.actions.reason, "show_held", { kind: "primary" });
    case "permission": {
      const label = platform === "mac" ? SYNC.actions.permissionMac : SYNC.actions.permissionWindows;
      return button(host, label, "open_os_permission", { kind: "primary" });
    }
    case "signed_out":
      return button(host, SYNC.actions.login, "login", { kind: "primary" });
  }
}

/** @param {HTMLElement} element */
function focusSlot(element) {
  element.dataset.focus = "status-action";
  return element;
}

const needsYou = (status) => !["latest", "syncing", "paused"].includes(status.kind);

/** @param {import("../types.js").SyncData} data @param {Host} host @param {() => void} openConflicts */
function statusBox(data, host, openConflicts) {
  const status = data.status;
  if (!status) {
    // 「つなぐ」フォルダだけがあるときは、同期の状態が無いだけで、フォルダはある。
    const none = data.sync_folders.length === 0 && data.linked_folders.length === 0;
    return h(
      "section",
      { class: "status", tabindex: "-1", "aria-label": SYNC.statusRegion },
      h(
        "div",
        { class: "status-text" },
        h("p", { class: "status-title" }, none ? SYNC.emptyTitle : SYNC.noSyncTitle),
        h("p", { class: "status-body" }, SYNC.emptyBody),
      ),
    );
  }
  const text = words(status);
  const progress =
    status.kind === "syncing" &&
    h("progress", { max: status.total, value: status.done, "aria-label": SYNC.kinds.syncing });
  return h(
    "section",
    {
      class: `status${needsYou(status) ? " attention" : ""}`,
      tabindex: "-1",
      "data-state": `${status.kind} ${"folder" in status ? status.folder : ""}`,
      "aria-label": SYNC.statusRegion,
    },
    h(
      "div",
      { class: "status-text" },
      h("p", { class: "kind" }, SYNC.kinds[status.kind]),
      h("p", { class: "status-title" }, text.title),
      h("p", { class: "status-body" }, text.body),
    ),
    focusSlot(next(status, data.platform, host, openConflicts)),
    progress,
  );
}

/** @param {string} heading @param {HTMLElement[]} rows */
function group(heading, rows) {
  if (rows.length === 0) return null;
  return h("section", { class: "group" }, h("h2", {}, heading), h("ul", { class: "panel" }, ...rows));
}

/** @param {string} folderName @param {string[]} lines @param {string} state @param {boolean} marked */
function row(folderName, lines, state, marked) {
  return h(
    "li",
    { class: "row" },
    h(
      "div",
      { class: "row-text" },
      h("p", { class: "row-name" }, name(folderName)),
      ...lines.map((line) => h("p", { class: "row-body" }, name(line))),
    ),
    h("p", { class: marked ? "row-state marked" : "row-state" }, state),
  );
}

/** @param {import("../types.js").Conflict} conflict @param {Map<string, string>} chosen */
function conflictItem(conflict, chosen) {
  chosen.set(conflict.id, "both");
  const version = (kind, value) =>
    h(
      "div",
      { class: "version" },
      h("p", { class: "kind" }, kind),
      h("p", {}, name(SYNC.by(dateTime(value.changed_at), value.by))),
    );
  const options = conflict.choices.map((choice) => {
    const copy = SYNC.choices[choice];
    const id = `${conflict.id}-${choice}`;
    return h(
      "label",
      { class: "option" },
      h("input", {
        type: "radio",
        name: conflict.id,
        value: choice,
        checked: choice === "both",
        "aria-labelledby": `${id}-title`,
        "aria-describedby": `${id}-note`,
        onchange: () => chosen.set(conflict.id, choice),
      }),
      h(
        "span",
        { class: "option-text" },
        h("span", { class: "option-name", id: `${id}-title` }, copy.title),
        h("span", { class: "option-note", id: `${id}-note` }, copy.note(name(shorten(conflict.copy_name, 12, 12)))),
      ),
    );
  });
  return h(
    "li",
    { class: "conflict" },
    h(
      "fieldset",
      {},
      h("legend", {}, name(conflict.name)),
      h("div", { class: "versions" }, version(SYNC.pcVersion, conflict.pc), version(SYNC.driveVersion, conflict.drive)),
      ...options,
    ),
  );
}

/** @param {import("../types.js").SyncData} data @param {Host} host */
export function sync(data, host) {
  /** @type {Map<string, string>} */
  const chosen = new Map();
  const heading = h("h2", { tabindex: "-1", id: "conflicts" }, SYNC.conflictHeading);
  const openConflicts = () => {
    heading.focus({ preventScroll: true });
    heading.scrollIntoView({ block: "start" });
  };
  /** @type {HTMLElement | null} */
  let conflicts = null;
  if (data.conflicts.length > 0) {
    const apply = h(
      "button",
      { type: "button", class: "button primary", "data-command": "resolve_conflicts" },
      SYNC.apply,
    );
    const list = h("ul", { class: "panel" }, ...data.conflicts.map((item) => conflictItem(item, chosen)));
    apply.addEventListener("click", () =>
      host.run("resolve_conflicts", { choices: [...chosen].map(([id, choice]) => ({ id, choice })) }),
    );
    conflicts = h("section", { class: "group" }, heading, list, h("div", { class: "actions" }, apply));
  }

  const synced = data.sync_folders.map((folder) =>
    row(
      folder.name,
      [path(folder.location), SYNC.toDrive(path(folder.drive_path))],
      SYNC.state[folder.state]({
        done: count(folder.done ?? 0),
        total: count(folder.total ?? 0),
        count: count(folder.count ?? 0),
      }),
      folder.state === "conflict" || folder.state === "stopped" || folder.state === "held",
    ),
  );
  const linked = data.linked_folders.map((folder) =>
    row(folder.name, [path(folder.location)], FOLDER.access[folder.access], false),
  );

  return {
    element: h(
      "main",
      { class: "settings" },
      h("header", {}, title(SYNC.title), button(host, SYNC.add, "add_folder")),
      statusBox(data, host, openConflicts),
      conflicts,
      group(SYNC.syncing_heading, synced),
      group(SYNC.linked_heading, linked),
    ),
    escape: null,
  };
}
