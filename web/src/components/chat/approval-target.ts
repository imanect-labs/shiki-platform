import * as React from "react";

/// 承認カードの中身が、承認する対象（名前・場所など）を表示できたことをカードへ知らせる口。
/// カードは知らせが届くまで「承認して続行」を押せないままにする（何を承認するのかが見えてから承認させる）。
export const ApprovalTargetContext = React.createContext<(shown: boolean) => void>(() => {});

/// 対象を表示できているか（読み込み中でないか）を知らせる。描画と同時に効かせるため layout effect で送る。
export function useApprovalTargetShown(shown: boolean) {
  const report = React.useContext(ApprovalTargetContext);
  React.useLayoutEffect(() => {
    report(shown);
    return () => report(false);
  }, [report, shown]);
}
