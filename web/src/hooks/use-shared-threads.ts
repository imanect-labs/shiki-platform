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

/// 取り直しで読む回数の上限（1 回でおよそ 30 件）。
const MAX_RESYNC_LOADS = 4;

/// 先頭から、手元にある `have` 件に届くまで読み直す。
///
/// 古い会話が新しく共有されたり、後ろの会話の共有が外れたりするので、先頭だけを差し替えて手元の続きを残すと、増えた
/// 会話が黙って欠け、外れた会話が残る。上限で止めたときは残りを捨て、そこからの続きの位置を返す（下まで
/// スクロールすると読み足す）。
async function resync(have: number, signal: AbortSignal) {
  const first = await listSharedThreads(undefined, signal);
  const items = [...first.items];
  let next = first.next_cursor;
  let found = items.length;
  for (let n = 1; n < MAX_RESYNC_LOADS && next && found > 0 && items.length < have; n += 1) {
    const more = await listSharedThreads(next, signal);
    found = more.items.length;
    items.push(...more.items);
    next = more.next_cursor;
  }
  // 読んでいる間に更新された会話が 2 度出ることがある。
  const unique = [...new Map(items.map((t) => [t.id, t])).values()];
  return { items: unique, next_cursor: next, stalled: next !== null && found === 0 };
}

/// 自分に共有された会話の一覧（履歴の種類「共有」・#649）。
///
/// PC のサイドバーは画面を移っても残るので、会話の更新の通知（自分が投稿した等）と、タブが表に戻ったとき（ほかの人の
/// 共有の付け外し）に、読み込み済みの範囲を先頭から取り直して差し替える。取り直しの間も表示中の一覧は消さず、失敗してもそのまま残す。
export function useSharedThreads(): SharedThreadList {
  const [threads, setThreads] = React.useState<SharedThread[]>([]);
  const [cursor, setCursor] = React.useState<string | null>(null);
  const [state, setState] = React.useState<"loading" | "idle" | "more" | "error">("loading");
  const [stalled, setStalled] = React.useState(false);
  const threadsRef = React.useRef(threads);
  threadsRef.current = threads;
  // 同時に飛ばすのは 1 本だけ。取得中に頼まれた取り直しと続きは、終わってから 1 度だけ行う。
  const busy = React.useRef<false | "first" | "more">(false);
  const again = React.useRef(false);
  const wantMore = React.useRef(false);
  const cursorRef = React.useRef<string | null>(null);
  const loaded = React.useRef(false);
  const abort = React.useRef<AbortController | null>(null);

  /// 先頭（`from` が null）か続きを 1 回分読む。
  const load = React.useCallback((from: string | null) => {
    if (busy.current) {
      if (from === null) again.current = true;
      else if (busy.current === "first") wantMore.current = true;
      return;
    }
    const signal = abort.current?.signal;
    if (!signal || signal.aborted) return;
    busy.current = from === null ? "first" : "more";
    const refresh = from === null && loaded.current;
    if (!refresh) setState(from === null ? "loading" : "more");
    const reading =
      from === null
        ? resync(threadsRef.current.length, signal)
        : listSharedThreads(from, signal).then((p) => {
            const ids = new Set(threadsRef.current.map((t) => t.id));
            return {
              items: [...threadsRef.current, ...p.items.filter((t) => !ids.has(t.id))],
              next_cursor: p.next_cursor,
              stalled: p.next_cursor !== null && p.items.length === 0,
            };
          });
    reading
      .then((got) => {
        if (signal.aborted) return;
        loaded.current = true;
        setThreads(got.items);
        cursorRef.current = got.next_cursor;
        setCursor(got.next_cursor);
        setStalled(got.stalled);
        setState("idle");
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
        } else if (wantMore.current) {
          wantMore.current = false;
          if (cursorRef.current) load(cursorRef.current);
        }
      });
  }, []);

  React.useEffect(() => {
    const controller = new AbortController();
    abort.current = controller;
    busy.current = false;
    again.current = false;
    wantMore.current = false;
    cursorRef.current = null;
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
