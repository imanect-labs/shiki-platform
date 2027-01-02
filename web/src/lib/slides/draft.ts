"use client";

/// 未保存の下書きスライドのクライアント側ストアと遷移 URL（Task 11.3）。
///
/// ノートの下書き確定型（issue #282）と同型: チャットの save_slide が slide_draft を返し、
/// 下書きスライド画面（`/slides/draft?thread=&name=`）で詰めてから「ドライブに保存」
/// （POST /slides）で実体化する。本文（`content`）は正規化スライド JSON 文字列。

import { createDraftStore, parseDraftPayload } from "@/lib/drafts/store";

export const slideDraftStore = createDraftStore("slide");

/// 下書きスライド画面への遷移 URL（(threadId, name) キー・カード/ストリームで共有）。
export const SLIDE_DRAFT_PATH = "/slides/draft";

export function slideDraftHref(threadId: string, name: string): string {
  const params = new URLSearchParams({ thread: threadId, name });
  return `${SLIDE_DRAFT_PATH}?${params.toString()}`;
}

export type SlideDraftPayload = {
  name: string;
  content: string;
  parentId?: string;
  /// 一部だけを直したときの、書き換え・追加・削除したスライドの id（無ければ全体の差し替え）。
  changed?: string[];
  /// AI が直しきれずに残った崩れ（「3 枚目: …」の形）。
  issues: string[];
};

const strings = (v: unknown): string[] | undefined =>
  Array.isArray(v) ? v.filter((s): s is string => typeof s === "string") : undefined;

/// slide_draft イベント/ブロックの payload を厳格に検証する（fail-closed）。
export function parseSlideDraft(raw: unknown): SlideDraftPayload | null {
  const draft = parseDraftPayload(raw, "content");
  if (!draft) return null;
  const o = raw as Record<string, unknown>;
  const changed = strings(o.changed);
  return { ...draft, ...(changed ? { changed } : {}), issues: strings(o.issues) ?? [] };
}

type Deck = { meta?: unknown; slides: { id?: unknown }[] };

function parseDeck(content: string): Deck | null {
  try {
    const deck = JSON.parse(content) as Deck;
    return deck && Array.isArray(deck.slides) ? deck : null;
  } catch {
    return null;
  }
}

/// AI が一部だけを直した下書き（`next`）を、手元の下書き（`local`）に重ねる。AI が触っていないスライドは手元の
/// もの（人が直した後の本文・並び・消したこと・足したもの）を残す。読めないときは AI の内容をそのまま使う。
export function mergeSlideEdit(local: string, next: string, changed: string[]): string {
  const mine = parseDeck(local);
  const theirs = parseDeck(next);
  if (!mine || !theirs) return next;
  const touched = new Set(changed);
  const theirIds = new Set(theirs.slides.map((s) => s.id));
  const mineById = new Map(mine.slides.map((s) => [s.id, s]));
  const theirsById = new Map(theirs.slides.map((s) => [s.id, s]));
  // 手元の並びを土台にし、AI が消したもの（touched で、AI の側に無い）を外し、書き換えたものを差し替える。
  const slides = mine.slides
    .filter((s) => !(touched.has(String(s.id)) && !theirIds.has(s.id)))
    .map((s) => (touched.has(String(s.id)) ? (theirsById.get(s.id) ?? s) : s));
  // 手元に無いものは、AI が足したもの（人が消した後に AI が書き換えたものを含む）だけを、AI の並びで前にある
  // スライドの後ろへ入れる。
  theirs.slides.forEach((s, i) => {
    if (!touched.has(String(s.id)) || mineById.has(s.id)) return;
    let at = 0;
    for (let k = i - 1; k >= 0; k--) {
      const found = slides.findIndex((m) => m.id === theirs.slides[k].id);
      if (found >= 0) {
        at = found + 1;
        break;
      }
    }
    slides.splice(at, 0, s);
  });
  return JSON.stringify({ ...theirs, meta: mine.meta ?? theirs.meta, slides });
}

/// AI の下書きをストアに入れる。一部だけを直したものは、手元の下書きに重ねる。
export function receiveSlideDraft(threadId: string, draft: SlideDraftPayload): void {
  const local = draft.changed ? slideDraftStore.get(threadId, draft.name) : null;
  const content = local && draft.changed ? mergeSlideEdit(local.content, draft.content, draft.changed) : draft.content;
  slideDraftStore.upsert(threadId, draft.name, content, "ai", draft.parentId);
}
