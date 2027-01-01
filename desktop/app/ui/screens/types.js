// 設定の画面が受け取るデータの形。画面はこの形だけを見て描き、自分では何も取りに行かない。
// 本物のコマンドをつなぐときは、Rust 側で同じ名前（serde の既定の snake_case）の値を返す。
"use strict";

/**
 * 接続先。クラウド版のアドレスはアプリが持つので、画面には渡さない。
 * @typedef {{ kind: "cloud" } | { kind: "server", address: string }} ServerRef
 */

/** @typedef {{ screen: "first", managed_address: string | null }} FirstData */

/** @typedef {{ screen: "login", server: ServerRef }} LoginData */

/**
 * リンクを受け取ったときの画面。どれを出すかは Rust が決める。同じ接続先のリンクでは画面を出さない。
 * `lookalike` は、似た文字が混じるアドレス（`xn--` の形にして渡す）。
 * @typedef {{ kind: "confirm", address: string, lookalike: boolean }
 *   | { kind: "switch", current: ServerRef, address: string }
 *   | { kind: "refused", address: string, managed_address: string }} LinkState
 */
/** @typedef {{ screen: "link", link: LinkState }} LinkData */

/** @typedef {{ screen: "manual", address: string, error: string }} ManualData */

/**
 * `failure` は `probe::Failure` と同じ形。
 * @typedef {{ screen: "failure", server: ServerRef, failure: { message: string, hint: string }, can_change: boolean }} FailureData
 */

/** @typedef {"keep" | "sync"} FolderUse */
/** @typedef {"read" | "write"} Access */
/** 場所は、見せる名前を上から並べたもの。絶対パスは渡さない。 */
/** @typedef {{ name: string, location: string[] }} FolderRef */

/**
 * `available` は、今の版で使える使い方。まだ使えないものは画面に出さない。
 * @typedef {{ screen: "folder", step: "choose", available: FolderUse[], selected: FolderUse,
 *   refused: { folder: string, reason: string } | null }} FolderChooseData
 */
/**
 * @typedef {{ screen: "folder", step: "keep", folder: FolderRef, can_write: boolean, access: Access,
 *   excluded_count: number }} FolderKeepData
 */
/**
 * @typedef {{ screen: "folder", step: "sync", folder: FolderRef, file_count: number, total_bytes: number,
 *   drive_path: string[], other_viewers: number }} FolderSyncData
 */

/**
 * 同期の今の状態。複数が重なるときは、操作が必要なほうを Rust が選び、1 つだけ渡す。時刻は ISO 8601。
 * @typedef {{ kind: "latest", checked_at: string }
 *   | { kind: "syncing", done: number, total: number, remaining_bytes: number }
 *   | { kind: "paused" }
 *   | { kind: "bulk_delete", folder: string, missing: number, total: number }
 *   | { kind: "conflict", count: number }
 *   | { kind: "offline", checked_at: string }
 *   | { kind: "held", count: number }
 *   | { kind: "permission", folder: string }
 *   | { kind: "signed_out" }} SyncStatus
 */
/** `waiting` は、Shiki に届かず、最新かどうかを確かめられない。 */
/** @typedef {"latest" | "syncing" | "paused" | "conflict" | "stopped" | "held" | "waiting"} FolderState */
/**
 * @typedef {{ name: string, location: string[], drive_path: string[], state: FolderState,
 *   done?: number, total?: number, count?: number }} SyncFolder
 */
/** @typedef {{ name: string, location: string[], access: Access }} LinkedFolder */
/** @typedef {"both" | "pc" | "drive"} ConflictChoice */
/**
 * `id` は、どちらかの版が変わったら別の値にする。画面は同じ `id` の選択を描き直しの後も残すので、
 * 本人が見ていない版に、前の選択が当たらないようにする。
 * @typedef {{ id: string, name: string, pc: { changed_at: string, by: string },
 *   drive: { changed_at: string, by: string }, copy_name: string, choices: ConflictChoice[] }} Conflict
 */
/**
 * @typedef {{ screen: "sync", platform: "mac" | "windows", status: SyncStatus | null,
 *   sync_folders: SyncFolder[], linked_folders: LinkedFolder[], conflicts: Conflict[] }} SyncData
 */

/**
 * @typedef {FirstData | LoginData | LinkData | ManualData | FailureData
 *   | FolderChooseData | FolderKeepData | FolderSyncData | SyncData} ScreenData
 */

/**
 * 画面からの操作を受け持つ側。名前と引数は commands.js にそろえる。
 * @typedef {{ run: (command: string, args?: Record<string, unknown>) => void }} Host
 */

export {};
