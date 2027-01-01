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

/// 途中まで照合した取り直し: `cursor` から続け、`seen`（キー）までは確かめ終えている（null はまだ 1 件も見ていない）。
type Sweep = { cursor: string; seen: string | null };

type Resync = {
  threads: SharedThread[];
  /// 表示中の行をすべて確かめ終えたときの続きの位置。まだなら undefined（今の続きの位置を使い続ける）。
  cursor: string | null | undefined;
  sweep: Sweep | null;
};

/// 表示中の一覧 `have` を、サーバーの今の一覧と照合する（往復は [`MAX_REQUESTS`] 回まで・失敗は例外）。
///
/// 上限で止まると、そこから後ろの行は「外れた」のか「まだ見ていない」のか分からない。見ていない範囲の行は残し、次の回に
/// `sweep` から続ける。毎回、先に先頭のページも読む: 照合の途中で更新されて上へ移った会話を、外れたものと取り違えず、
/// 新しい更新もすぐ出すため。
async function resync(have: SharedThread[], sweep: Sweep | null, signal: AbortSignal): Promise<Resync> {
  const limit = Math.min(MAX_LIMIT, Math.max(PAGE, have.length));
  const found = new Map<string, SharedThread>();
  const take = (items: SharedThread[]) => {
    for (const t of items) {
      const known = found.get(t.id);
      if (!known || keyOf(known) < keyOf(t)) found.set(t.id, t);
    }
    return items.length > 0 ? keyOf(items[items.length - 1]) : null;
  };

  const top = await listSharedThreads({ cursor: null, limit, signal });
  const topEnd = take(top.threads);
  const from = sweep && top.nextCursor ? sweep : { cursor: top.nextCursor, seen: topEnd };
  let next = from.cursor;
  let seen = from.seen;
  /// まだ確かめていない行（新しい順の並びで `seen` より後ろ）。
  const pending = () => have.filter((t) => !found.has(t.id) && (seen === null || keyOf(t) < seen));
  for (let n = 1; n < MAX_REQUESTS && next && pending().length > 0; n += 1) {
    const page = await listSharedThreads({ cursor: next, limit, signal });
    seen = take(page.threads) ?? seen;
    next = page.nextCursor;
  }

  const rest = next ? pending() : [];
  // 今回見た範囲に無かった行は外れている。前の回までに確かめた範囲（先頭のページと今回の始まりの間）の行は残す。
  const checkedBefore = have.filter((t) => {
    if (found.has(t.id) || from.seen === null) return false;
    return keyOf(t) >= from.seen && (topEnd === null || keyOf(t) < topEnd);
  });
  const threads = [...found.values(), ...checkedBefore, ...rest].sort((a, b) => (keyOf(a) < keyOf(b) ? 1 : -1));
  const done = rest.length === 0 && (next === null || threads.length > 0);
  return {
    threads,
    cursor: done ? next : undefined,
    // 1 件も無い一覧では、背後で探し続けない（「さらに読み込む」で探す）。
    sweep: !done && next && have.length > 0 ? { cursor: next, seen } : null,
  };
}

/// 自分に共有された会話の一覧（履歴の種類「共有」・#649）。
///
/// PC のサイドバーは画面を移っても残るので、会話の更新の通知（自分が投稿した等）と、タブが表に戻ったとき（ほかの人の
/// 共有の付け外し）に取り直す。古い会話が新しく共有されたり、後ろの会話の共有が外れたりするので、先頭だけでなく表示中の範囲を
/// 照合する（[`resync`]）。1 回で終わらなければ、間隔を空けて続きから照合する。取り直しの間と失敗したときは、表示中の一覧を残す。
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
  const sweep = React.useRef<Sweep | null>(null);
  /// 取り直しを頼む（最短の間隔を守る）。
  const refreshSoon = React.useRef<() => void>(() => {});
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
      let got: Resync | null = null;
      try {
        got = await resync(have, sweep.current, signal);
      } catch {
        /* 下で失敗として出す（照合は次に先頭からやり直す） */
      }
      if (signal.aborted) return;
      busy.current = false;
      sweep.current = got?.sweep ?? null;
      if (got) {
        const at = got.cursor === undefined ? now.current.cursor : got.cursor;
        show(got.threads, at);
        if (at === null || (have.length === 0 && got.threads.length > 0)) setStalled(false);
      }
      // 続きの失敗は、続きが残っているあいだだけ残す。
      setError((e) => (got ? (e === "more" && now.current.cursor !== null ? e : null) : "first"));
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
    else if (sweep.current) refreshSoon.current();
  }, []);

  React.useEffect(() => {
    const controller = new AbortController();
    abort.current = controller;
    now.current = { threads: [], cursor: null };
    busy.current = false;
    queued.current = false;
    loaded.current = false;
    refreshedAt.current = -Infinity;
    sweep.current = null;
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
    refreshSoon.current = refresh;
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
