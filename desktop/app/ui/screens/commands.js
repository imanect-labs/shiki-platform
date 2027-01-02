// 画面ごとに要るコマンド。本物をつなぐときは、この一覧の分だけを、その画面を出す窓の capability に足す。
// `load` は画面のデータを返す 1 回分。`events` はアプリから画面へ知らせる変化。`actions` は画面の操作。
// 今の実装にあるのは `setup_state`・`connect`・`cancel_setup` だけで、ほかはまだ無い。
// `link_state` はアドレスの形を調べるだけにする。名前の解決も含めて、本人が `connect` を押すまで何も送らない。
// 確かめる画面を出している間に別のリンクが届いても、出ているアドレスは差し替えない（押す直前に行き先が替わらないように）。
"use strict";

/** @typedef {{ load: string, events: string[], actions: Record<string, string> }} ScreenCommands */

/** @type {Record<string, ScreenCommands>} */
export const COMMANDS = {
  first: {
    load: "setup_state",
    events: [],
    actions: {
      login: "クラウド版か、管理者が設定した接続先でログインを始める",
      open_manual: "アドレスを入れる画面に替える",
    },
  },
  login: {
    load: "login_state",
    events: ["login_finished", "login_failed"],
    actions: {
      reopen_login: "前のログインの要求を無効にして、新しい要求でブラウザを開く（同じ URL を 2 回使わない）",
      cancel_login: "始めたログインを無効にして戻る",
    },
  },
  link: {
    load: "link_state",
    events: ["link_received"],
    actions: {
      connect: "{ address } 確かめたアドレスにつないで、ログインを始める",
      dismiss_link: "何も送らずにリンクを捨てる",
      keep_current: "今の接続先のまま、本体の窓に戻る",
      switch_server: "{ address } ログアウトして、接続先を替える",
    },
  },
  manual: {
    load: "setup_state",
    events: [],
    actions: {
      connect: "{ address } アドレスを検査し、つないでログインを始める",
      cancel_setup: "前の画面に戻る",
    },
  },
  failure: {
    load: "setup_state",
    events: ["connection_lost"],
    actions: {
      retry_connection: "同じ接続先につなぎ直す",
      open_manual: "アドレスを入れる画面に替える",
    },
  },
  folder: {
    load: "folder_state",
    events: [],
    actions: {
      skip_folder: "フォルダを選ばずに先へ進む",
      pick_folder: "{ use } OS の選択ダイアログを開き、選んだ場所を調べる",
      back_to_choose: "使い方を選ぶ画面に戻る",
      start_keep: "{ access } 示した内容でフォルダを許可する",
      start_sync: "示した内容で同期を始める",
    },
  },
  sync: {
    load: "sync_state",
    events: ["sync_changed"],
    actions: {
      add_folder: "使い方を選ぶ画面を開く",
      pause_sync: "同期を一時停止する",
      resume_sync: "同期を再開する",
      review_bulk_delete: "なくなったファイルの一覧を開く",
      retry_sync: "接続を確かめ直す",
      show_held: "保留の件数と理由を開く",
      open_os_permission: "OS の許可の設定を開く",
      login: "ログインし直す",
      resolve_conflicts: "{ choices: [{ id, choice }] } 選んだ内容で競合を片付ける",
    },
  },
};
