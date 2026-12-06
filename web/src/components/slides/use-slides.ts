"use client";

/// Yjs ドキュメント（Array "slides"）をリアクティブに読むフック（Task 11.1）。
///
/// Yjs 側の構造はサーバ（crates/collab/src/slide/yjs_doc.rs）と対:
/// Array "slides" の要素 = Map { id: string, html: Y.Text, notes: Y.Text, bg: JSON 文字列, hidden?: true }。

import * as React from "react";
import * as Y from "yjs";

import type { SlideData } from "@/lib/slides-api";
import { deckChrome, resolveTheme, type SlideChrome, type SlideTheme } from "@/lib/slides/design";

/// Y.Map のスライド 1 枚を素の JS へ読む（クライアント実装差に寛容・壊れた要素は落とす）。
function readSlide(entry: unknown): SlideData | null {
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

/// スライド列を購読する（deep 変更＝Y.Text の文字編集も再描画に反映）。
export function useSlides(doc: Y.Doc): SlideData[] {
  const array = React.useMemo(() => doc.getArray("slides"), [doc]);
  const subscribe = React.useCallback(
    (onChange: () => void) => {
      array.observeDeep(onChange);
      return () => array.unobserveDeep(onChange);
    },
    [array],
  );
  // スナップショットはキャッシュし、変更通知のたびに読み直す（useSyncExternalStore 規約）。
  // 版は購読中の配列ごとに数えるので、ドキュメントが差し替わったら（下書きへの AI の流し込み）
  // 版が同じでも読み直す（前のドキュメントの枚数のまま表示が止まっていた）。
  const cache = React.useRef<{ array: Y.Array<unknown> | null; version: number; slides: SlideData[] }>({
    array: null,
    version: -1,
    slides: [],
  });
  const versionRef = React.useRef(0);
  const subscribeWithBump = React.useCallback(
    (onChange: () => void) =>
      subscribe(() => {
        versionRef.current += 1;
        onChange();
      }),
    [subscribe],
  );
  const getSnapshot = React.useCallback(() => {
    if (cache.current.array !== array || cache.current.version !== versionRef.current) {
      cache.current = {
        array,
        version: versionRef.current,
        slides: array
          .toArray()
          .map(readSlide)
          .filter((s): s is SlideData => s !== null),
      };
    }
    return cache.current.slides;
  }, [array]);
  return React.useSyncExternalStore(subscribeWithBump, getSnapshot, getSnapshot);
}

/// デッキのテーマ（`meta.theme_id`）を購読する（未知・未指定は既定テーマ）。
export function useSlideTheme(doc: Y.Doc): SlideTheme {
  const meta = React.useMemo(() => doc.getMap("meta"), [doc]);
  const subscribe = React.useCallback(
    (onChange: () => void) => {
      meta.observe(onChange);
      return () => meta.unobserve(onChange);
    },
    [meta],
  );
  const getSnapshot = React.useCallback(() => resolveTheme(meta.get("theme_id")), [meta]);
  return React.useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

/// デッキの枠の設定（`meta.footer` / `meta.page_numbers`）を購読する。
export type DeckChrome = Omit<SlideChrome, "page">;

export function useDeckChrome(doc: Y.Doc): DeckChrome {
  const meta = React.useMemo(() => doc.getMap("meta"), [doc]);
  const cache = React.useRef<DeckChrome | null>(null);
  const subscribe = React.useCallback(
    (onChange: () => void) => {
      meta.observe(onChange);
      return () => meta.unobserve(onChange);
    },
    [meta],
  );
  const getSnapshot = React.useCallback(() => {
    const next = deckChrome({ footer: meta.get("footer"), page_numbers: meta.get("page_numbers") });
    const prev = cache.current;
    // 値が同じなら同じ参照を返す（useSyncExternalStore の再描画ループを避ける）。
    if (prev && prev.footer === next.footer && prev.pageNumbers === next.pageNumbers) return prev;
    cache.current = next;
    return next;
  }, [meta]);
  return React.useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

/// スライドの枚数（doc がまだ無い間は 0）。ヘッダの「プレゼン」「エクスポート」の可否に使う。
export function useSlideCount(doc: Y.Doc | null): number {
  const subscribe = React.useCallback(
    (onChange: () => void) => {
      if (!doc) return () => {};
      const array = doc.getArray("slides");
      array.observe(onChange);
      return () => array.unobserve(onChange);
    },
    [doc],
  );
  return React.useSyncExternalStore(
    subscribe,
    () => (doc ? doc.getArray("slides").length : 0),
    () => 0,
  );
}
