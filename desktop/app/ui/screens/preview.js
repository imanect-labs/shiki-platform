// 開発用の Host。アプリのコマンドは呼ばず、押した操作を覚えて、次の状態へ移る。
"use strict";

import { fixture } from "./fixtures.js";
import { mount } from "./mount.js";

/** 操作の次に見せる状態。無いものは、その場にとどまる。 */
const NEXT = {
  login: "login-cloud",
  open_manual: "manual-empty",
  cancel_login: "first-cloud",
  connect: "login-server",
  dismiss_link: "first-cloud",
  keep_current: "sync-latest",
  switch_server: "login-server",
  cancel_setup: "first-cloud",
  retry_connection: "login-server",
  skip_folder: "sync-empty",
  back_to_choose: "folder-choose",
  start_keep: "sync-latest",
  start_sync: "sync-syncing",
  add_folder: "folder-choose",
  pause_sync: "sync-paused",
  resume_sync: "sync-syncing",
  retry_sync: "sync-latest",
  resolve_conflicts: "sync-latest",
};

const root = /** @type {HTMLElement} */ (document.getElementById("screen"));
const log = [];
Object.assign(window, { previewLog: log });

const host = {
  run(command, args) {
    log.push({ command, args: args ?? {} });
    if (command === "pick_folder") show(args?.use === "sync" ? "folder-sync" : "folder-keep-read");
    else if (command in NEXT) show(NEXT[command]);
  },
};

/** @param {string | null} id */
function show(id) {
  const found = fixture(id);
  if (!found) {
    location.replace("dev.html");
    return;
  }
  history.replaceState(null, "", `?state=${found.id}`);
  mount(root, found.data, host);
}

show(new URLSearchParams(location.search).get("state"));
