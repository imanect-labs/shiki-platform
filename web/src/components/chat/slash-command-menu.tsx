"use client";

/// スラッシュコマンドの補完メニュー（issue #387）。
///
/// 入力欄の先頭で `/` を打つと出る。↑↓ で移動・Enter/Tab で確定・Esc で閉じる。
/// 候補は `GET /skills/catalog`（モデルが見ているカタログと同一の源）由来で、
/// コマンド宣言つきは `/<コマンド>`、宣言の無いスキルはスキル名で並ぶ（後者は `/` の後に打った語を
/// スキル名で探す。打ち込みでは呼べず、補完から選ぶ）。
///
/// 見た目は既存のドロップダウン（`components/ui/dropdown-menu`）の作法に合わせる:
/// 選択は塗り（`bg-accent`）で示し、`border-primary` の枠は使わない。

import * as React from "react";

import { Minimize2, Sparkles } from "lucide-react";

import { cn } from "@/lib/utils";
import { revealInScrollContainer } from "@/lib/reveal-in-scroll-container";
import { commandLabel, type SlashSuggestion } from "@/lib/slash-command";
import { UndeclaredBadge } from "./skill-browser";

/// listbox / option の DOM id（textarea の aria-controls / aria-activedescendant と対にする）。
export const SLASH_LISTBOX_ID = "slash-command-listbox";
export function slashOptionId(index: number): string {
  return `slash-command-option-${index}`;
}

export function SlashCommandMenu({
  suggestions,
  activeIndex,
  onPick,
  onHover,
}: {
  suggestions: SlashSuggestion[];
  activeIndex: number;
  onPick: (s: SlashSuggestion) => void;
  onHover: (index: number) => void;
}) {
  const listRef = React.useRef<HTMLDivElement | null>(null);

  // キーボード移動でアクティブ項目が隠れないよう追従させる。
  React.useEffect(() => {
    const list = listRef.current;
    const el = list?.querySelector<HTMLElement>(`[data-index="${activeIndex}"]`);
    if (list && el) revealInScrollContainer(list, el);
  }, [activeIndex]);

  if (suggestions.length === 0) return null;

  return (
    <div
      ref={listRef}
      id={SLASH_LISTBOX_ID}
      role="listbox"
      aria-label="スキルコマンド"
      data-testid="slash-command-menu"
      className={cn(
        "absolute bottom-full left-0 z-50 mb-2 max-h-72 w-full max-w-lg overflow-y-auto overscroll-contain",
        "rounded-xl border border-border/60 bg-popover p-1.5 shadow-md",
      )}
    >
      {suggestions.map((s, i) => (
        <button
          key={s.key}
          id={slashOptionId(i)}
          type="button"
          role="option"
          aria-selected={i === activeIndex}
          data-index={i}
          data-testid="slash-command-option"
          onMouseEnter={() => onHover(i)}
          // 押した時点では入力欄のフォーカスだけを保つ。候補の外で離したら確定しない。
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => onPick(s)}
          className={cn(
            "flex w-full items-start gap-2.5 rounded-lg px-2.5 py-2 text-left pointer-coarse:py-2.5",
            "transition-colors duration-[var(--duration-fast)] ease-[var(--ease-standard)]",
            i === activeIndex ? "bg-accent" : "hover:bg-accent/50",
          )}
        >
          {s.builtin ? (
            <Minimize2 className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" aria-hidden />
          ) : (
            <Sparkles className="mt-0.5 size-3.5 shrink-0 text-primary" aria-hidden />
          )}
          <span className="min-w-0 flex-1">
            <span className="flex min-w-0 items-baseline gap-1.5">
              <span className="truncate text-sm font-medium text-foreground">{commandLabel(s)}</span>
              {s.token ? (
                <span className="shrink-0 text-[11px] text-muted-foreground">{s.skillName}</span>
              ) : (
                <UndeclaredBadge />
              )}
            </span>
            <span className="mt-0.5 block line-clamp-2 text-[12px] leading-relaxed text-muted-foreground">
              {s.summary}
            </span>
          </span>
        </button>
      ))}
    </div>
  );
}
