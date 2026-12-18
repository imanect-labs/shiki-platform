"use client";

/// スキルの見本（#1482）: ポスター。分類ごとの季節の色を地に敷き、呼び出しのコマンドを大きく、その下に頼み方の例を
/// 重ねる（1 つ目を濃く、2 つ目以降を薄く）。題の頭の 1 文字を大きく淡く背景に置く。
///
/// 中身はストアのカタログ（skill-guides.json）の事実だけ。案内の無いスキル（社内で公開したもの）は名前だけで描く。

import type { SkillGuide } from "@/lib/store-api";
import { cn } from "@/lib/utils";
import { splitExample } from "./store-format";

type Season = "spring" | "summer" | "autumn" | "winter";

/// 分類 → 季節の色（カタログの分類の語。知らない分類と社内のものは色を敷かない）。
const CATEGORY_SEASON: Record<string, Season> = {
  書く: "spring",
  確かめる: "autumn",
  調べる: "winter",
  考える: "summer",
  つなぐ: "winter",
  作る: "autumn",
};

/// 季節の色ごとの地・文字・背景の字（Tailwind が拾えるように、組み立てずに書き切る）。
const TONE: Record<Season | "plain", { field: string; ink: string; glyph: string }> = {
  spring: {
    field: "bg-season-spring/[0.16]",
    ink: "text-[color-mix(in_oklab,var(--season-spring)_70%,var(--foreground))]",
    glyph: "text-season-spring/25",
  },
  summer: {
    field: "bg-season-summer/[0.16]",
    ink: "text-[color-mix(in_oklab,var(--season-summer)_70%,var(--foreground))]",
    glyph: "text-season-summer/25",
  },
  autumn: {
    field: "bg-season-autumn/[0.16]",
    ink: "text-[color-mix(in_oklab,var(--season-autumn)_70%,var(--foreground))]",
    glyph: "text-season-autumn/25",
  },
  winter: {
    field: "bg-season-winter/[0.16]",
    ink: "text-[color-mix(in_oklab,var(--season-winter)_70%,var(--foreground))]",
    glyph: "text-season-winter/25",
  },
  plain: { field: "bg-muted/45", ink: "text-muted-foreground", glyph: "text-foreground/[0.07]" },
};

/// 頼み方の例を重ねるときの濃さ（1 つ目から順に）。
const EXAMPLE_FADE = ["text-foreground/85", "text-foreground/50", "text-foreground/30"];

export function SkillPosterThumb({
  name,
  guide,
  large = false,
}: {
  name: string;
  guide: SkillGuide | null;
  /// 詳細の上に置く大きな版。
  large?: boolean;
}) {
  const examples = (guide?.examples ?? []).map(splitExample);
  const command = examples.find((e) => e.command)?.command ?? `/${name}`;
  const bodies = examples.map((e) => e.body).filter(Boolean).slice(0, 3);
  const season = guide ? CATEGORY_SEASON[guide.category] : undefined;
  const tone = TONE[season ?? "plain"];
  const glyph = Array.from(guide?.title ?? name.toUpperCase())[0] ?? "";

  return (
    <div className={cn("relative h-full w-full overflow-hidden", tone.field)} aria-hidden>
      <span
        className={cn(
          "pointer-events-none absolute select-none font-bold leading-none",
          large ? "-bottom-[0.18em] right-[0.06em] text-[200px] md:text-[300px]" : "-bottom-[0.2em] -right-[0.04em] text-[176px]",
          tone.glyph,
        )}
      >
        {glyph}
      </span>
      <div className={cn("relative flex h-full flex-col justify-between", large ? "px-6 py-5 md:px-10 md:py-9" : "px-6 py-5")}>
        <p className={cn("font-medium tracking-[0.2em]", large ? "text-[11px] md:text-[13px]" : "text-[11px]", tone.ink)}>
          {guide?.category ?? "社内"}
        </p>
        <div className={cn("min-w-0", large ? "max-w-[86%] md:max-w-[64%]" : "max-w-[86%]")}>
          <p
            className={cn(
              "truncate font-mono font-semibold leading-none tracking-tight text-foreground",
              large ? "text-[30px] md:text-[44px]" : "text-[27px]",
            )}
          >
            {command}
          </p>
          {bodies.length > 0 ? (
            <ul className={cn("space-y-0.5", large ? "mt-3 text-[13px] md:mt-4 md:text-[16px]" : "mt-2.5 text-[12.5px]")}>
              {bodies.map((b, i) => (
                <li key={b} className={cn("truncate leading-snug", EXAMPLE_FADE[i])}>
                  {b}
                </li>
              ))}
            </ul>
          ) : null}
        </div>
      </div>
    </div>
  );
}
