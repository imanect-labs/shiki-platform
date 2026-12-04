"use client";

/// ストアの一覧の見本（#1482）。ワークフローはエディタと同じブロック（`WorkflowPreview`）。スキルとアプリは
/// Shiki の画面の部品と同じ形で、使ったとき・入れたときの様子を描く（中身はカタログ・掲載情報の事実だけ）。
///
/// - スキル: チャットの一場面（頼み方の例の吹き出し → スキルを読み込んだ行 → 読むもの・外へ送るもの）、または
///   入力欄（スキルの札と頼み方の例）。
/// - アプリ: 入れるとできるもの（テーブルと列 → 定期実行・AI・外部への通信）の構成図、またはアプリの画面の枠。

import { ArrowUp, Clock, Globe, Sparkles, Table2 } from "lucide-react";

import type { AppListing, SkillGuide } from "@/lib/store-api";
import { describeTool } from "@/lib/tool-display";
import { cn } from "@/lib/utils";
import { cronLabel, fieldTypeLabel, splitExample } from "./store-format";

/// 見本の台（画面の地の色・角丸）。一覧の箱はこれだけ（文字は台の下に地のまま置く）。
export const THUMB_STAGE = "relative h-full w-full overflow-hidden bg-background";

/// スキルの札（入力欄でスキルを選んだときと同じ、冬の色を淡く敷いた札）。
function SkillToken({ label, className }: { label: string; className?: string }) {
  return (
    <span
      className={cn(
        "inline-flex max-w-full items-center gap-1 rounded-md bg-season-winter/18 px-1.5 font-medium",
        "text-[color-mix(in_oklab,var(--season-winter)_82%,var(--foreground))]",
        className,
      )}
    >
      <Sparkles className="size-[1.05em] shrink-0 text-season-winter" aria-hidden />
      <span className="truncate">{label}</span>
    </span>
  );
}

/// スキルの見本（チャットの一場面）: 送った頼み方 → 「スキルを読み込みました」→ 読むもの・外へ送るもの。
export function SkillChatThumb({ name, guide }: { name: string; guide: SkillGuide | null }) {
  const example = guide?.examples[0] ? splitExample(guide.examples[0]).body : "";
  const title = guide?.title ?? name;
  const reads = guide?.reads ?? [];
  const sends = guide?.sends ?? [];
  return (
    <div className={cn(THUMB_STAGE, "flex flex-col justify-center gap-3 px-6 py-5 text-[12.5px]")} aria-hidden>
      <div className="ml-auto max-w-[86%] rounded-2xl bg-secondary px-3.5 py-2 leading-relaxed text-secondary-foreground [overflow-wrap:anywhere]">
        <SkillToken label={title} className="mr-1.5 align-[-1px] text-[12px]" />
        <span className="line-clamp-2 inline">{example || `/${name}`}</span>
      </div>
      <div className="max-w-[92%] space-y-1.5">
        <p className="flex items-center gap-2 font-medium text-foreground/85">
          <Sparkles className="size-3.5 shrink-0 text-season-winter" />
          <span className="truncate">スキル「{title}」を読み込みました</span>
        </p>
        {reads.length > 0 ? (
          <p className="truncate pl-[1.375rem] text-muted-foreground">読む: {reads.join("・")}</p>
        ) : null}
        {guide ? (
          <p className="truncate pl-[1.375rem] text-muted-foreground">
            外へ送る: {sends.length > 0 ? sends.join("・") : "なし"}
          </p>
        ) : null}
      </div>
    </div>
  );
}

/// スキルの見本（入力欄）: スキルの札と頼み方の例を打った入力欄。
export function SkillComposerThumb({ name, guide }: { name: string; guide: SkillGuide | null }) {
  const example = guide?.examples[0] ? splitExample(guide.examples[0]).body : "";
  return (
    <div className={cn(THUMB_STAGE, "flex items-center px-5")} aria-hidden>
      <div className="w-full rounded-[22px] border bg-card/85 px-4 pb-2.5 pt-3 text-[13px] shadow-sm">
        <p className="line-clamp-3 leading-relaxed [overflow-wrap:anywhere]">
          <SkillToken label={guide?.title ?? name} className="mr-1.5 align-[-1px] text-[12.5px]" />
          {example}
        </p>
        <div className="mt-2 flex justify-end">
          <span className="flex size-7 items-center justify-center rounded-full bg-primary text-primary-foreground">
            <ArrowUp className="size-4" />
          </span>
        </div>
      </div>
    </div>
  );
}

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
export function AppMapThumb({ listing, name }: { listing: AppListing | null; name: string }) {
  const tables = listing?.table_schemas ?? [];
  const runs = listing ? appRuns(listing) : [];
  if (tables.length === 0 && runs.length === 0) {
    return <div className={cn(THUMB_STAGE, "flex items-center justify-center text-[13px] text-muted-foreground")}>{name}</div>;
  }
  return (
    <div className={cn(THUMB_STAGE, "grid grid-cols-[minmax(0,1.1fr)_1.25rem_minmax(0,1fr)] items-center px-5 py-4")} aria-hidden>
      <div className="space-y-2">
        {tables.slice(0, 2).map((t) => (
          <div key={t.name} className="rounded-lg border bg-card text-[11.5px] shadow-xs">
            <p className="flex items-center gap-1.5 border-b px-2.5 py-1.5 font-medium">
              <Table2 className="size-3.5 text-season-summer" />
              <span className="truncate">{t.name}</span>
            </p>
            <ul className="px-2.5 py-1">
              {t.fields.slice(0, 4).map((f) => (
                <li key={f.name} className="flex justify-between gap-2 py-px">
                  <span className="truncate">{f.name}</span>
                  <span className="shrink-0 text-muted-foreground">{fieldTypeLabel(f.type)}</span>
                </li>
              ))}
              {t.fields.length > 4 ? <li className="py-px text-muted-foreground">ほか {t.fields.length - 4} 列</li> : null}
            </ul>
          </div>
        ))}
      </div>
      <div className="h-[60%] border-y border-l border-dashed border-foreground/25" />
      <ul className="space-y-1.5 text-[11.5px]">
        {runs.slice(0, 5).map((r) => (
          <li key={r.label} className="flex items-center gap-1.5 rounded-full border bg-card px-2.5 py-1 shadow-xs">
            <r.icon className="size-3 shrink-0 text-muted-foreground" />
            <span className="truncate">{r.label}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

/// アプリの見本（画面の枠）: アプリの名前の帯、左にテーブルの一覧、右に最初のテーブルの列の見出し。
export function AppWindowThumb({ listing, name }: { listing: AppListing | null; name: string }) {
  const tables = listing?.table_schemas ?? [];
  const first = tables[0];
  const runs = listing ? appRuns(listing) : [];
  return (
    <div className={cn(THUMB_STAGE, "p-4")} aria-hidden>
      <div className="flex h-full flex-col overflow-hidden rounded-lg border bg-card text-[11.5px] shadow-xs">
        <div className="flex items-center gap-1.5 border-b px-3 py-1.5">
          <span className="size-2 rounded-full bg-foreground/15" />
          <span className="size-2 rounded-full bg-foreground/15" />
          <span className="ml-1.5 truncate font-medium">{name}</span>
        </div>
        <div className="grid min-h-0 flex-1 grid-cols-[6.5rem_minmax(0,1fr)]">
          <ul className="space-y-0.5 border-r bg-muted/40 p-1.5">
            {tables.slice(0, 4).map((t, i) => (
              <li key={t.name} className={cn("truncate rounded px-2 py-1", i === 0 && "bg-card font-medium shadow-xs")}>
                {t.name}
              </li>
            ))}
            {runs.length > 0 ? <li className="truncate px-2 py-1 text-muted-foreground">自動 {runs.length}</li> : null}
          </ul>
          <div className="min-w-0 p-2">
            {first ? (
              <div
                className="grid overflow-hidden rounded border"
                style={{ gridTemplateColumns: `repeat(${Math.min(first.fields.length, 4) || 1}, minmax(0,1fr))` }}
              >
                {first.fields.slice(0, 4).map((f) => (
                  <div key={f.name} className="truncate border-b border-r bg-muted/40 px-2 py-1 font-medium last:border-r-0">
                    {f.name}
                  </div>
                ))}
                {first.fields.slice(0, 4).map((f) => (
                  <div key={`${f.name}-t`} className="truncate border-r px-2 py-1 text-muted-foreground last:border-r-0">
                    {fieldTypeLabel(f.type)}
                  </div>
                ))}
              </div>
            ) : null}
          </div>
        </div>
      </div>
    </div>
  );
}
