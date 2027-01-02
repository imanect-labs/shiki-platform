// 範囲を選んでいる間、地図の下端に出す帯（中心・半径・「この範囲で聞く」）。
"use client";

import * as React from "react";
import { Crosshair, MessageSquareText, X } from "lucide-react";

import { MAX_RADIUS_M, MIN_RADIUS_M, RADIUS_PRESETS_M, radiusLabel, validRadius, type MapArea } from "@/lib/map-area";
import { cn } from "@/lib/utils";

export function MapAreaBar({
  area,
  radius,
  onRadius,
  onUseCenter,
  onAsk,
  onCancel,
}: {
  /// 選んだ範囲（中心をまだ決めていなければ null）。
  area: MapArea | null;
  radius: number;
  onRadius: (radius: number) => void;
  /// 地図の真ん中を中心にする（キーボードだけでも選べるように）。
  onUseCenter: () => void;
  onAsk: () => void;
  onCancel: () => void;
}) {
  // 打っている途中の値（範囲の外・空）は円に使わず、欄にだけ残す。
  const [text, setText] = React.useState(String(radius));
  React.useEffect(() => setText(String(radius)), [radius]);
  const applyText = (raw: string) => {
    // 日本語入力の全角の数字も受ける。数字でない字や長すぎる桁は、黙って削ると別の半径になるので、残して誤りにする。
    const next = raw.normalize("NFKC").trim();
    setText(next);
    const value = typedRadius(next);
    if (value !== null) onRadius(value);
  };
  const bad = typedRadius(text) === null;
  const errorId = React.useId();
  return (
    <div
      role="group"
      aria-label="地図の範囲"
      data-testid="basemap-area-bar"
      className="mx-3 rounded-2xl bg-background/95 p-3 shadow-[0_6px_24px_rgba(0,0,0,0.16)] ring-1 ring-black/5 backdrop-blur-xl sm:mx-auto sm:w-[34rem] sm:max-w-[calc(100%-1.5rem)] dark:ring-white/10"
      onKeyDown={(e) => {
        if (e.key !== "Escape" || e.nativeEvent.isComposing) return;
        e.stopPropagation();
        onCancel();
      }}
    >
      <div className="flex items-center gap-2">
        <p className="min-w-0 flex-1 truncate text-[13px] font-medium text-foreground" aria-live="polite">
          {area ? (
            <>
              中心 <span className="tabular-nums">{area.lat.toFixed(6)}, {area.lng.toFixed(6)}</span>
            </>
          ) : (
            "地図を押して中心を決めてください"
          )}
        </p>
        <button type="button" onClick={onUseCenter} className={cn(CHIP, "flex items-center gap-1")}>
          <Crosshair className="size-3.5" aria-hidden />
          画面の中央
        </button>
        <button
          type="button"
          onClick={onCancel}
          aria-label="範囲の選択をやめる"
          title="範囲の選択をやめる"
          className="flex size-7 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-foreground/5 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <X className="size-4" />
        </button>
      </div>
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        <span className="text-[12px] text-muted-foreground">半径</span>
        {RADIUS_PRESETS_M.map((r) => (
          <button
            key={r}
            type="button"
            aria-pressed={radius === r && !bad}
            onClick={() => {
              setText(String(r));
              onRadius(r);
            }}
            className={cn(CHIP, radius === r && !bad && "bg-foreground text-background hover:bg-foreground hover:text-background")}
          >
            {radiusLabel(r)}
          </button>
        ))}
        <label className="flex items-center gap-1 text-[12px] text-muted-foreground">
          <input
            type="text"
            inputMode="numeric"
            aria-label="半径（メートル）"
            aria-invalid={bad}
            aria-describedby={bad ? errorId : undefined}
            value={text}
            onChange={(e) => {
              // 変換中に値を書き換えると、未確定の文字が二重に入る。確定してから半角の数字にする。
              if ((e.nativeEvent as InputEvent).isComposing) setText(e.target.value);
              else applyText(e.target.value);
            }}
            onCompositionEnd={(e) => applyText(e.currentTarget.value)}
            className="h-7 w-[4.5rem] rounded-full border border-border bg-background px-2.5 text-right text-[12px] tabular-nums text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring aria-[invalid=true]:border-destructive"
          />
          m
        </label>
        <button
          type="button"
          onClick={onAsk}
          disabled={!area || bad}
          className="ml-auto flex h-8 items-center gap-1.5 rounded-full bg-primary px-3.5 text-[13px] font-semibold text-primary-foreground transition-opacity hover:opacity-90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 disabled:opacity-40"
        >
          <MessageSquareText className="size-4" aria-hidden />
          この範囲で聞く
        </button>
      </div>
      {bad ? (
        <p id={errorId} className="mt-1.5 text-[11.5px] text-destructive">
          半径は {MIN_RADIUS_M} m から {radiusLabel(MAX_RADIUS_M)} までの整数で入れてください
        </p>
      ) : null}
    </div>
  );
}

/// 欄の文字を半径として読む。10 進の整数で範囲の中でなければ null（小数・負・指数の書き方は受けない）。
function typedRadius(text: string): number | null {
  const s = text.normalize("NFKC").trim();
  return /^\d+$/.test(s) && validRadius(Number(s)) ? Number(s) : null;
}

const CHIP =
  "h-7 shrink-0 rounded-full border border-border bg-background px-2.5 text-[12px] font-medium tabular-nums text-foreground/80 transition-colors " +
  "hover:bg-secondary hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring";
