import * as React from "react";

import { cn } from "@/lib/utils";
import { seasonAccentStyle } from "@/lib/season";

/// 共有ダイアログの色の意味づけ（シキの四季の差し色を、意味が一つに決まる所にだけ使う）。
/// - 権限: 閲覧＝冬（雪空の青）、編集＝秋（紅葉の橙）。選択・候補・リンクで同じ色にする。
/// - 届く相手の種類は 3 つに分ける: 人＝無彩色、部署・ロール（一括）＝夏（新緑）、組織全体（社内の全員）＝春（桜）。
///   部署と課などの階層の違いは組織ごとに深さも呼び名も違い、画面では判別できないので色を分けない。
/// 色は面と枠にごく薄く敷くだけにし、色の点や飾りのアイコンは置かない（意味は文字で伝える）。
export type ShareRoleKey = "viewer" | "editor";

export const ROLE_LABEL: Record<ShareRoleKey, string> = { viewer: "閲覧", editor: "編集" };
/// seasonVar のインデックス（春0/夏1/秋2/冬3）。
export const ROLE_SEASON: Record<ShareRoleKey, number> = { viewer: 3, editor: 2 };
/// 届く相手の種類（人は無彩色なので持たない）。
export const REACH_SEASON = { role: 1, organization: 0 } as const;
export const GROUP_SEASON = REACH_SEASON.role;
export const REACH_LABEL = { role: "部署・ロール", organization: "組織全体" } as const;

/// 届く相手の種類の小さな札（「部署・ロール」「組織全体」）。権限の札と同じ形で、色だけが違う。
export function ReachTag({ kind, className }: { kind: keyof typeof REACH_SEASON; className?: string }) {
  return (
    <span
      style={seasonAccentStyle(REACH_SEASON[kind])}
      className={cn(
        "inline-flex shrink-0 items-center rounded-full bg-[var(--season)]/[0.16] px-2 py-px text-[11px] font-medium leading-4 text-foreground/85",
        className,
      )}
    >
      {REACH_LABEL[kind]}
    </span>
  );
}

/// 権限の小さな札（「閲覧で共有中」「編集できる」など）。色の面はごく薄く、文字は本文色のまま。
export function RoleTag({
  role,
  children,
  className,
}: {
  role: ShareRoleKey;
  children?: React.ReactNode;
  className?: string;
}) {
  return (
    <span
      style={seasonAccentStyle(ROLE_SEASON[role])}
      className={cn(
        "inline-flex shrink-0 items-center rounded-full bg-[var(--season)]/[0.16] px-2 py-px text-[11px] font-medium leading-4 text-foreground/85",
        className,
      )}
    >
      {children ?? ROLE_LABEL[role]}
    </span>
  );
}
