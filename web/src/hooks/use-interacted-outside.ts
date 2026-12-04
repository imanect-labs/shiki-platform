"use client";

import * as React from "react";

/// `enabled` の間に、利用者が `ref` の要素の外を押したか、キーで外へフォーカスを移したか、外の要素で
/// キーを押したら true を返す（一度 true になったら戻さない）。
///
/// 遅れて出る入力欄（別チャンクで読み込む Tiptap など）の自動フォーカスが、読み込みを待つ間に利用者が
/// 始めた操作からフォーカスを奪わないための判定に使う。たとえば会話を開いた直後に 👎 を押して理由を
/// 選ぼうとしたとき、後から入力欄へフォーカスが移ると、理由の吹き出しが「外へフォーカスが出た」とみなして
/// 閉じてしまう。押す前（サイドバーで会話を選んだ等）の操作は、この要素ができる前なので数えない。
///
/// 見るのは利用者の入力（押す・キー）だけ。フォーカスの移動は、キーを押している間に起きたもの（Tab で
/// 移した等）だけを数える。画面の切り替えでルーターが新しいページへ移すフォーカスなど、プログラムが
/// 移したフォーカスで止めないため。押してもフォーカスが移らない要素（Safari のボタン）も、押したことで
/// 拾える。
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
    // 押しているキー（Tab で外へ移したフォーカスを拾う）。どこにもフォーカスが無い（body）ときや、
    // 入力欄の中で押しただけのキーは、外の何かを操作したとはみなさない。
    const held = new Set<string>();
    const onKeyDown = (e: KeyboardEvent) => {
      if (!e.isTrusted) return;
      held.add(e.code);
      if (e.target !== document.body && outside(e.target)) setInteracted(true);
    };
    const onKeyUp = (e: KeyboardEvent) => held.delete(e.code);
    const onFocusIn = (e: FocusEvent) => {
      if (held.size > 0 && outside(e.target)) setInteracted(true);
    };
    // キーを離す前に窓を離れると keyup が来ないので、押している扱いを残さない。
    const onBlur = () => held.clear();
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown, true);
    document.addEventListener("keyup", onKeyUp, true);
    document.addEventListener("focusin", onFocusIn, true);
    window.addEventListener("blur", onBlur);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown, true);
      document.removeEventListener("keyup", onKeyUp, true);
      document.removeEventListener("focusin", onFocusIn, true);
      window.removeEventListener("blur", onBlur);
    };
  }, [ref, enabled, interacted]);
  return interacted;
}
