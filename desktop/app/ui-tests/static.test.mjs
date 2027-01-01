// 依存の要らない検査: `node --test desktop/app/ui-tests/static.test.mjs`（Node 22.12 以降）。
// 画面が CSP の下で動く書き方か、作り物のデータが状態をそろえているか、などを文字の側で確かめる。
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { COMMANDS } from "../ui/screens/commands.js";
import * as copy from "../ui/screens/copy.js";
import { sentences } from "../ui/screens/dom.js";
import { FIXTURES } from "../ui/screens/fixtures.js";
import { bytes, path, time } from "../ui/screens/format.js";

const ui = fileURLToPath(new URL("../ui/", import.meta.url));
const screens = join(ui, "screens");
const files = readdirSync(screens, { recursive: true }).filter((file) => /\.(js|css|html)$/.test(file));
const read = (file) => readFileSync(join(screens, file), "utf8");
const strip = (source) => source.replace(/\/\*[\s\S]*?\*\/|^\s*\/\/.*$/gm, "");

test("HTML に、CSP が止める書き方が無い", () => {
  for (const file of files.filter((file) => file.endsWith(".html"))) {
    const html = read(file);
    assert.doesNotMatch(html, /<style|\sstyle=|\son[a-z]+=/i, file);
    for (const [tag] of html.matchAll(/<script[^>]*>/g)) assert.match(tag, /\ssrc="[^"]+"/, file);
    assert.doesNotMatch(html, /(src|href)="(https?:)?\/\//, file);
  }
});

test("画面のコードは、通信せず、アプリの機能を直接呼ばず、文字列を HTML にしない", () => {
  const banned = /\b(fetch|XMLHttpRequest|WebSocket|EventSource|sendBeacon|eval|__TAURI\w*)\b|innerHTML|outerHTML|insertAdjacentHTML|setAttribute\(\s*["']style/;
  for (const file of files.filter((file) => file.endsWith(".js") && file !== "fixtures.js")) {
    assert.doesNotMatch(strip(read(file)), banned, file);
  }
  for (const file of files.filter((file) => file.endsWith(".css"))) {
    assert.doesNotMatch(read(file), /@import|url\(/, file);
  }
});

test("配る画面からは、開発用の画面へ行けない", () => {
  for (const file of ["index.html", "main.js"]) {
    assert.doesNotMatch(readFileSync(join(ui, file), "utf8"), /screens\//, file);
  }
});

test("状態の ID は重ならず、要る状態がそろっている", () => {
  const ids = FIXTURES.map((fixture) => fixture.id);
  assert.equal(new Set(ids).size, ids.length);
  const statuses = new Set(FIXTURES.flatMap(({ data }) => (data.screen === "sync" && data.status ? [data.status.kind] : [])));
  for (const kind of ["latest", "syncing", "paused", "conflict", "offline", "permission"]) assert.ok(statuses.has(kind), kind);
  for (const screen of Object.keys(COMMANDS)) {
    assert.ok(FIXTURES.some(({ data }) => data.screen === screen), screen);
  }
});

test("作り物のアドレスは、例のためのドメインだけ", () => {
  for (const [, host] of JSON.stringify(FIXTURES).matchAll(/https?:\/\/([^/"\\ ]+)/g)) {
    assert.match(host, /(^|\.)example(\.(com|org|co\.jp))(:\d+)?$/);
  }
});

test("最初に選ばれているのは、動かさないほうと、両方残すほう", () => {
  for (const { data } of FIXTURES) {
    if (data.screen === "folder" && data.step === "choose") {
      assert.equal(data.available[0], "keep");
      assert.equal(data.selected, "keep");
    }
    if (data.screen === "sync") for (const conflict of data.conflicts) assert.equal(conflict.choices[0], "both");
  }
});

test("大きさと場所の書き方", () => {
  assert.equal(bytes(1_200_000_000), "1.2\u00a0GB");
  assert.equal(bytes(880_000_000), "880\u00a0MB");
  assert.equal(bytes(512), "512\u00a0バイト");
  assert.equal(path(["ドキュメント", "会議資料"]), "ドキュメント › 会議資料");
});

test("画面の文は、和文と英数字の間を空ける（切れ目を書いた所で抜けやすい）", () => {
  const texts = [];
  const collect = (value) => {
    if (typeof value === "function") collect(value("9", "9", "9"));
    else if (typeof value === "string") texts.push(value);
    else if (value?.parts) texts.push(String(value));
    else if (value && typeof value === "object") Object.values(value).forEach(collect);
  };
  collect({ ...copy });
  assert.ok(texts.length > 100, String(texts.length));
  const joined = /[ぁ-んァ-ヶ一-龠ー々][A-Za-z0-9]|[A-Za-z0-9][ぁ-んァ-ヶ一-龠ー々]/;
  assert.deepEqual(
    texts.filter((text) => joined.test(text)),
    [],
  );
});

test("今日でない時刻は、日付も出す", () => {
  const now = new Date("2027-01-12T10:30:00");
  assert.equal(time("2027-01-12T09:41:00", now), "9:41");
  assert.equal(time("2027-01-11T09:41:00", now), "1月11日 9:41");
});

test("アプリから届く文は、句読点と丸括弧で切れ目を作り、文字は変えない", () => {
  const text = "確かめられませんでした（エラー 503）。少し待って、もう一度。";
  const { parts } = sentences(text);
  assert.deepEqual(
    parts.filter((part) => part !== null),
    ["確かめられませんでした", "（エラー 503）。", "少し待って、", "もう一度。"],
  );
  assert.equal(String(sentences(text)), text);
  assert.equal(String(sentences("")), "");
});
