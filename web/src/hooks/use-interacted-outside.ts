"use client";

import * as React from "react";

/// `enabled` の間に、利用者が `ref` の要素の外を押したか、外の要素でキーを押したら true を返す
/// （一度 true になったら戻さない）。
///
/// 遅れて出る入力欄（別チャンクで読み込む Tiptap など）の自動フォーカスが、読み込みを待つ間に利用者が
/// 始めた操作からフォーカスを奪わないための判定に使う。たとえば会話を開いた直後に 👎 を押して理由を
/// 選ぼうとしたとき、後から入力欄へフォーカスが移ると、理由の吹き出しが「外へフォーカスが出た」とみなして
/// 閉じてしまう。押す前（サイドバーで会話を選んだ等）の操作は、この要素ができる前なので数えない。
///
/// 見るのは利用者の入力（押す・キー）だけで、フォーカスの移動は見ない。画面の切り替えでルーターが
/// 新しいページへ移すフォーカスなど、プログラムが移したフォーカスで止めないため。押してもフォーカスが
/// 移らない要素（Safari のボタン）も、押したことで拾える。
export function useInteractedOutside(
  ref: React.RefObject<HTMLElement | null>,
  enabled: boolean,
): boolean {
  const [interacted, setInteracted] = React.useState(false);
  React.useEffect(() => {
    if (!enabled || interacted) return;
    const outside = (target: EventTarget | null) => {
      const root = ref.current;
      return !(root && target instanceof Node && root.contains(target));
    };
    const onPointerDown = (e: PointerEvent) => {
      if (e.isTrusted && outside(e.target)) setInteracted(true);
    };
    // どこにもフォーカスが無い（body）ときのキーは、外の何かを操作したとはみなさない。
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.isTrusted && e.target !== document.body && outside(e.target)) setInteracted(true);
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [ref, enabled, interacted]);
  return interacted;
}
