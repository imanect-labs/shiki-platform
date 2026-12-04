"use client";

import * as React from "react";

/// 操作の結果を読み上げソフトに知らせる常設の通知欄（role=status・画面には出さない・WCAG 4.1.3）。
/// toast は数秒で消え、canvas の描画は読めないので、結果の文言をここにも書く（#116）。
/// 同じ文言が続いても読み上げられるよう、回数で末尾の空白を切り替えて中身を変える。
export function useLiveAnnouncer(testId: string): [React.ReactNode, (message: string) => void] {
  const [state, setState] = React.useState<{ text: string; n: number }>({ text: "", n: 0 });
  const announce = React.useCallback((text: string) => setState((s) => ({ text, n: s.n + 1 })), []);
  const node = (
    <p className="sr-only" role="status" aria-live="polite" aria-atomic="true" data-testid={testId}>
      {state.text ? state.text + (state.n % 2 ? "" : " ") : ""}
    </p>
  );
  return [node, announce];
}
