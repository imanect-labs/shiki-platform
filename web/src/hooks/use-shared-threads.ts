"use client";

import * as React from "react";

import { listSharedThreads, subscribeThreadsChanged, type SharedThread } from "@/lib/chat-api";

export type SharedThreadList = {
  threads: SharedThread[];
  /// 1 件も出せるものが無いまま、先頭を取得している（スケルトン用）。
  loading: boolean;
  loadingMore: boolean;
  /// 直前の取得に失敗した（先頭か続きか）。それまでに読んだ分は `threads` に残る。
  error: boolean;
  hasMore: boolean;
  /// 直前の取得で 1 件も見つからなかった（続きは押して探す・背後で読み続けない）。
  stalled: boolean;
  /// 続きを読む。失敗した後は、失敗したところからもう一度読む。
  loadMore: () => void;
};

/// `(updatedAt, id)` の降順で a が b より後ろ（古い）か。
function isOlder(a: SharedThread, b: SharedThread): boolean {
  if (a.updatedAt !== b.updatedAt) return a.updatedAt < b.updatedAt;
  return a.id < b.id;
}

/// 自分に共有された会話の一覧（履歴の種類「共有」・#649）。
///
/// PC のサイドバーは画面を移っても残るので、会話の更新の通知（自分が投稿した等）と、タブが表に戻ったとき（ほかの人の
/// 共有の付け外し）に先頭だけを取り直して差し替える。取り直しの間も表示中の一覧は消さず、失敗してもそのまま残す。
export function useSharedThreads(): SharedThreadList {
  const [threads, setThreads] = React.useState<SharedThread[]>([]);
  const [cursor, setCursor] = React.useState<string | null>(null);
  const [state, setState] = React.useState<"loading" | "idle" | "more" | "error">("loading");
  const [stalled, setStalled] = React.useState(false);
  const threadsRef = React.useRef(threads);
  threadsRef.current = threads;
  // 同時に飛ばすのは 1 本だけ。取得中に頼まれた取り直しは、終わってから 1 度だけ行う。
  const busy = React.useRef(false);
  const again = React.useRef(false);
  const loaded = React.useRef(false);
  const abort = React.useRef<AbortController | null>(null);

  /// 先頭（`from` が null）か続きを 1 回分読む。
  const load = React.useCallback((from: string | null) => {
    if (busy.current) {
      if (from === null) again.current = true;
      return;
    }
    const signal = abort.current?.signal;
    if (!signal || signal.aborted) return;
    busy.current = true;
    const refresh = from === null && loaded.current;
    if (!refresh) setState(from === null ? "loading" : "more");
    listSharedThreads(from ?? undefined, signal)
      .then(({ items, next_cursor: next }) => {
        if (signal.aborted) return;
        if (from !== null) {
          const ids = new Set(threadsRef.current.map((t) => t.id));
          setThreads([...threadsRef.current, ...items.filter((t) => !ids.has(t.id))]);
          setCursor(next);
          setStalled(next !== null && items.length === 0);
          setState("idle");
          return;
        }
        loaded.current = true;
        // 読み込み済みの続き（先頭の分より古い行）は、手元の続きの位置ごと残す。
        const ids = new Set(items.map((t) => t.id));
        const edge = items[items.length - 1];
        const tail =
          next && edge ? threadsRef.current.filter((t) => !ids.has(t.id) && isOlder(t, edge)) : [];
        setThreads([...items, ...tail]);
        if (tail.length === 0) {
          setCursor(next);
          setStalled(next !== null && items.length === 0);
          setState("idle");
        }
      })
      .catch(() => {
        if (!signal.aborted && !refresh) setState("error");
      })
      .finally(() => {
        if (signal.aborted) return;
        busy.current = false;
        if (again.current) {
          again.current = false;
          load(null);
        }
      });
  }, []);

  React.useEffect(() => {
    const controller = new AbortController();
    abort.current = controller;
    busy.current = false;
    again.current = false;
    loaded.current = false;
    load(null);
    const unsubscribe = subscribeThreadsChanged(() => load(null));
    const onVisible = () => {
      if (document.visibilityState === "visible") load(null);
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      controller.abort();
      unsubscribe();
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [load]);

  const loadMore = React.useCallback(() => load(cursor), [load, cursor]);

  return {
    threads,
    loading: state === "loading",
    loadingMore: state === "more",
    error: state === "error",
    hasMore: cursor !== null,
    stalled,
    loadMore,
  };
}
