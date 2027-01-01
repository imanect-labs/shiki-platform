"use client";

import * as React from "react";

import { cn } from "@/lib/utils";
import { HOME_MODES, type HomeMode } from "@/lib/home-modes";
import { ActiveIndicator } from "@/components/ui/motion-primitives";
import { useRovingSelect } from "./use-roving-select";

/// モードの設定の段（tabpanel）の id。タブの aria-controls から指す。
export const HOME_MODE_PANEL_ID = "home-mode-panel";

export function homeModeTabId(mode: HomeMode): string {
  return `home-mode-tab-${mode}`;
}

const KEYS = HOME_MODES.map((m) => m.key);

/// 選んでいる面（つまみ）の地。ライトは白く、ダークは周りより一段明るくして、どちらも「浮いて」見せる
/// （ダークの card は周りの muted より暗く、そのままだと凹んで見える）。
export const THUMB_SURFACE = "bg-card dark:bg-[color-mix(in_oklch,var(--foreground)_11%,var(--card))]";

/// 危険（全自動）を示す文字色。ライトの destructive は淡い地の上で 4.5:1 に届かないので一段暗くする。
export const DANGER_TEXT = "text-[color-mix(in_oklch,var(--destructive),black_22%)] dark:text-destructive";

/// ホームの入力欄の上に置くモード切替（チャット／社内検索／エージェント／作成・#964）。
/// 選んでいる面（つまみ）が選び直したタブへ滑って移る。選んでいるタブのアイコンはモードの差し色にする。
/// ←→・Home・End で移れる（tablist の作法）。
export function HomeModeTabs({
  value,
  onChange,
  onPicked,
  disabled = false,
}: {
  value: HomeMode;
  onChange: (mode: HomeMode) => void;
  /// ポインタでタブを選んだあとに呼ぶ（入力欄へ移って、そのまま書き始められるようにする）。
  /// ←→ で移るときは呼ばない（フォーカスはタブに残し、続けて矢印で移れるようにする）。
  onPicked?: () => void;
  /// 会話を始めている間は切り替えさせない。
  disabled?: boolean;
}) {
  const roving = useRovingSelect(KEYS, value, onChange);
  // つまみの layoutId は画面の中で一意にする（同じ id の要素どうしの間で動くため）。
  const thumbId = `home-mode-thumb-${React.useId()}`;

  return (
    <div
      role="tablist"
      aria-label="モード"
      // isolate: 文字とアイコンの z-[1] はつまみより前に出すためのもの。ここで閉じないと、入力欄から開く一覧よりも前に出る。
      className="isolate inline-flex max-w-full gap-0.5 rounded-full border border-border/70 bg-muted/70 p-[3px]"
    >
      {HOME_MODES.map((m, i) => {
        const active = m.key === value;
        const Icon = m.icon;
        return (
          <button
            key={m.key}
            ref={roving.ref(i)}
            id={homeModeTabId(m.key)}
            type="button"
            role="tab"
            aria-selected={active}
            aria-controls={HOME_MODE_PANEL_ID}
            tabIndex={roving.tabIndex(i)}
            data-testid={`home-mode-${m.key}`}
            disabled={disabled}
            onClick={(e) => {
              onChange(m.key);
              if (e.detail > 0) onPicked?.();
            }}
            onKeyDown={roving.onKeyDown(i)}
            className={cn(
              "relative inline-flex h-8 items-center gap-1.5 whitespace-nowrap rounded-full px-3 text-[13px] pointer-coarse:h-10 sm:px-3.5",
              "outline-none focus-visible:ring-2 focus-visible:ring-ring",
              "transition-[color,background-color,scale] duration-[var(--duration-normal)] ease-[var(--ease-standard)] enabled:active:scale-[0.96]",
              "disabled:cursor-default",
              active
                ? "font-medium text-foreground"
                : "text-foreground/60 enabled:hover:bg-foreground/[0.045] enabled:hover:text-foreground",
            )}
          >
            {active ? (
              <ActiveIndicator
                layoutId={thumbId}
                className={cn(
                  "absolute inset-0 rounded-full shadow-[0_1px_2px_rgb(0_0_0/0.06),0_1px_6px_-1px_rgb(0_0_0/0.08)] ring-1 ring-border/80",
                  THUMB_SURFACE,
                )}
              />
            ) : null}
            <Icon
              className="relative z-[1] hidden size-[15px] transition-colors duration-[var(--duration-normal)] sm:block"
              style={active ? { color: m.accent } : undefined}
              aria-hidden
            />
            <span className="relative z-[1]">{m.label}</span>
          </button>
        );
      })}
    </div>
  );
}
