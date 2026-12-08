"use client";

import * as React from "react";

/// 空にしてから書くまでの間（同じ文言が続いても、支援技術が「変わった」と受け取れるように）。
const CLEAR_MS = 60;

/// 操作の結果を読み上げソフトに知らせる常設の通知欄（role=status・画面には出さない・WCAG 4.1.3）。
/// toast は数秒で消え、canvas の描画は読めないので、結果の文言をここにも書く（#116）。
/// 同じ文言が続いても読み上げられるよう、いったん空にしてから書く（空白の差だけでは読み飛ばす支援技術がある）。
export function useLiveAnnouncer(testId: string): [React.ReactNode, (message: string) => void] {
  const [text, setText] = React.useState("");
  const timer = React.useRef<number | undefined>(undefined);
  React.useEffect(() => () => window.clearTimeout(timer.current), []);
  const announce = React.useCallback((message: string) => {
    window.clearTimeout(timer.current);
    setText("");
    timer.current = window.setTimeout(() => setText(message), CLEAR_MS);
  }, []);
  const node = (
    <p className="sr-only" role="status" aria-live="polite" aria-atomic="true" data-testid={testId}>
      {text}
    </p>
  );
  return [node, announce];
}
