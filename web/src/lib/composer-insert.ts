"use client";

// 会話の画面の部品（地図の「この範囲で聞く」など）から、同じ画面の入力欄の書きかけを書き換えるための受け渡し。
// 宛先（会話の id など）が同じ入力欄だけが受け取る。保存はしない・送信もしない（送るのは利用者）。
import * as React from "react";

type Edit = (draft: string) => string;

const receivers = new Map<string, Set<(edit: Edit) => void>>();

/// 入力欄の書きかけを書き換える。受け取る入力欄が無ければ false。
export function editComposerDraft(target: string, edit: Edit): boolean {
  const set = receivers.get(target);
  if (!set?.size) return false;
  set.forEach((receive) => receive(edit));
  return true;
}

/// 入力欄の側: 宛先への書き換えを受け取る。
export function useComposerDraftEdits(target: string, onEdit: (edit: Edit) => void) {
  const latest = React.useRef(onEdit);
  latest.current = onEdit;
  React.useEffect(() => {
    const receive = (edit: Edit) => latest.current(edit);
    const set = receivers.get(target) ?? new Set();
    set.add(receive);
    receivers.set(target, set);
    return () => {
      set.delete(receive);
      if (set.size === 0) receivers.delete(target);
    };
  }, [target]);
}
