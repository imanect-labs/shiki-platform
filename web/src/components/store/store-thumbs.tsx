"use client";

/// ストアの見本の台と、アプリの見本（#1482）。ワークフローはエディタと同じブロック（`WorkflowPreview`）、
/// スキルはポスター（`store-skill-thumbs.tsx`）。
///
/// - アプリ: 入れるとできるもの（テーブルと列 → 定期実行・AI・外部への通信）の構成図。中身は掲載情報の事実だけ。

import { Clock, Globe, Sparkles, Table2 } from "lucide-react";

import type { AppListing } from "@/lib/store-api";
import { describeTool } from "@/lib/tool-display";
import { cn } from "@/lib/utils";
import { cronLabel, fieldTypeLabel } from "./store-format";

/// 見本の台（画面の地の色・角丸）。一覧の箱はこれだけ（文字は台の下に地のまま置く）。
export const THUMB_STAGE = "relative h-full w-full overflow-hidden bg-muted/45";

/// アプリで自動で動くもの・AI・外への通信（構成図の右側）。
function appRuns(listing: AppListing): { icon: typeof Clock; label: string }[] {
  const out: { icon: typeof Clock; label: string }[] = [];
  for (const s of listing.schedules ?? []) out.push({ icon: Clock, label: `${cronLabel(s.expr)} ${s.function}` });
  for (const t of listing.tools ?? []) {
    const d = describeTool({ name: t });
    out.push({ icon: Sparkles, label: `AI が${d.lead}${d.verb}` });
  }
  for (const h of listing.egress ?? []) out.push({ icon: Globe, label: h });
  return out;
}

/// アプリの見本（構成図）: 左に入れるとできるテーブル（列の名前）、右に自動で動くもの・AI・外への通信を線で結ぶ。
/// `large` は詳細の上に置く大きな版（文字を大きく・テーブルと列を多めに）。
export function AppMapThumb({ listing, name, large = false }: { listing: AppListing | null; name: string; large?: boolean }) {
  const tables = listing?.table_schemas ?? [];
  const runs = listing ? appRuns(listing) : [];
  const maxTables = large ? 3 : 2;
  const maxFields = large ? 5 : 4;
  if (tables.length === 0 && runs.length === 0) {
    return <div className={cn(THUMB_STAGE, "flex items-center justify-center text-[13px] text-muted-foreground")}>{name}</div>;
  }
  return (
    <div className={cn(THUMB_STAGE, large ? "grid grid-cols-[minmax(0,1.1fr)_1.25rem_minmax(0,1fr)] items-center px-5 py-4 md:grid-cols-[minmax(0,1fr)_2rem_minmax(0,1fr)] md:px-10 md:py-8" : "grid grid-cols-[minmax(0,1.1fr)_1.25rem_minmax(0,1fr)] items-center px-5 py-4")} aria-hidden>
      <div className={large ? "grid gap-x-6 gap-y-3 md:grid-cols-2 md:gap-y-5" : "space-y-3"}>
        {tables.slice(0, maxTables).map((t) => (
          <div key={t.name} className={large ? "text-[11.5px] md:text-[13.5px]" : "text-[11.5px]"}>
            <p className="flex items-center gap-1.5 border-b border-foreground/15 pb-1 font-medium">
              <Table2 className="size-3.5 text-season-summer" />
              <span className="truncate">{t.name}</span>
            </p>
            <ul className="pt-1">
              {t.fields.slice(0, maxFields).map((f) => (
                <li key={f.name} className="flex justify-between gap-2 py-px">
                  <span className="truncate">{f.name}</span>
                  <span className="shrink-0 text-muted-foreground">{fieldTypeLabel(f.type)}</span>
                </li>
              ))}
              {t.fields.length > maxFields ? <li className="py-px text-muted-foreground">ほか {t.fields.length - maxFields} 列</li> : null}
            </ul>
          </div>
        ))}
      </div>
      <div className="h-[60%] border-y border-l border-dashed border-foreground/25" />
      <ul className={cn("space-y-1.5", large ? "text-[11.5px] md:text-[13.5px]" : "text-[11.5px]")}>
        {runs.slice(0, large ? 7 : 5).map((r) => (
          <li key={r.label} className="flex items-center gap-1.5 py-0.5">
            <r.icon className="size-3 shrink-0 text-muted-foreground" />
            <span className="truncate">{r.label}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}
