import * as React from "react";

/// サイドバーの履歴の一覧（自分の会話・共有された会話）で共有する小さな部品。

/// 日付グループ・ピン留めの見出し。
export function GroupLabel({ children }: { children: React.ReactNode }) {
  return (
    <div className="px-2.5 pb-1 pt-3 text-[11px] font-semibold uppercase tracking-[0.06em] text-sidebar-foreground/40 max-md:px-3 max-md:text-xs">
      {children}
    </div>
  );
}

/// 取得前の行の形。
export function HistorySkeleton() {
  return (
    <div className="flex flex-col gap-1.5 pt-1.5">
      {[68, 52, 60, 44, 56].map((w, i) => (
        <div key={i} className="flex h-8 items-center px-2.5 max-md:h-12 max-md:px-3">
          <div className="h-3.5 rounded bg-sidebar-foreground/10" style={{ width: `${w}%` }} />
        </div>
      ))}
    </div>
  );
}
