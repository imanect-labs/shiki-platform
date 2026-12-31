"use client";

import { CircleAlert, RotateCw } from "lucide-react";
import * as React from "react";

/// 承認カードの中身が、承認する対象（名前・場所など）を表示できたことをカードへ知らせる口。
/// カードは知らせが届くまで「承認して続行」を押せないままにする（何を承認するのかが見えてから承認させる）。
export const ApprovalTargetContext = React.createContext<(shown: boolean) => void>(() => {});

/// 承認に要る対象を表示できているかを知らせる（読み込み中と、読めなかったときは false）。描画と同時に効かせるため layout effect で送る。
export function useApprovalTargetShown(shown: boolean) {
  const report = React.useContext(ApprovalTargetContext);
  React.useLayoutEffect(() => {
    report(shown);
    return () => report(false);
  }, [report, shown]);
}

/// 承認の対象を読めなかったときの表示。確かめ直す口を出す（読めるまで承認はできない。却下はできる）。
export function ApprovalTargetUnread({ what, onRetry }: { what: string; onRetry: () => void }) {
  return (
    <div className="flex flex-wrap items-center gap-2 text-[12px]" role="alert" data-testid="approval-target-unread">
      <p className="flex items-start gap-1.5 text-destructive">
        <CircleAlert className="mt-px size-3.5 shrink-0" aria-hidden />
        <span className="min-w-0">{what}を読めませんでした。確かめられるまで承認できません。</span>
      </p>
      <button
        type="button"
        onClick={onRetry}
        className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border px-2.5 text-[12px] text-foreground/80 hover:bg-secondary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        <RotateCw className="size-3.5" aria-hidden />
        もう一度確かめる
      </button>
    </div>
  );
}
