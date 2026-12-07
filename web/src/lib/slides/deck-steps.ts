/// デッキの操作を行い、その「元に戻す／やり直す」（[`DeckStep`]）を返す。
///
/// 戻すときの中身は戻す瞬間の文書から取る（足したスライドに書き足した文字も、やり直しで戻る）。
/// どれも id で対象を探すので、共同編集でほかの人が並べ替えていても対象を取り違えない。対象が
/// 無くなっていれば `false` を返し、その操作は履歴から捨てる（消された内容を古い控えで戻さない）。
/// 選び直すのはスライドが現れる・消える操作だけ（並べ替え・非表示・背景で選択を動かすと、
/// 開いているスライドの編集の履歴が空になる）。

import * as Y from "yjs";

import type { SlideData } from "@/lib/slides-api";
import {
  addSlide,
  duplicateSlide,
  insertSlides,
  LOCAL_ORIGIN,
  moveSlideTo,
  readSlideById,
  removeSlide,
  restoreSlide,
  setDeckFooter,
  setDeckPageNumbers,
  setDeckTheme,
  setSlideBackground,
  setSlideHidden,
  type SlideJsonItem,
} from "@/lib/slides-doc";
import type { DeckStep } from "@/lib/slides/history";

function indexOf(doc: Y.Doc, id: string): number {
  return doc
    .getArray("slides")
    .toArray()
    .findIndex((e) => e instanceof Y.Map && e.get("id") === id);
}

/// 足したスライド（`ids`）を戻す・やり直す。戻したら `back`（足す前に選んでいたスライド）を選ぶ。
function insertedStep(doc: Y.Doc, ids: string[], back: string | null): DeckStep {
  let removed: { index: number; slide: SlideData }[] = [];
  return {
    undo: () => {
      removed = [];
      let neighbor: string | null = null;
      for (const id of ids) {
        const r = removeSlide(doc, id);
        if (r) {
          removed.push({ index: r.index, slide: r.slide });
          neighbor = r.neighbor;
        }
      }
      if (removed.length === 0) return false;
      return back && indexOf(doc, back) >= 0 ? back : neighbor;
    },
    redo: () => {
      // 消した順の逆に戻す（先に消したものほど前にあった）。同じ id が既にあれば戻さない。
      const back = [...removed].reverse().filter(({ slide }) => indexOf(doc, slide.id) < 0);
      if (back.length === 0) return false;
      for (const { index, slide } of back) restoreSlide(doc, index, slide);
      return back[back.length - 1]?.slide.id ?? null;
    },
  };
}

export function addSlideStep(
  doc: Y.Doc,
  afterId: string | null,
  html: string | undefined,
  back: string | null,
): { id: string; step: DeckStep } {
  const id = addSlide(doc, afterId, html);
  return { id, step: insertedStep(doc, [id], back) };
}

export function duplicateSlideStep(doc: Y.Doc, id: string): { id: string; step: DeckStep } | null {
  const next = duplicateSlide(doc, id);
  return next ? { id: next, step: insertedStep(doc, [next], id) } : null;
}

export function insertSlidesStep(
  doc: Y.Doc,
  afterId: string | null,
  items: SlideJsonItem[],
  back: string | null,
): { ids: string[]; step: DeckStep | null } {
  const ids = insertSlides(doc, afterId, items);
  return { ids, step: ids.length > 0 ? insertedStep(doc, ids, back) : null };
}

/// スライドを消す。`index` は消した位置（通知の文言に使う）。
export function removeSlideStep(
  doc: Y.Doc,
  id: string,
): { index: number; neighbor: string | null; step: DeckStep } | null {
  const removed = removeSlide(doc, id);
  if (!removed) return null;
  let last = removed;
  return {
    index: removed.index,
    neighbor: removed.neighbor,
    step: {
      undo: () => {
        if (indexOf(doc, id) >= 0) return false;
        restoreSlide(doc, last.index, last.slide);
        return last.slide.id;
      },
      redo: () => {
        const again = removeSlide(doc, id);
        if (!again) return false;
        last = again;
        return again.neighbor;
      },
    },
  };
}

export function moveSlideStep(doc: Y.Doc, id: string, to: number): DeckStep | null {
  const from = indexOf(doc, id);
  moveSlideTo(doc, id, to);
  const at = indexOf(doc, id);
  if (from < 0 || at === from) return null;
  return {
    undo: () => {
      if (indexOf(doc, id) < 0) return false;
      moveSlideTo(doc, id, from);
    },
    redo: () => {
      if (indexOf(doc, id) < 0) return false;
      moveSlideTo(doc, id, at);
    },
  };
}

export function setSlideHiddenStep(doc: Y.Doc, id: string, hidden: boolean): DeckStep | null {
  const before = readSlideById(doc, id);
  if (!before || before.hidden === hidden) return null;
  setSlideHidden(doc, id, hidden);
  return {
    undo: () => {
      if (indexOf(doc, id) < 0) return false;
      setSlideHidden(doc, id, !hidden);
    },
    redo: () => {
      if (indexOf(doc, id) < 0) return false;
      setSlideHidden(doc, id, hidden);
    },
  };
}

function bgColor(slide: SlideData | null): string | null {
  const color = slide?.bg?.color;
  return typeof color === "string" && color ? color : null;
}

export function setSlideBackgroundStep(doc: Y.Doc, id: string, color: string | null): DeckStep | null {
  const slide = readSlideById(doc, id);
  const before = bgColor(slide);
  if (!slide || before === color) return null;
  setSlideBackground(doc, id, color);
  return {
    undo: () => {
      if (indexOf(doc, id) < 0) return false;
      setSlideBackground(doc, id, before);
    },
    redo: () => {
      if (indexOf(doc, id) < 0) return false;
      setSlideBackground(doc, id, color);
    },
    merge: `bg:${id}`,
  };
}

/// メタの値を戻す（無かった値は消す）。
function restoreMeta(doc: Y.Doc, key: string, value: unknown) {
  doc.transact(() => {
    const meta = doc.getMap("meta");
    if (value === undefined) meta.delete(key);
    else meta.set(key, value);
  }, LOCAL_ORIGIN);
}

/// メタを変える操作。`apply` の前後の値を覚え、戻すときは前の値をそのまま置く。
function metaStep(doc: Y.Doc, key: string, apply: () => void): DeckStep | null {
  const meta = doc.getMap("meta");
  const before = meta.get(key);
  apply();
  const after = meta.get(key);
  if (before === after) return null;
  return {
    undo: () => {
      restoreMeta(doc, key, before);
    },
    redo: () => {
      restoreMeta(doc, key, after);
    },
    merge: `meta:${key}`,
  };
}

export const setDeckThemeStep = (doc: Y.Doc, themeId: string) =>
  metaStep(doc, "theme_id", () => setDeckTheme(doc, themeId));
export const setDeckFooterStep = (doc: Y.Doc, footer: string) =>
  metaStep(doc, "footer", () => setDeckFooter(doc, footer));
export const setDeckPageNumbersStep = (doc: Y.Doc, on: boolean) =>
  metaStep(doc, "page_numbers", () => setDeckPageNumbers(doc, on));
