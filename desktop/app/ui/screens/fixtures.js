// 開発用の作り物のデータ。アドレス・名前・ファイル・数は、すべて架空。
"use strict";

/** @typedef {import("./types.js").ScreenData} ScreenData */
/** @typedef {{ id: string, group: string, label: string, data: ScreenData }} Fixture */

const SERVER = "https://shiki.example.com";
const server = /** @type {const} */ ({ kind: "server", address: SERVER });
const cloud = /** @type {const} */ ({ kind: "cloud" });

const NETWORK = "ネットワークや VPN の接続と、アドレスを確かめてください。";
const WAIT = "少し待ってから、もう一度試してください。続くときは管理者に知らせてください。";

const documents = ["ドキュメント", "会議資料"];
const meeting = { name: "会議資料", location: documents };
const LONG = "2026年度 下半期の全体会議と部門の打ち合わせで使った資料と写真の控え";

/** @param {import("./types.js").SyncStatus | null} status @returns {import("./types.js").SyncData} */
function settings(status, changes = {}) {
  return {
    screen: "sync",
    platform: "mac",
    status,
    sync_folders: [
      { name: "会議資料", location: documents, drive_path: ["マイドライブ", "会議資料"], state: "latest" },
      { name: "企画書", location: ["ドキュメント", "企画書"], drive_path: ["マイドライブ", "企画書"], state: "latest" },
    ],
    linked_folders: [{ name: "参考資料", location: ["ドキュメント", "参考資料"], access: "read" }],
    conflicts: [],
    ...changes,
  };
}

/** @param {Partial<import("./types.js").SyncFolder>} first */
const withFirst = (first) => ({
  sync_folders: [
    { ...settings(null).sync_folders[0], ...first },
    settings(null).sync_folders[1],
  ],
});

/** @type {import("./types.js").Conflict[]} */
const conflicts = [
  {
    id: "c1",
    name: "予算案.xlsx",
    pc: { changed_at: "2027-01-12T10:12:00", by: "あなた" },
    drive: { changed_at: "2027-01-12T09:48:00", by: "山本 さん" },
    copy_name: "予算案（このPC）.xlsx",
    choices: ["both", "pc", "drive"],
  },
  {
    id: "c2",
    name: "議事録_定例.docx",
    pc: { changed_at: "2027-01-11T18:30:00", by: "あなた" },
    drive: { changed_at: "2027-01-12T08:05:00", by: "山本 さん" },
    copy_name: "議事録_定例（このPC）.docx",
    choices: ["both", "pc", "drive"],
  },
];

/** @type {Fixture[]} */
export const FIXTURES = [
  { id: "first-cloud", group: "最初の画面", label: "クラウド版", data: { screen: "first", managed_address: null } },
  {
    id: "first-managed",
    group: "最初の画面",
    label: "会社が接続先を決めた PC",
    data: { screen: "first", managed_address: SERVER },
  },
  { id: "login-cloud", group: "最初の画面", label: "ログイン待ち（クラウド版）", data: { screen: "login", server: cloud } },
  { id: "login-server", group: "最初の画面", label: "ログイン待ち（会社のサーバー）", data: { screen: "login", server } },

  {
    id: "link-confirm",
    group: "リンクで届いた接続先",
    label: "確かめる",
    data: { screen: "link", link: { kind: "confirm", address: SERVER, lookalike: false } },
  },
  {
    id: "link-lookalike",
    group: "リンクで届いた接続先",
    label: "似た文字が混じるアドレス",
    data: { screen: "link", link: { kind: "confirm", address: "https://xn--shki-wpa.example.com", lookalike: true } },
  },
  {
    id: "link-long",
    group: "リンクで届いた接続先",
    label: "長いアドレス",
    data: {
      screen: "link",
      link: {
        kind: "confirm",
        address: "https://shiki.internal-tools.headquarters.department-of-something.example.co.jp:8443",
        lookalike: false,
      },
    },
  },
  {
    id: "link-switch",
    group: "リンクで届いた接続先",
    label: "別の Shiki につながっている",
    data: { screen: "link", link: { kind: "switch", current: server, address: "https://shiki.example.org" } },
  },
  {
    id: "link-switch-cloud",
    group: "リンクで届いた接続先",
    label: "クラウド版につながっている",
    data: { screen: "link", link: { kind: "switch", current: cloud, address: SERVER } },
  },
  {
    id: "link-refused",
    group: "リンクで届いた接続先",
    label: "会社の設定と違う",
    data: {
      screen: "link",
      link: { kind: "refused", address: "https://shiki.example.org", managed_address: SERVER },
    },
  },

  { id: "manual-empty", group: "手で入れる", label: "入れる前", data: { screen: "manual", address: "", error: "" } },
  {
    id: "manual-error",
    group: "手で入れる",
    label: "使えないアドレス",
    data: {
      screen: "manual",
      address: "http://shiki.example.com",
      // `AddressError::InsecureHttp` の文。
      error: "http:// のアドレスは使えません。https:// で始まるアドレスを入力してください。",
    },
  },

  {
    id: "failure-unreachable",
    group: "つながらないとき",
    label: "返事がない",
    data: {
      screen: "failure",
      server,
      failure: { message: "Shiki から応答がありません。", hint: NETWORK },
      can_change: true,
    },
  },
  {
    id: "failure-certificate",
    group: "つながらないとき",
    label: "証明書を確かめられない",
    data: {
      screen: "failure",
      server,
      failure: {
        message: "安全な接続を確かめられませんでした（証明書のエラー）。",
        hint: "アドレスを確かめてください。正しいときは管理者に知らせてください。",
      },
      can_change: true,
    },
  },
  {
    id: "failure-server",
    group: "つながらないとき",
    label: "サーバーのエラー",
    data: {
      screen: "failure",
      server,
      failure: { message: "Shiki が応答できない状態です（エラー 503）。", hint: WAIT },
      can_change: true,
    },
  },
  {
    id: "failure-cloud",
    group: "つながらないとき",
    label: "クラウド版に届かない",
    data: {
      screen: "failure",
      server: cloud,
      failure: { message: "Shiki につながりませんでした。", hint: "インターネットの接続を確かめてください。" },
      can_change: true,
    },
  },
  {
    id: "failure-managed",
    group: "つながらないとき",
    label: "会社が接続先を決めた PC",
    data: {
      screen: "failure",
      server,
      failure: { message: "アドレスのサーバーが見つかりません。", hint: NETWORK },
      can_change: false,
    },
  },

  {
    id: "folder-choose",
    group: "フォルダ",
    label: "使い方を選ぶ",
    data: { screen: "folder", step: "choose", available: ["keep", "sync"], selected: "keep", refused: null },
  },
  {
    id: "folder-choose-keep-only",
    group: "フォルダ",
    label: "同期がまだ無い版",
    data: { screen: "folder", step: "choose", available: ["keep"], selected: "keep", refused: null },
  },
  {
    id: "folder-choose-refused",
    group: "フォルダ",
    label: "選べないフォルダ",
    data: {
      screen: "folder",
      step: "choose",
      available: ["keep", "sync"],
      selected: "keep",
      refused: { folder: "ホーム", reason: "ホーム全体は登録できません。中のフォルダを選んでください。" },
    },
  },
  {
    id: "folder-keep-read",
    group: "フォルダ",
    label: "置いたまま使う前の確認（読むだけ）",
    data: { screen: "folder", step: "keep", folder: meeting, can_write: true, access: "read", excluded_count: 3 },
  },
  {
    id: "folder-keep-write",
    group: "フォルダ",
    label: "置いたまま使う前の確認（読んで書く）",
    data: { screen: "folder", step: "keep", folder: meeting, can_write: true, access: "write", excluded_count: 3 },
  },
  {
    id: "folder-keep-no-write",
    group: "フォルダ",
    label: "書き込みがまだ無い版",
    data: { screen: "folder", step: "keep", folder: meeting, can_write: false, access: "read", excluded_count: 0 },
  },
  {
    id: "folder-sync",
    group: "フォルダ",
    label: "Drive にも置く前の確認",
    data: {
      screen: "folder",
      step: "sync",
      folder: meeting,
      file_count: 128,
      total_bytes: 1_200_000_000,
      drive_path: ["マイドライブ", "会議資料"],
      other_viewers: 0,
    },
  },

  { id: "sync-latest", group: "同期の設定", label: "最新", data: settings({ kind: "latest", checked_at: "2027-01-12T10:24:00" }) },
  {
    id: "sync-syncing",
    group: "同期の設定",
    label: "同期中",
    data: settings(
      { kind: "syncing", done: 34, total: 128, remaining_bytes: 880_000_000 },
      withFirst({ state: "syncing", done: 34, total: 128 }),
    ),
  },
  {
    id: "sync-paused",
    group: "同期の設定",
    label: "一時停止",
    data: settings({ kind: "paused" }, {
      sync_folders: settings(null).sync_folders.map((folder) => ({ ...folder, state: "paused" })),
    }),
  },
  {
    id: "sync-bulk-delete",
    group: "同期の設定",
    label: "一時停止（大量の削除）",
    data: settings({ kind: "bulk_delete", folder: "会議資料", missing: 214, total: 236 }, withFirst({ state: "stopped" })),
  },
  {
    id: "sync-conflict",
    group: "同期の設定",
    label: "競合",
    data: settings({ kind: "conflict", count: 2 }, { ...withFirst({ state: "conflict", count: 2 }), conflicts }),
  },
  {
    id: "sync-offline",
    group: "同期の設定",
    label: "つながらない",
    data: settings({ kind: "offline", checked_at: "2027-01-12T09:41:00" }, {
      sync_folders: settings(null).sync_folders.map((folder) => ({ ...folder, state: "waiting" })),
    }),
  },
  {
    id: "sync-held",
    group: "同期の設定",
    label: "保留",
    data: settings({ kind: "held", count: 2 }, withFirst({ state: "held" })),
  },
  {
    id: "sync-permission",
    group: "同期の設定",
    label: "許可が要る（OS）",
    data: settings({ kind: "permission", folder: "会議資料" }, withFirst({ state: "stopped" })),
  },
  {
    id: "sync-signed-out",
    group: "同期の設定",
    label: "許可が要る（ログイン）",
    data: settings({ kind: "signed_out" }, {
      platform: "windows",
      sync_folders: settings(null).sync_folders.map((folder) => ({ ...folder, state: "stopped" })),
    }),
  },
  {
    id: "sync-empty",
    group: "同期の設定",
    label: "フォルダが無い",
    data: settings(null, { sync_folders: [], linked_folders: [] }),
  },
  {
    id: "sync-linked-only",
    group: "同期の設定",
    label: "つなぐフォルダだけ",
    data: settings(null, { sync_folders: [] }),
  },
  {
    id: "sync-long-names",
    group: "同期の設定",
    label: "長い名前と大きな数",
    data: settings({ kind: "bulk_delete", folder: LONG, missing: 98_765, total: 123_456 }, {
      sync_folders: [
        { name: LONG, location: ["ドキュメント", LONG], drive_path: ["マイドライブ", "共有", LONG], state: "stopped" },
      ],
      linked_folders: [
        {
          name: "a_very_long_folder_name_without_any_spaces_or_breaks_2027",
          location: ["ドキュメント", "a_very_long_folder_name_without_any_spaces_or_breaks_2027"],
          access: "write",
        },
      ],
    }),
  },
];

/** @param {string | null} id */
export const fixture = (id) => FIXTURES.find((entry) => entry.id === id);
