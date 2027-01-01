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
  /// 表示中の一覧が長く、1 回の取り直しでは確かめきれなかった（新しい共有や外れた共有が反映されていないことがある）。
  outdated: boolean;
};

/// 1 回に頼む件数（初めの表示・続き）と、サーバーが 1 回に返す上限。
const PAGE = 30;
const MAX_LIMIT = 100;
/// 1 回の取得（取り直しも）で往復する上限。
///
/// 見られる会話が多い人では、サーバーが OpenFGA に問う数を抑えるために、短いか 0 件のページに続きの位置だけを付けて
/// 返すことがある。そのときだけ何度か続けて頼む（ふつうは 1 往復で足りる）。
const MAX_REQUESTS = 5;
/// 取り直しの最短の間隔。1 往復で OpenFGA に千問ほど問うことがあるので、通知やタブの行き来のたびには頼まない。
const REFRESH_INTERVAL_MS = 30_000;

type Read = { items: SharedThread[]; next: string | null; failed: boolean };

/// `from` から 1 画面分たまるか続きが無くなるまで読む。途中で失敗したら、それまでの分と失敗したページの位置を返す。
async function read(from: string | null, signal: AbortSignal): Promise<Read> {
  // 読んでいる間に更新された会話が 2 度出ることがあるので、id で 1 つにする。
  const found = new Map<string, SharedThread>();
  let next = from;
  for (let n = 0; n < MAX_REQUESTS; n += 1) {
    try {
      const page = await listSharedThreads({ cursor: next, limit: PAGE, signal });
      for (const t of page.threads) found.set(t.id, t);
      next = page.nextCursor;
    } catch {
      return { items: [...found.values()], next, failed: true };
    }
    if (!next || found.size >= PAGE) break;
  }
  return { items: [...found.values()], next, failed: false };
}

/// 一覧の並びのキー（サーバーの `(updated_at, id)`）。秒の小数の桁数は値で変わるので、桁をそろえて文字列で比べる。
function keyOf(t: SharedThread): string {
  const [seconds, fraction = ""] = t.updatedAt.replace(/Z$/, "").split(".");
  return `${seconds}.${fraction.padEnd(9, "0")}|${t.id}`;
}

type Snapshot = { threads: SharedThread[]; cursor: string | null };

/// 表示中の一覧 `have` の範囲を、先頭から飛ばさずに読み直す（失敗は例外）。往復は [`MAX_REQUESTS`] 回まで。
///
/// 表示中の行をすべて過ぎるか末尾に着けば、読んだ分がそのまま新しい一覧になる。上限までに着かなければ null を返す:
/// 途中までの結果では、残りの行が「外れた」のか「まだ見ていない」のか分からず、回をまたいで継ぎ足すと、間に変わった分を
/// 取り違える。`have` が 0 件なら、1 件見つかるか上限に着いたところまで（0 件でも続きの位置は新しくなる）。
async function reread(have: SharedThread[], signal: AbortSignal): Promise<Snapshot | null> {
  const limit = Math.min(MAX_LIMIT, Math.max(PAGE, have.length));
  const found = new Map<string, SharedThread>();
  const take = (items: SharedThread[]) => {
    for (const t of items) {
      const known = found.get(t.id);
      if (!known || keyOf(known) < keyOf(t)) found.set(t.id, t);
    }
  };
  let next: string | null = null;
  let seen: string | null = null;
  const reached = () =>
    have.length === 0
      ? found.size > 0
      : have.every((t) => found.has(t.id) || (seen !== null && keyOf(t) >= seen));
  let requests = 0;
  do {
    const page = await listSharedThreads({ cursor: next, limit, signal });
    requests += 1;
    take(page.threads);
    if (page.threads.length > 0) seen = keyOf(page.threads[page.threads.length - 1]);
    next = page.nextCursor;
    // 表示中の行があるときは、最後の 1 往復を下の確かめ直しに残す。
  } while (next && !reached() && requests < MAX_REQUESTS - (have.length > 0 ? 1 : 0));
  if (next && !reached() && have.length > 0) return null;
  // 何往復かする間に更新された会話は、読み終えた先頭側へ移って見つからないことがある。外れたと決める前に先頭を読み直す。
  if (requests > 1 && have.some((t) => !found.has(t.id))) {
    take((await listSharedThreads({ cursor: null, limit, signal })).threads);
  }
  return {
    threads: [...found.values()].sort((a, b) => (keyOf(a) < keyOf(b) ? 1 : -1)),
    cursor: next,
  };
}

/// 自分に共有された会話の一覧（履歴の種類「共有」・#649）。
///
/// PC のサイドバーは画面を移っても残るので、会話の更新の通知（自分が投稿した等）と、タブが表に戻ったとき（ほかの人の
/// 共有の付け外し）に取り直す。古い会話が新しく共有されたり、後ろの会話の共有が外れたりするので、先頭だけでなく表示中の範囲を
/// 読み直して、一覧と続きの位置をまとめて替える（[`reread`]）。読み直しきれないほど長いときは表示中の一覧を残し、`outdated` で
/// 知らせる。取り直しの間と失敗したときも、表示中の一覧を残す。
export function useSharedThreads(): SharedThreadList {
  const [threads, setThreads] = React.useState<SharedThread[]>([]);
  const [cursor, setCursor] = React.useState<string | null>(null);
  const [status, setStatus] = React.useState<"loading" | "more" | "idle">("loading");
  const [error, setError] = React.useState<"first" | "more" | null>(null);
  const [stalled, setStalled] = React.useState(false);
  const [outdated, setOutdated] = React.useState(false);
  // 取得の関数が読む今の値（同時に飛ばすのは 1 本だけなので、取得の間に変わらない）。
  const now = React.useRef<{ threads: SharedThread[]; cursor: string | null }>({ threads: [], cursor: null });
  const busy = React.useRef<false | "first" | "more">(false);
  // 取得中に頼まれた分は、終わってから 1 度だけ行う。
  const queued = React.useRef<false | "first" | "more">(false);
  const loaded = React.useRef(false);
  const refreshedAt = React.useRef(-Infinity);
  const outdatedRef = React.useRef(false);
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
    const show = (next: SharedThread[], at: string | null) => {
      now.current = { threads: next, cursor: at };
      setThreads(next);
      setCursor(at);
    };
    if (part === "first" && loaded.current) {
      refreshedAt.current = performance.now();
      let got: Snapshot | null = null;
      let failed = false;
      try {
        got = await reread(have, signal);
      } catch {
        failed = true;
      }
      if (signal.aborted) return;
      busy.current = false;
      if (got) {
        show(got.threads, got.cursor);
        setStalled(got.cursor !== null && got.threads.length === 0);
      } else if (!failed) {
        outdatedRef.current = true;
        setOutdated(true);
      }
      setError((e) => (failed ? "first" : got ? null : e === "first" ? null : e));
    } else {
      setStatus(part === "first" ? "loading" : "more");
      const got = await read(from, signal);
      if (signal.aborted) return;
      busy.current = false;
      if (part === "first" && got.failed && got.items.length === 0) {
        setError("first");
      } else {
        loaded.current = true;
        const ids = new Set(have.map((t) => t.id));
        show([...have, ...got.items.filter((t) => !ids.has(t.id))], got.next);
        setStalled(!got.failed && got.next !== null && got.items.length === 0);
        setError(got.failed ? "more" : null);
      }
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
    outdatedRef.current = false;
    void load("first");

    let timer: number | undefined;
    const refresh = () => {
      // 裏のタブでは頼まない（表に戻ったときに取り直す）。
      // 読み直しきれない一覧では、利用者が読み直すまで同じ結果なので頼まない。
      if (document.visibilityState !== "visible" || timer !== undefined || outdatedRef.current) return;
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
    outdated,
  };
}
