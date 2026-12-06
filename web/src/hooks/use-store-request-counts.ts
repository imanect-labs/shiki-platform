"use client";

/// ストアの導入申請の数え（ベルの件数・#1482）。
///
/// 判断できる申請中の数（`inbox_pending`）と、自分の申請の結果のうち見ていない数（`mine_unseen`）。
/// フォーカスが戻ったとき・60 秒ごと・申請を出した／決めた／見たとき（{@link STORE_REQUESTS_CHANGED_EVENT}）に読み直す。
/// 隠れているタブでは読まない。読めなかったら数えない（null・誤った数を出さない）。

import * as React from "react";

import {
  STORE_REQUESTS_CHANGED_EVENT,
  countInstallRequests,
  type InstallRequestCounts,
} from "@/lib/store-api";

const POLL_MS = 60_000;

/// 読んでいる最中の問い合わせ（サイドバーとホームが同じ時に読むので 1 つにまとめる）。
/// `gen` は読み始めた順の番号。申請が変わったときは読んでいる最中のものに相乗りせず読み直し（変わる前の数を返さない）、
/// 古い番号の答えが後から届いても描き直さない。
let pending: { gen: number; promise: Promise<InstallRequestCounts> } | null = null;
let lastGen = 0;

function loadCounts(fresh: boolean): { gen: number; promise: Promise<InstallRequestCounts> } {
  if (!pending || fresh) {
    const gen = ++lastGen;
    const promise = countInstallRequests().finally(() => {
      if (pending?.gen === gen) pending = null;
    });
    pending = { gen, promise };
  }
  return pending;
}

export function useStoreRequestCounts(): InstallRequestCounts | null {
  const [value, setValue] = React.useState<InstallRequestCounts | null>(null);
  React.useEffect(() => {
    let alive = true;
    let applied = 0;
    const load = (fresh = false) => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      const { gen, promise } = loadCounts(fresh);
      const apply = (v: InstallRequestCounts | null) => {
        if (!alive || gen < applied) return;
        applied = gen;
        setValue(v);
      };
      promise.then(apply, () => apply(null));
    };
    const onTick = () => load();
    const onChanged = () => load(true);
    load();
    const timer = window.setInterval(onTick, POLL_MS);
    const onVisible = () => {
      if (document.visibilityState === "visible") load();
    };
    window.addEventListener("focus", onTick);
    window.addEventListener(STORE_REQUESTS_CHANGED_EVENT, onChanged);
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      alive = false;
      window.clearInterval(timer);
      window.removeEventListener("focus", onTick);
      window.removeEventListener(STORE_REQUESTS_CHANGED_EVENT, onChanged);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, []);
  return value;
}
