// 画面の文は、ここに集める（後でほかの言語を足せるように）。`|` は、そこで改行してよい切れ目。
"use strict";

import { ph } from "./dom.js";

export const COMMON = {
  back: "戻る",
  close: "閉じる",
  retry: "もう一度",
  address: "アドレス",
  cloud: "クラウド版の Shiki",
};

export const FIRST = {
  title: ph`Shiki に|ログイン`,
  lead: ph`パスワードは、|ふだんお使いの|ブラウザで|入力します。`,
  login: "ログイン",
  company: "会社のサーバーにある Shiki につなぐ",
  managed: ph`接続先は、|会社が|決めています。`,
};

export const LOGIN = {
  title: ph`続きは|ブラウザで`,
  leadCloud: ph`ブラウザに、|Shiki の|ログイン画面を|出しました。`,
  leadServer: ph`ブラウザに、|次の Shiki の|ログイン画面を|出しました。`,
  waiting: ph`ログインが|終わるのを|待っています。|この画面は|自動で|進みます。`,
  reopen: "ブラウザを開き直す",
};

export const LINK = {
  title: ph`この Shiki に|つなぎますか`,
  lead: ph`仕事で使っている |Shiki の|アドレスか、|よく見てください。`,
  quiet: ph`ボタンを|押すまでは、|このアドレスと|通信しません。`,
  connect: "つないでログイン",
  dismiss: "つながない",
  lookalike: ph`見た目の似た|別の文字が|含まれています。|違いが分かるように、|「xn--」で始まる形で|表示しています。|心当たりが|なければ、|つながないでください。`,
  switchTitle: ph`接続先を|切り替えますか`,
  switchLead: ph`開いたリンクは、|今とは別の |Shiki を|指しています。`,
  current: "今の接続先",
  next: "リンクの接続先",
  consequence: ph`切り替えた場合、|今の Shiki は|ログアウトになり、|フォルダの設定も|持ち越しません。`,
  switch: "切り替える",
  keep: "今のまま使う",
  refusedTitle: ph`このリンクは|開けません`,
  refusedLead: ph`この PC の|接続先は|会社が|決めているため、|変えられません。`,
  managed: "会社が決めた接続先",
};

export const MANUAL = {
  title: ph`会社のサーバーの |Shiki に|つなぐ`,
  lead: ph`ブラウザから|開ける場合は、|アドレスの|入力は|要りません。`,
  steps: [
    ph`仕事で使っている |Shiki を、|ブラウザで|表示します。`,
    ph`メニューから|「デスクトップ版」へ進み、|「デスクトップ版で開く」を|選びます。`,
  ],
  label: ph`この方法が|使えないときの|アドレス`,
  example: "https://shiki.example.com",
};

export const FAILURE = {
  title: ph`Shiki に|つながりません`,
  tried: "つなごうとした先",
  change: "接続先を変える",
};

export const FOLDER = {
  title: ph`PC のフォルダの|使い方を|選びます`,
  lead: ph`フォルダごとに|選びます。|設定から、|いつでも|追加できます。`,
  legend: "フォルダの使い方",
  uses: {
    keep: {
      title: ph`PC に置いたまま|使う`,
      body: ph`ファイルは|移動しません。|あなたの質問に|答えるために、|Shiki が|読みます。`,
    },
    sync: {
      title: ph`Drive にも|置く`,
      body: ph`同じファイルを |Drive に|保存します。|ほかの端末から|開いたり、|人と共有したり|できます。`,
    },
  },
  later: "あとで決める",
  pick: "フォルダを選ぶ",
  refused: (folder) => ph`「${folder}」は|選べません`,

  keepTitle: (folder) => ph`「${folder}」を |Shiki で|使います`,
  syncTitle: (folder) => ph`「${folder}」を |Drive にも|置きます`,
  confirmLead: ph`始める前に、|内容を|確かめてください。`,
  location: "場所",
  ability: "Shiki ができること",
  access: { read: "読むだけ", write: "読んで書く" },
  accessNote: {
    read: ph`ファイルは|変えません。`,
    write: ph`書き換える前に、|この PC で|毎回|確認します。`,
  },
  people: "使える人",
  onlyYou: "あなただけ",
  excluded: "対象から外すもの",
  excludedValue: (n) => `${n}\u00a0個のファイル`,
  excludedNote: ph`パスワードや鍵を|含みそうな|ファイルは|読みません。|ただし、|すべてを|見分けられるとは|限りません。`,
  sent: "読んだ内容",
  sentValue: ph`回答のために |AI へ|送ります`,
  quit: "アプリを終了中",
  quitKeep: ph`このフォルダは|使えません。`,
  quitSync: ph`同期は|止まります。`,
  startKeep: "このフォルダを使う",

  content: "中身",
  contentValue: (n, size) => `${n}\u00a0個のファイル、${size}`,
  drive: "Drive の場所",
  viewers: "見られる人",
  others: (n) => `あなたと、ほかに ${n}\u00a0人`,
  viewersNote: ph`Drive で|共有すると、|増えます。`,
  direction: "反映の向き",
  directionValue: ph`PC から Drive への|一方向`,
  directionNote: ph`Drive 側の変更は、|この PC に|反映しません。|PC で削除しても、|Drive の|ファイルは|消しません。`,
  lost: "権限を失ったら",
  lostValue: ph`PC のファイルは|残ります`,
  lostNote: ph`同期の対象からは|外れます。`,
  startSync: "同期を始める",
};

export const SYNC = {
  title: ph`PC のフォルダ`,
  add: "フォルダを追加",
  statusRegion: "同期の状態",
  kinds: {
    latest: "最新",
    syncing: "同期中",
    paused: "一時停止",
    bulk_delete: "一時停止",
    conflict: "競合",
    offline: "つながらない",
    held: "保留",
    permission: "許可が必要",
    signed_out: "許可が必要",
  },
  latest: (at) => ({ title: ph`すべて|最新です`, body: ph`${at} に|確認しました。` }),
  syncing: (done, total, rest) => ({
    title: ph`${total} 個中 |${done} 個を|送りました`,
    body: ph`残りは |${rest} です。|窓を閉じても|続きます。`,
  }),
  paused: { title: ph`同期を|止めています`, body: ph`再開するまで、|Drive には|何も送りません。` },
  bulk: (folder, missing, total) => ({
    title: ph`「${folder}」の|同期を|止めました`,
    body: ph`PC の ${total} 個のうち |${missing} 個が|見つかりません。|Drive はそのままです。`,
  }),
  conflict: (n) => ({
    title: ph`${n} 個のファイルが|両方で|変わりました`,
    body: ph`選ぶまで、|どちらの版も|消しません。`,
  }),
  offline: (at) => ({
    title: ph`Shiki に|届きません`,
    body: ph`最後の確認は |${at} です。|PC のファイルは|そのまま使えます。`,
  }),
  held: (n) => ({
    title: ph`${n} 個の変更を|保留しています`,
    body: ph`理由を|確かめて|解けるまで、|どこにも|送りません。`,
  }),
  permission: (folder) => ({
    title: ph`「${folder}」を|読めません`,
    body: ph`このフォルダを|使う許可が|オフになっています。`,
  }),
  signedOut: { title: ph`もう一度|ログインが|必要です`, body: ph`ログインするまで、|同期は|進みません。` },
  actions: {
    pause: "一時停止",
    resume: "再開する",
    review: "内容を確かめる",
    openList: "ファイルを見る",
    retry: "もう一度試す",
    reason: "理由を見る",
    permissionMac: "Mac の設定を開く",
    permissionWindows: "Windows の設定を開く",
    login: "ログイン",
  },
  emptyTitle: ph`フォルダは|まだ|ありません`,
  noSyncTitle: ph`同期する|フォルダは|まだ|ありません`,
  emptyBody: ph`追加すると、|状態が|ここに|表示されます。`,
  syncing_heading: "同期する",
  linked_heading: "つなぐ",
  toDrive: (drive) => `Drive の ${drive} へ`,
  state: {
    latest: () => "最新",
    syncing: (folder) => `${folder?.done} / ${folder?.total}`,
    paused: () => "一時停止",
    conflict: (folder) => `${folder?.count} 個を確認`,
    stopped: () => "停止中",
    held: () => "保留",
    waiting: () => "接続待ち",
  },
  conflictHeading: "両方で変わったファイル",
  pcVersion: "PC の版",
  driveVersion: "Drive の版",
  by: (at, who) => `${at}、${who}`,
  choices: {
    both: {
      title: "両方残す",
      note: (copy) => ph`PC のファイルの名前を|「${copy}」に|変えて、|Drive に|加えます。`,
    },
    pc: { title: "PC の版だけ残す", note: () => ph`Drive の今の版は、|版の履歴に|残ります。` },
    drive: { title: "Drive の版だけ残す", note: () => ph`PC の版は、|ごみ箱に|移します。` },
  },
  apply: "選んだ内容で進める",
};
