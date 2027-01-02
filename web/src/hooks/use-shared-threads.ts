"use client";

import * as React from "react";

import { listSharedThreads, type SharedThread } from "@/lib/chat-api";

export type SharedThreadList = {
  threads: SharedThread[];
  /// 1 件も出せるものが無いまま、先頭を取得している（スケルトン用）。
  loading: boolean;
  loadingMore: boolean;
  /// 直前の取得に失敗した。それまでに読んだ分は `threads` に残る。
  error: boolean;
  hasMore: boolean;
  /// 直前の取得で 1 件も見つからなかった（続きは押して探す・背後で読み続けない）。
  stalled: boolean;
  /// 続きを読む。失敗した後は、失敗したところからもう一度読む。
  loadMore: () => void;
};

/// 1 回の取得でためる件数。
const PAGE = 30;
/// 1 回の取得で往復する上限。
///
/// 見られる会話が多い人では、サーバーが OpenFGA に問う数を抑えるために、短いか 0 件のページに続きの位置だけを付けて
/// 返すことがある。そのときだけ何度か続けて頼む（ふつうは 1 往復で足りる）。
const MAX_REQUESTS = 5;

/// 自分に共有された会話の一覧（履歴の種類「共有」・#649）。
///
/// 読むのは一覧を開いたとき（マウント）と、続きを読むときだけ。開いたままの一覧を背後で取り直さない（ドライブの「共有済み」と
/// 同じ）。ページで区切った一覧を表示中の範囲ごと取り直すと、読む間に変わった分を取り違えやすく、見られる会話が多い人では
/// OpenFGA への問いも多い。外された会話は、開くときに権限を確かめ直すので中身は見られない。
export function useSharedThreads(): SharedThreadList {
  const [threads, setThreads] = React.useState<SharedThread[]>([]);
  /// 次に読む位置（undefined は先頭・null は末尾まで読んだ）。失敗したら、失敗したページを指したままにする。
  const [cursor, setCursor] = React.useState<string | null | undefined>(undefined);
  const [busy, setBusy] = React.useState(true);
  const [error, setError] = React.useState(false);
  const [stalled, setStalled] = React.useState(false);

  const load = React.useCallback(async (from: string | undefined, signal: AbortSignal) => {
    setBusy(true);
    setError(false);
    // 読んでいる間に更新された会話が 2 度出ることがあるので、id で 1 つにする。
    const found = new Map<string, SharedThread>();
    let next: string | null | undefined = from;
    let failed = false;
    for (let n = 0; n < MAX_REQUESTS; n += 1) {
      try {
        const page = await listSharedThreads({ cursor: next ?? null, limit: PAGE, signal });
        for (const t of page.threads) found.set(t.id, t);
        next = page.nextCursor;
      } catch {
        failed = true;
        break;
      }
      if (next === null || found.size >= PAGE) break;
    }
    if (signal.aborted) return;
    setThreads((prev) => {
      const have = new Set(prev.map((t) => t.id));
      return [...prev, ...[...found.values()].filter((t) => !have.has(t.id))];
    });
    setCursor(next);
    setStalled(!failed && next !== null && found.size === 0);
    setError(failed);
    setBusy(false);
  }, []);

  const abort = React.useRef<AbortController | null>(null);
  React.useEffect(() => {
    const controller = new AbortController();
    abort.current = controller;
    void load(undefined, controller.signal);
    return () => controller.abort();
  }, [load]);

  const loadMore = React.useCallback(() => {
    if (busy || cursor === null || !abort.current) return;
    void load(cursor, abort.current.signal);
  }, [busy, cursor, load]);

  const loading = busy && threads.length === 0 && cursor === undefined;
  return {
    threads,
    loading,
    loadingMore: busy && !loading,
    error,
    hasMore: cursor !== null,
    stalled,
    loadMore,
  };
}
