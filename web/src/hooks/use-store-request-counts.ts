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
let pending: Promise<InstallRequestCounts> | null = null;

function loadCounts(): Promise<InstallRequestCounts> {
  if (!pending) {
    pending = countInstallRequests().finally(() => {
      pending = null;
    });
  }
  return pending;
}

export function useStoreRequestCounts(): InstallRequestCounts | null {
  const [value, setValue] = React.useState<InstallRequestCounts | null>(null);
  React.useEffect(() => {
    let alive = true;
    const load = () => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      loadCounts()
        .then((v) => alive && setValue(v))
        .catch(() => alive && setValue(null));
    };
    load();
    const timer = window.setInterval(load, POLL_MS);
    const onVisible = () => {
      if (document.visibilityState === "visible") load();
    };
    window.addEventListener("focus", load);
    window.addEventListener(STORE_REQUESTS_CHANGED_EVENT, load);
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      alive = false;
      window.clearInterval(timer);
      window.removeEventListener("focus", load);
      window.removeEventListener(STORE_REQUESTS_CHANGED_EVENT, load);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, []);
  return value;
}
