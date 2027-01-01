"use client";

import * as React from "react";

import { listSharedThreads, subscribeThreadsChanged, type SharedThread } from "@/lib/chat-api";

export type SharedThreadList = {
  threads: SharedThread[];
  /// 1 件も出せるものが無いまま、先頭を取得している（スケルトン用）。
  loading: boolean;
  loadingMore: boolean;
  /// 直前の取得の失敗（`first` は先頭からの取得・取り直し、`more` は続き）。読み込み済みの分は `threads` に残る。
  error: "first" | "more" | null;
  hasMore: boolean;
  /// 直前の取得で 1 件も見つからなかった（続きは押して探す・背後で読み続けない）。
  stalled: boolean;
  loadMore: () => void;
  /// 失敗した取得をもう一度行う（先頭の失敗は先頭から、続きの失敗は失敗したところから）。
  retry: () => void;
};

/// 1 回に頼む件数（初めの表示・続き）と、サーバーが 1 回に返す上限。
const PAGE = 30;
const MAX_LIMIT = 100;
/// 1 回の取得で往復する上限。
///
/// 見られる会話が多い人では、サーバーが OpenFGA に問う数を抑えるために、短いか 0 件のページに続きの位置だけを付けて
/// 返すことがある。そのときだけ何度か続けて頼む（ふつうは 1 往復で足りる）。
const MAX_REQUESTS = 5;
/// 取り直しの最短の間隔。1 往復で OpenFGA に千問ほど問うことがあるので、通知やタブの行き来のたびには頼まない。
const REFRESH_INTERVAL_MS = 30_000;

type Read = { items: SharedThread[]; next: string | null; failed: boolean };

/// `from` から `want` 件たまるか続きが無くなるまで読む。途中で失敗したら、それまでの分と失敗したページの位置を返す。
async function read(
  from: string | null,
  want: number,
  limit: number,
  signal: AbortSignal,
): Promise<Read> {
  // 読んでいる間に更新された会話が 2 度出ることがあるので、id で 1 つにする。
  const found = new Map<string, SharedThread>();
  let next = from;
  for (let n = 0; n < MAX_REQUESTS; n += 1) {
    try {
      const page = await listSharedThreads({ cursor: next, limit, signal });
      for (const t of page.threads) found.set(t.id, t);
      next = page.nextCursor;
    } catch {
      return { items: [...found.values()], next, failed: true };
    }
    if (!next || found.size >= want) break;
  }
  return { items: [...found.values()], next, failed: false };
}

/// 自分に共有された会話の一覧（履歴の種類「共有」・#649）。
///
/// PC のサイドバーは画面を移っても残るので、会話の更新の通知（自分が投稿した等）と、タブが表に戻ったとき（ほかの人の
/// 共有の付け外し）に取り直す。古い会話が新しく共有されたり、後ろの会話の共有が外れたりするので、先頭だけを差し替えず、
/// 手元の件数に届くまで先頭から読んで、一覧と続きの位置をまとめて替える。取り直しの間と失敗したときは、表示中の一覧を残す。
export function useSharedThreads(): SharedThreadList {
  const [threads, setThreads] = React.useState<SharedThread[]>([]);
  const [cursor, setCursor] = React.useState<string | null>(null);
  const [status, setStatus] = React.useState<"loading" | "more" | "idle">("loading");
  const [error, setError] = React.useState<"first" | "more" | null>(null);
  const [stalled, setStalled] = React.useState(false);
  // 取得の関数が読む今の値（同時に飛ばすのは 1 本だけなので、取得の間に変わらない）。
  const now = React.useRef<{ threads: SharedThread[]; cursor: string | null }>({ threads: [], cursor: null });
  const busy = React.useRef<false | "first" | "more">(false);
  // 取得中に頼まれた分は、終わってから 1 度だけ行う。
  const queued = React.useRef<false | "first" | "more">(false);
  const loaded = React.useRef(false);
  const refreshedAt = React.useRef(-Infinity);
  const abort = React.useRef<AbortController | null>(null);

  const load = React.useCallback(async (part: "first" | "more") => {
    if (busy.current) {
      if (part === "first") queued.current = "first";
      // 続きを読んでいる間の「続き」は同じ頼みなので捨てる。
      else if (busy.current === "first" && !queued.current) queued.current = "more";
      return;
    }
    const signal = abort.current?.signal;
    if (!signal || signal.aborted) return;
    const from = part === "first" ? null : now.current.cursor;
    if (part === "more" && !from) return;
    busy.current = part;
    const have = now.current.threads;
    const refresh = part === "first" && loaded.current;
    if (refresh) refreshedAt.current = performance.now();
    else setStatus(part === "first" ? "loading" : "more");

    const got = refresh
      ? await read(null, Math.max(1, have.length), Math.min(MAX_LIMIT, Math.max(PAGE, have.length)), signal)
      : await read(from, PAGE, PAGE, signal);
    if (signal.aborted) return;
    busy.current = false;
    if (part === "first" && got.failed && (refresh || got.items.length === 0)) {
      setError("first");
    } else {
      loaded.current = true;
      const ids = new Set(have.map((t) => t.id));
      const next = part === "first" ? got.items : [...have, ...got.items.filter((t) => !ids.has(t.id))];
      now.current = { threads: next, cursor: got.next };
      setThreads(next);
      setCursor(got.next);
      setStalled(!got.failed && got.next !== null && got.items.length === 0);
      setError(got.failed ? "more" : null);
    }
    setStatus("idle");
    const then = queued.current;
    queued.current = false;
    if (then) void load(then);
  }, []);

  React.useEffect(() => {
    const controller = new AbortController();
    abort.current = controller;
    now.current = { threads: [], cursor: null };
    busy.current = false;
    queued.current = false;
    loaded.current = false;
    refreshedAt.current = -Infinity;
    void load("first");

    let timer: number | undefined;
    const refresh = () => {
      // 裏のタブでは頼まない（表に戻ったときに取り直す）。
      if (document.visibilityState !== "visible" || timer !== undefined) return;
      const wait = refreshedAt.current + REFRESH_INTERVAL_MS - performance.now();
      if (wait <= 0) {
        void load("first");
        return;
      }
      timer = window.setTimeout(() => {
        timer = undefined;
        refresh();
      }, wait);
    };
    const unsubscribe = subscribeThreadsChanged(refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      controller.abort();
      window.clearTimeout(timer);
      unsubscribe();
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [load]);

  const loadMore = React.useCallback(() => void load("more"), [load]);
  const retry = React.useCallback(() => void load(error === "more" ? "more" : "first"), [load, error]);

  return {
    threads,
    loading: status === "loading",
    loadingMore: status === "more",
    error,
    hasMore: cursor !== null,
    stalled,
    loadMore,
    retry,
  };
}
