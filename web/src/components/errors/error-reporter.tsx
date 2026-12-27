"use client";

import * as React from "react";
import { useParams, useSelectedLayoutSegments } from "next/navigation";

import { listenForErrors, setCurrentRoute } from "@/lib/client-error";
import { knownRoutes, routeTemplate } from "@/lib/web-error";

const routes = knownRoutes();

/// 画面のエラーの記録（`lib/client-error.ts`）を、ルートのレイアウトで一度だけ動かす。表示は無い。
///
/// `children` より前に置く。レイアウト effect は並び順に走るので、最初の描画で画面が落ちても、エラー画面が
/// 送る前に「今の画面のひな形」が決まっている。
export function ErrorReporter() {
  const segments = useSelectedLayoutSegments();
  const params = useParams();
  React.useLayoutEffect(() => {
    setCurrentRoute(routeTemplate(segments, params, routes));
  }, [segments, params]);
  React.useLayoutEffect(() => listenForErrors(), []);
  return null;
}
