"use client";

import * as React from "react";

/// `enabled` の間に、利用者が `ref` の要素の外を押したか、外へフォーカスを移したら true を返す
/// （一度 true になったら戻さない）。
///
/// 遅れて出る入力欄（別チャンクで読み込む Tiptap など）の自動フォーカスが、読み込みを待つ間に利用者が
/// 始めた操作からフォーカスを奪わないための判定に使う。たとえば会話を開いた直後に 👎 を押して理由を
/// 選ぼうとしたとき、後から入力欄へフォーカスが移ると、理由の吹き出しが「外へフォーカスが出た」とみなして
/// 閉じてしまう。押す前（サイドバーで会話を選んだ等）の操作は、この要素ができる前なので数えない。
export function useInteractedOutside(
  ref: React.RefObject<HTMLElement | null>,
  enabled: boolean,
): boolean {
  const [interacted, setInteracted] = React.useState(false);
  React.useEffect(() => {
    if (!enabled || interacted) return;
    const onEvent = (e: Event) => {
      const root = ref.current;
      if (root && e.target instanceof Node && root.contains(e.target)) return;
      setInteracted(true);
    };
    // 押した要素がフォーカスを取らない（Safari のボタン）こともあるので、押したことも見る。
    document.addEventListener("pointerdown", onEvent, true);
    document.addEventListener("focusin", onEvent, true);
    return () => {
      document.removeEventListener("pointerdown", onEvent, true);
      document.removeEventListener("focusin", onEvent, true);
    };
  }, [ref, enabled, interacted]);
  return interacted;
}
