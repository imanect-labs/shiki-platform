"use client";

import { FileText, ListChecks, Lightbulb, Sparkles } from "lucide-react";

import type { Suggestion } from "@/lib/home-modes";
import { cn } from "@/lib/utils";
import { seasonVar } from "@/lib/season";

/// アイコンは並び順に固定で、四季(shiki)に対応させる（春→夏→秋→冬）。
const ICONS = [FileText, ListChecks, Lightbulb, Sparkles] as const;

/// ホームの候補プロンプト（prompt-kit の PromptSuggestion 相当）。押すと即チャット開始。
/// 4 つの候補のアイコンに控えめな季節の差し色を添える。`meta`（出どころ）は本文の右に小さく出す。
/// 長い候補は 1 行に詰めるので、全文は title で確かめられるようにする。
/// スマホは先頭の 2 つだけを注記なしで出す（縦に 4 段積むと入力欄の周りが詰まって見える）。
/// 候補が入れ替わったら（モードの切替）、少しずつずらして浮かせて出す。
export function PromptSuggestions({
  items,
  onPick,
}: {
  items: readonly Suggestion[];
  onPick: (suggestion: Suggestion) => void;
}) {
  return (
    <div className="flex w-full max-w-2xl flex-wrap items-center justify-center gap-2">
      {items.slice(0, ICONS.length).map((s, i) => {
        const Icon = ICONS[i];
        // 季節トークンを CSS 変数に束ね、アイコン色とホバー時の枠/地のごく薄い差し色に使う。
        const season = seasonVar(i);
        const label = s.label ?? s.text;
        return (
          <button
            key={`${label}:${s.attachment?.node_id ?? ""}`}
            type="button"
            title={label}
            onClick={() => onPick(s)}
            style={{ ["--season" as string]: season, ["--rise-delay" as string]: `${i * 40}ms` }}
            className={cn(
              "shiki-rise group inline-flex max-w-full items-center gap-2 rounded-full border border-border bg-card px-3.5 py-2 text-[13px] text-foreground/80 shadow-xs",
              "transition-[color,background-color,border-color,box-shadow,translate,scale] duration-[var(--duration-fast)] ease-[var(--ease-standard)]",
              "hover:-translate-y-px hover:border-[var(--season)]/40 hover:bg-[var(--season)]/[0.07] hover:text-foreground hover:shadow-sm active:translate-y-0 active:scale-[0.98]",
              "outline-none focus-visible:ring-2 focus-visible:ring-ring",
              i >= 2 && "max-sm:hidden",
            )}
          >
            <Icon
              className="size-4 shrink-0 transition-colors"
              style={{ color: season }}
              aria-hidden
            />
            <span className="min-w-0 truncate">{label}</span>
            {s.meta ? (
              <span className="hidden shrink-0 text-[11.5px] text-muted-foreground sm:inline">
                {s.meta}
              </span>
            ) : null}
          </button>
        );
      })}
    </div>
  );
}
