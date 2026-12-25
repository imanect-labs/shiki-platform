/// スライド Yjs ドキュメントへの書き込みヘルパ（Task 11.2）。
///
/// Yjs 構造はサーバ（crates/collab/src/slide/yjs_doc.rs）と対。ここが**人間編集の
/// 唯一の書き込み口**（エディタ砂箱は HTML を返すだけで Yjs に触れない）。
/// トランザクション origin `LOCAL_ORIGIN` でエコー抑制する（自分の書き込みで
/// エディタを再ロードしない）。

import * as Y from "yjs";

import type { SlideData } from "@/lib/slides-api";
import { FOOTER_MAX_CHARS } from "@/lib/slides/design";
import { DEFAULT_LAYOUT_ID, layoutHtml } from "@/lib/slides/layouts";

/// 人間のローカル編集トランザクションの origin タグ。
export const LOCAL_ORIGIN = "grapes-local";

function slidesArray(doc: Y.Doc): Y.Array<unknown> {
  return doc.getArray("slides");
}

function findSlide(doc: Y.Doc, id: string): Y.Map<unknown> | null {
  for (const entry of slidesArray(doc)) {
    if (entry instanceof Y.Map && entry.get("id") === id) return entry;
  }
  return null;
}

/// Y.Text を目標文字列へ**単一スプライスの差分**で更新する（全置換で CRDT の
/// マージ粒度を壊さない・共通接頭辞/接尾辞方式）。
function spliceText(text: Y.Text, next: string) {
  const prev = text.toString();
  if (prev === next) return;
  let start = 0;
  const minLen = Math.min(prev.length, next.length);
  while (start < minLen && prev[start] === next[start]) start += 1;
  let endPrev = prev.length;
  let endNext = next.length;
  while (endPrev > start && endNext > start && prev[endPrev - 1] === next[endNext - 1]) {
    endPrev -= 1;
    endNext -= 1;
  }
  if (endPrev > start) text.delete(start, endPrev - start);
  if (endNext > start) text.insert(start, next.slice(start, endNext));
}

/// スライド本文 HTML を更新する（エディタ砂箱からの `slide:changed` の着地点）。
export function updateSlideHtml(doc: Y.Doc, id: string, html: string) {
  doc.transact(() => {
    const slide = findSlide(doc, id);
    if (!slide) return;
    const text = slide.get("html");
    if (text instanceof Y.Text) {
      spliceText(text, html);
    } else {
      const fresh = new Y.Text();
      fresh.insert(0, html);
      slide.set("html", fresh);
    }
  }, LOCAL_ORIGIN);
}

/// スピーカーノートを更新する。
export function updateSlideNotes(doc: Y.Doc, id: string, notes: string) {
  doc.transact(() => {
    const slide = findSlide(doc, id);
    if (!slide) return;
    const text = slide.get("notes");
    if (text instanceof Y.Text) {
      spliceText(text, notes);
    } else {
      const fresh = new Y.Text();
      fresh.insert(0, notes);
      slide.set("notes", fresh);
    }
  }, LOCAL_ORIGIN);
}

/// 新しいスライドを挿入して id を返す（afterId 省略時は末尾・html 省略時は既定レイアウト）。
export function addSlide(doc: Y.Doc, afterId?: string | null, html?: string): string {
  const id = crypto.randomUUID();
  doc.transact(() => {
    const arr = slidesArray(doc);
    let index = arr.length;
    if (afterId) {
      const at = indexOfSlide(arr, afterId);
      if (at >= 0) index = at + 1;
    }
    const slide = new Y.Map<unknown>();
    slide.set("id", id);
    const text = new Y.Text();
    text.insert(0, html ?? layoutHtml(DEFAULT_LAYOUT_ID));
    slide.set("html", text);
    slide.set("notes", new Y.Text());
    arr.insert(index, [slide]);
  }, LOCAL_ORIGIN);
  return id;
}

function indexOfSlide(arr: Y.Array<unknown>, id: string): number {
  return arr.toArray().findIndex((e) => e instanceof Y.Map && e.get("id") === id);
}

/// Y.Map のスライドを（新しい id で、または同じ id で）複製する。共有型は再挿入できないため
/// 中身を写した新しい Map を作る。
function cloneSlideMap(entry: Y.Map<unknown>, id?: string): Y.Map<unknown> {
  const clone = new Y.Map<unknown>();
  for (const [key, value] of entry.entries()) {
    if (value instanceof Y.Text) {
      const t = new Y.Text();
      t.insert(0, value.toString());
      clone.set(key, t);
    } else {
      clone.set(key, value);
    }
  }
  if (id) clone.set("id", id);
  return clone;
}

/// スライドを複製して直後に入れ、新しい id を返す（無ければ null）。
export function duplicateSlide(doc: Y.Doc, id: string): string | null {
  const newId = crypto.randomUUID();
  let ok = false;
  doc.transact(() => {
    const arr = slidesArray(doc);
    const at = indexOfSlide(arr, id);
    const entry = arr.get(at);
    if (at < 0 || !(entry instanceof Y.Map)) return;
    arr.insert(at + 1, [cloneSlideMap(entry, newId)]);
    ok = true;
  }, LOCAL_ORIGIN);
  return ok ? newId : null;
}

/// Y.Map のスライド 1 枚を素の JS へ読む（クライアント実装差に寛容・壊れた要素は落とす）。
export function readSlide(entry: unknown): SlideData | null {
  if (!(entry instanceof Y.Map)) return null;
  const id = entry.get("id");
  if (typeof id !== "string" || id.length === 0) return null;
  const html = entry.get("html");
  const notes = entry.get("notes");
  const bgRaw = entry.get("bg");
  let bg: Record<string, unknown> | null = null;
  if (typeof bgRaw === "string" && bgRaw.length > 0) {
    try {
      const parsed: unknown = JSON.parse(bgRaw);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        bg = parsed as Record<string, unknown>;
      }
    } catch {
      bg = null;
    }
  }
  return {
    id,
    html: html instanceof Y.Text ? html.toString() : typeof html === "string" ? html : "",
    notes: notes instanceof Y.Text ? notes.toString() : typeof notes === "string" ? notes : "",
    bg,
    hidden: entry.get("hidden") === true,
  };
}

/// id のスライドを、いまの文書から素の JS で読む（無ければ null）。
export function readSlideById(doc: Y.Doc, id: string): SlideData | null {
  return readSlide(findSlide(doc, id));
}

/// スライド列を `afterId` の後ろ（無ければ末尾）へ新しい id で入れ、入れた id を順に返す
/// （一覧の貼り付け）。HTML は解釈せず文字列のまま入れる（描画・保存の側でサニタイズする・PIT-40）。
export function insertSlides(doc: Y.Doc, afterId: string | null, items: SlideJsonItem[]): string[] {
  const ids: string[] = [];
  doc.transact(() => {
    const arr = slidesArray(doc);
    const at = afterId ? indexOfSlide(arr, afterId) : -1;
    const entries = items.map((s) => {
      const id = crypto.randomUUID();
      ids.push(id);
      const slide = new Y.Map<unknown>();
      slide.set("id", id);
      const html = new Y.Text();
      html.insert(0, typeof s.html === "string" ? s.html : "");
      slide.set("html", html);
      const notes = new Y.Text();
      notes.insert(0, typeof s.notes === "string" ? s.notes : "");
      slide.set("notes", notes);
      if (s.bg && typeof s.bg === "object") slide.set("bg", JSON.stringify(s.bg));
      if (s.hidden === true) slide.set("hidden", true);
      return slide;
    });
    if (entries.length > 0) arr.insert(at >= 0 ? at + 1 : arr.length, entries);
  }, LOCAL_ORIGIN);
  return ids;
}

/// スライドを削除する。消した位置・消す直前の中身（元に戻す用の控え）・隣（次、無ければ前）の id を返す。
/// 位置と控えは消す瞬間の文書から取る（画面の一覧は続けて消すと古くなる）。無ければ null。
export function removeSlide(
  doc: Y.Doc,
  id: string,
): { index: number; slide: SlideData; neighbor: string | null } | null {
  let removed: { index: number; slide: SlideData; neighbor: string | null } | null = null;
  doc.transact(() => {
    const arr = slidesArray(doc);
    const at = indexOfSlide(arr, id);
    const slide = at >= 0 ? readSlide(arr.get(at)) : null;
    if (!slide) return;
    const idAt = (i: number) => {
      const entry = i >= 0 && i < arr.length ? arr.get(i) : null;
      const value = entry instanceof Y.Map ? entry.get("id") : null;
      return typeof value === "string" ? value : null;
    };
    const neighbor = idAt(at + 1) ?? idAt(at - 1);
    arr.delete(at, 1);
    removed = { index: at, slide, neighbor };
  }, LOCAL_ORIGIN);
  return removed;
}

/// 削除したスライドを元の位置へ戻す（削除の「元に戻す」）。同じ id が既にあれば何もしない。
export function restoreSlide(
  doc: Y.Doc,
  index: number,
  slide: { id: string; html: string; notes: string; bg: Record<string, unknown> | null; hidden?: boolean },
) {
  doc.transact(() => {
    const arr = slidesArray(doc);
    if (indexOfSlide(arr, slide.id) >= 0) return;
    const map = new Y.Map<unknown>();
    map.set("id", slide.id);
    const html = new Y.Text();
    html.insert(0, slide.html);
    map.set("html", html);
    const notes = new Y.Text();
    notes.insert(0, slide.notes);
    map.set("notes", notes);
    if (slide.bg) map.set("bg", JSON.stringify(slide.bg));
    if (slide.hidden) map.set("hidden", true);
    arr.insert(Math.min(Math.max(index, 0), arr.length), [map]);
  }, LOCAL_ORIGIN);
}

/// スライドを前後へ移動する（delta = -1 | +1）。
export function moveSlide(doc: Y.Doc, id: string, delta: -1 | 1) {
  const at = indexOfSlide(slidesArray(doc), id);
  if (at >= 0) moveSlideTo(doc, id, at + delta);
}

/// スライドを指定位置（移動後の index）へ移す（ドラッグでの並べ替え）。
///
/// Y.Array に move は無いため delete→insert で実現する。並行編集と重なると
/// 稀に複製が起き得るが、収束はする（PIT-41 の契約範囲・並べ替えは低頻度操作）。
export function moveSlideTo(doc: Y.Doc, id: string, toIndex: number) {
  doc.transact(() => {
    const arr = slidesArray(doc);
    const at = indexOfSlide(arr, id);
    const to = Math.min(Math.max(toIndex, 0), arr.length - 1);
    if (at < 0 || to === at) return;
    const entry = arr.get(at);
    if (!(entry instanceof Y.Map)) return;
    const clone = cloneSlideMap(entry);
    arr.delete(at, 1);
    arr.insert(to, [clone]);
  }, LOCAL_ORIGIN);
}

/// スライドを発表で飛ばす（非表示にする）か戻す。false はキーごと消す（サーバの正規形と同じ）。
export function setSlideHidden(doc: Y.Doc, id: string, hidden: boolean) {
  doc.transact(() => {
    const slide = findSlide(doc, id);
    if (!slide) return;
    if (hidden) slide.set("hidden", true);
    else slide.delete("hidden");
  }, LOCAL_ORIGIN);
}

/// スライドの背景色を設定する（null で解除してテーマの背景に戻す）。
export function setSlideBackground(doc: Y.Doc, id: string, color: string | null) {
  doc.transact(() => {
    const slide = findSlide(doc, id);
    if (!slide) return;
    if (color) slide.set("bg", JSON.stringify({ color }));
    else slide.delete("bg");
  }, LOCAL_ORIGIN);
}

/// デッキのテーマ（`meta.theme_id`）を設定する。
export function setDeckTheme(doc: Y.Doc, themeId: string) {
  doc.transact(() => {
    doc.getMap("meta").set("theme_id", themeId);
  }, LOCAL_ORIGIN);
}

/// デッキのフッター（全スライド共通・空なら消す）。
export function setDeckFooter(doc: Y.Doc, footer: string) {
  doc.transact(() => {
    const meta = doc.getMap("meta");
    const v = footer.slice(0, FOOTER_MAX_CHARS);
    if (v.trim()) meta.set("footer", v);
    else meta.delete("footer");
  }, LOCAL_ORIGIN);
}

/// ページ番号の表示（既定は出す・消すときだけ "off" を持つ）。
export function setDeckPageNumbers(doc: Y.Doc, on: boolean) {
  doc.transact(() => {
    const meta = doc.getMap("meta");
    if (on) meta.delete("page_numbers");
    else meta.set("page_numbers", "off");
  }, LOCAL_ORIGIN);
}

/// メタ Map の文字列値をすべて読む（下書き保存で content.meta へ戻す）。
export function readMetaStrings(doc: Y.Doc): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [key, value] of doc.getMap("meta").entries()) {
    if (typeof value === "string") out[key] = value;
  }
  return out;
}

/// 文字列のメタ値をメタ Map へ流し込む（下書きの seed。配列等は content.meta 側で保持する）。
export function seedMetaStrings(doc: Y.Doc, meta: Record<string, unknown>) {
  doc.transact(() => {
    const map = doc.getMap("meta");
    for (const [key, value] of Object.entries(meta)) {
      if (typeof value === "string") map.set(key, value);
    }
  }, LOCAL_ORIGIN);
}

/// 現在のスライド本文 HTML を読む（エディタ再ロード用）。
export function readSlideHtml(doc: Y.Doc, id: string): string | null {
  const slide = findSlide(doc, id);
  if (!slide) return null;
  const html = slide.get("html");
  return html instanceof Y.Text ? html.toString() : typeof html === "string" ? html : "";
}

// ── 下書きスライド（ローカル Y.Doc・Task 11.3）────────────────────────────
//
// 下書き画面はサーバ collab に繋がず、正規化スライド JSON（save_slide の content）を
// ローカル Y.Doc へ流し込んで SlideWorkspace を動かす。保存時は Y.Doc から読み戻して
// POST /slides の content にする（サニタイズ・正規化はサーバ側が最終防壁・PIT-40）。

/// 正規化スライド JSON の 1 枚（ワイヤ形式・サーバ collab::slide::Slide と対）。
export type SlideJsonItem = {
  id?: string;
  html?: string;
  notes?: string;
  bg?: Record<string, unknown> | null;
  /// true だけを真とする（型違いは false として読む・サーバと同じ）。
  hidden?: unknown;
};

/// slides 配列の 1 要素として妥当か（オブジェクトかつ既知フィールドが正しい型）。
function isSlideJsonItem(value: unknown): value is SlideJsonItem {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  const item = value as Record<string, unknown>;
  return (
    (item.id === undefined || typeof item.id === "string") &&
    (item.html === undefined || typeof item.html === "string") &&
    (item.notes === undefined || typeof item.notes === "string") &&
    (item.bg === undefined ||
      item.bg === null ||
      (typeof item.bg === "object" && !Array.isArray(item.bg)))
  );
}

/// 正規化スライド JSON 文字列をパースする（fail-closed・version 1 以外や不正要素を含む文書は null）。
export function parseSlideDocJson(
  json: string,
): { meta: Record<string, unknown>; slides: SlideJsonItem[] } | null {
  try {
    const parsed: unknown = JSON.parse(json);
    if (!parsed || typeof parsed !== "object") return null;
    const o = parsed as { version?: unknown; meta?: unknown; slides?: unknown };
    if (o.version !== 1) return null;
    const meta =
      o.meta && typeof o.meta === "object" && !Array.isArray(o.meta)
        ? (o.meta as Record<string, unknown>)
        : {};
    if (!Array.isArray(o.slides)) return null;
    // 要素単位でも検証する（`slides: [null]` 等で描画側がクラッシュしない・fail-closed）。
    if (!o.slides.every(isSlideJsonItem)) return null;
    return { meta, slides: o.slides };
  } catch {
    return null;
  }
}

/// スライド列をローカル Y.Doc へ**全置換**で流し込む（下書きの seed / AI 流し込みの再シード）。
export function seedSlides(doc: Y.Doc, slides: SlideJsonItem[]) {
  doc.transact(() => {
    const arr = slidesArray(doc);
    if (arr.length > 0) arr.delete(0, arr.length);
    const entries = slides.map((s) => {
      const slide = new Y.Map<unknown>();
      slide.set("id", typeof s.id === "string" && s.id ? s.id : crypto.randomUUID());
      const html = new Y.Text();
      html.insert(0, typeof s.html === "string" ? s.html : "");
      slide.set("html", html);
      const notes = new Y.Text();
      notes.insert(0, typeof s.notes === "string" ? s.notes : "");
      slide.set("notes", notes);
      if (s.bg && typeof s.bg === "object") slide.set("bg", JSON.stringify(s.bg));
      if (s.hidden === true) slide.set("hidden", true);
      return slide;
    });
    if (entries.length > 0) arr.insert(0, entries);
  }, LOCAL_ORIGIN);
}

/// ローカル Y.Doc のスライド列を正規化 JSON のワイヤ形式へ読み戻す（下書き保存用）。
export function readSlidesJson(doc: Y.Doc): SlideJsonItem[] {
  const out: SlideJsonItem[] = [];
  for (const entry of slidesArray(doc)) {
    if (!(entry instanceof Y.Map)) continue;
    const id = entry.get("id");
    if (typeof id !== "string" || id.length === 0) continue;
    const html = entry.get("html");
    const notes = entry.get("notes");
    const bgRaw = entry.get("bg");
    let bg: Record<string, unknown> | undefined;
    if (typeof bgRaw === "string" && bgRaw.length > 0) {
      try {
        const parsed: unknown = JSON.parse(bgRaw);
        if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
          bg = parsed as Record<string, unknown>;
        }
      } catch {
        // 壊れた bg は落とす（描画側も未知キーは無視する）。
      }
    }
    out.push({
      id,
      html: html instanceof Y.Text ? html.toString() : typeof html === "string" ? html : "",
      notes: notes instanceof Y.Text ? notes.toString() : typeof notes === "string" ? notes : "",
      ...(bg ? { bg } : {}),
      ...(entry.get("hidden") === true ? { hidden: true } : {}),
    });
  }
  return out;
}
