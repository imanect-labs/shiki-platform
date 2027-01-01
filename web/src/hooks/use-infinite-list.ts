"use client";

import * as React from "react";

/// カーソルページングの 1 ページ（サーバ応答の共通形）。
export type Page<T> = { items: T[]; next_cursor?: string | null };

export type InfiniteList<T> = {
  items: T[];
  loading: boolean;
  /// 追加ページ取得中（無限スクロールのフッタ表示用）。
  loadingMore: boolean;
  error: string | null;
  hasMore: boolean;
  /// 直前に成功した取得で足した件数（先頭の読み込みはその件数）。0 件の取得が続く一覧で、自動で読み続けるのを
  /// 止めるのに使う（「共有されたもの」）。
  lastAdded: number;
  /// 次ページを取得する（無限スクロールの sentinel から呼ぶ）。
  loadMore: () => void;
  /// 先頭から取り直す（作成/削除/リネーム後の反映）。
  reload: () => void;
  /// サーバーで変わった 1 件だけを、今の値に差し替える（ほかの行・続きの位置・表示位置は変えない）。
  /// その行を読んだときと同じ位置から 1 ページを取り直して探す。取り直せない・もう無いときは `onMissing` の値にする。
  /// まだ一覧に無くても（読み直しの途中など）、この呼び出しより前に始めた読み込みでその行が届いたら、取り直す。
  /// いまの一覧にその行があれば true を返す。
  refreshItem: (id: string, idOf: (item: T) => string, onMissing: (item: T) => T) => boolean;
};

/// `next_cursor` を消費する汎用の無限スクロールフック。
///
/// `fetchPage(cursor, signal)` は 1 ページを返す。`deps` が変わると先頭から読み直す
/// （フォルダ移動・ソート変更・検索語変更など）。全件取得はしない。読み直すときと画面を離れるときは、前の読み込みの
/// `signal` を止める（1 回の読み込みで続きを何回かたどる取得が、捨てる結果のために往復を続けない・BUG-187）。
export function useInfiniteList<T>(
  fetchPage: (cursor?: string, signal?: AbortSignal) => Promise<Page<T>>,
  deps: React.DependencyList,
): InfiniteList<T> {
  const [items, setItems] = React.useState<T[]>([]);
  const [cursor, setCursor] = React.useState<string | undefined>(undefined);
  const [hasMore, setHasMore] = React.useState(true);
  const [loading, setLoading] = React.useState(true);
  const [loadingMore, setLoadingMore] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [reloadKey, setReloadKey] = React.useState(0);
  const [lastAdded, setLastAdded] = React.useState(0);

  // 競合防止: 最新リクエストのみ反映する世代カウンタ。
  const generation = React.useRef(0);
  // 進行中フラグ（同一 sentinel の多重発火を抑止）。
  const fetching = React.useRef(false);
  // いまの世代の読み込みを止める合図（読み直す・画面を離れると止める）。
  const abort = React.useRef<AbortController | null>(null);

  // 読み込み済みの各ページの、読み始めの位置と先頭の行の番号（1 件だけの取り直しで、その行のページを引く）。
  const pageStarts = React.useRef<{ cursor: string | undefined; start: number }[]>([]);
  // いまの一覧（描画を待たずに読めるよう、`items` と同時に更新する。書き換えは `commit` だけが行う）。
  const itemsRef = React.useRef<T[]>([]);
  const commit = React.useCallback((update: (prev: T[]) => T[]) => {
    itemsRef.current = update(itemsRef.current);
    setItems(itemsRef.current);
  }, []);
  // 読み込みの開始と「変わった」知らせの順番を比べる番号。知らせより前に始めた読み込みの、その行の値は古い。
  const clock = React.useRef(0);
  const changes = React.useRef(
    new Map<string, { at: number; idOf: (item: T) => string; onMissing: (item: T) => T }>(),
  );

  const fetchPageRef = React.useRef(fetchPage);
  fetchPageRef.current = fetchPage;

  /// 変わった 1 件を、その行のページ（`from` から始まる 1 ページ）を取り直して差し替える。
  const refetchItem = React.useCallback((id: string, from: string | undefined) => {
    const change = changes.current.get(id);
    if (!change) return;
    const { idOf, onMissing } = change;
    const gen = generation.current;
    const startedAt = ++clock.current;
    void fetchPageRef
      .current(from, abort.current?.signal)
      .then((p) => p.items.find((it) => idOf(it) === id))
      .catch(() => undefined)
      .then((fresh) => {
        // 一覧を読み直した・取り直しの間にまた変わったなら、そちらの読み込みに任せる。
        if (gen !== generation.current || (changes.current.get(id)?.at ?? 0) > startedAt) return;
        commit((prev) => prev.map((it) => (idOf(it) === id ? (fresh ?? onMissing(it)) : it)));
      });
  }, [commit]);

  /// 届いたページのうち、読み込みを始めた後に変わった行を取り直す（取り直すまでは `onMissing` の値にし、古い値を出さない）。
  const settlePage = React.useCallback(
    (pageItems: T[], from: string | undefined, startedAt: number): T[] => {
      let settled = pageItems;
      for (const [id, { at, idOf, onMissing }] of changes.current) {
        if (at < startedAt || !pageItems.some((it) => idOf(it) === id)) continue;
        settled = settled.map((it) => (idOf(it) === id ? onMissing(it) : it));
        refetchItem(id, from);
      }
      return settled;
    },
    [refetchItem],
  );

  // 先頭ロード（deps / reload で発火）。
  React.useEffect(() => {
    const gen = ++generation.current;
    const controller = new AbortController();
    abort.current = controller;
    commit(() => []);
    setCursor(undefined);
    setHasMore(true);
    setLoading(true);
    // 前の世代の追加取得は止めるので、その「取得中」も戻す（前の世代の finally は何もしない）。
    setLoadingMore(false);
    setError(null);
    pageStarts.current = [{ cursor: undefined, start: 0 }];
    fetching.current = true;
    const startedAt = ++clock.current;
    fetchPageRef
      .current(undefined, controller.signal)
      .then((page) => {
        if (gen !== generation.current) return;
        const first = settlePage(page.items, undefined, startedAt);
        commit(() => first);
        setCursor(page.next_cursor ?? undefined);
        setHasMore(Boolean(page.next_cursor));
        setLastAdded(page.items.length);
      })
      .catch((e: unknown) => {
        if (gen !== generation.current) return;
        setError(e instanceof Error ? e.message : String(e));
        setHasMore(false);
      })
      .finally(() => {
        if (gen !== generation.current) return;
        setLoading(false);
        fetching.current = false;
      });
    return () => controller.abort();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, reloadKey]);

  const loadMore = React.useCallback(() => {
    if (fetching.current || !hasMore || !cursor) return;
    const gen = generation.current;
    fetching.current = true;
    setLoadingMore(true);
    const startedAt = ++clock.current;
    fetchPageRef
      .current(cursor, abort.current?.signal)
      .then((page) => {
        if (gen !== generation.current) return;
        pageStarts.current.push({ cursor, start: itemsRef.current.length });
        const added = settlePage(page.items, cursor, startedAt);
        commit((prev) => [...prev, ...added]);
        setCursor(page.next_cursor ?? undefined);
        setHasMore(Boolean(page.next_cursor));
        setLastAdded(page.items.length);
      })
      .catch((e: unknown) => {
        if (gen !== generation.current) return;
        setError(e instanceof Error ? e.message : String(e));
        setHasMore(false);
      })
      .finally(() => {
        if (gen !== generation.current) return;
        setLoadingMore(false);
        fetching.current = false;
      });
  }, [cursor, hasMore, settlePage, commit]);

  const reload = React.useCallback(() => setReloadKey((k) => k + 1), []);

  const refreshItem = React.useCallback(
    (id: string, idOf: (item: T) => string, onMissing: (item: T) => T) => {
      changes.current.set(id, { at: ++clock.current, idOf, onMissing });
      const index = itemsRef.current.findIndex((it) => idOf(it) === id);
      const page = pageStarts.current.findLast((p) => p.start <= index);
      if (index < 0 || !page) return false;
      refetchItem(id, page.cursor);
      return true;
    },
    [refetchItem],
  );

  return { items, loading, loadingMore, error, hasMore, lastAdded, loadMore, reload, refreshItem };
}

/// 無限スクロールの sentinel を監視し、可視になったら `onVisible` を呼ぶ。
///
/// IntersectionObserver は「見え方が変わったとき」しか発火しないため、読み足した行が
/// 呼び出し側で絞り込まれて画面が埋まらない（sentinel が見えたまま）と続きが止まる。
/// `progress`（読み込み済み件数など、取得成功で増える値。取得中は `undefined`）を渡すと、
/// 値が変わった時点で sentinel がまだ見えていれば `onVisible` をもう一度呼ぶ。
/// 失敗で値が変わらなければ再発火しない（失敗の連打を防ぐ。見え直したときに再試行）。
export function useInfiniteSentinel(
  onVisible: () => void,
  enabled: boolean,
  progress?: number,
): React.RefObject<HTMLDivElement | null> {
  const ref = React.useRef<HTMLDivElement | null>(null);
  const cb = React.useRef(onVisible);
  cb.current = onVisible;
  const visible = React.useRef(false);
  const lastProgress = React.useRef<number | undefined>(undefined);

  React.useEffect(() => {
    const node = ref.current;
    if (!node || !enabled) return;
    const observer = new IntersectionObserver(
      (entries) => {
        visible.current = entries[entries.length - 1]?.isIntersecting ?? false;
        if (entries.some((e) => e.isIntersecting)) cb.current();
      },
      { rootMargin: "200px" },
    );
    observer.observe(node);
    return () => {
      observer.disconnect();
      visible.current = false;
    };
  }, [enabled]);

  // 取得完了で件数が変わり、まだ sentinel が見えていれば続きを読む（1 回に 1 ページ）。
  React.useEffect(() => {
    if (progress === undefined) return;
    const changed = lastProgress.current !== undefined && lastProgress.current !== progress;
    lastProgress.current = progress;
    if (changed && enabled && visible.current) cb.current();
  }, [progress, enabled]);

  return ref;
}
