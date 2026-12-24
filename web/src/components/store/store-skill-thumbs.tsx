"use client";

/// スキルの見本（#1482）: ポスター。見本の台の上に、呼び出しのコマンドを大きく、その下に頼み方の例を 1 つ置く。
///
/// 中身はストアのカタログ（skill-guides.json）の事実だけ。案内の無いスキル（社内で公開したもの）はコマンドだけ。

import type { SkillGuide } from "@/lib/store-api";
import { cn } from "@/lib/utils";
import { splitExample } from "./store-format";
import { THUMB_STAGE } from "./store-thumbs";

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
  const ex = guide?.examples[0] ? splitExample(guide.examples[0]) : null;
  const command = ex?.command ?? `/${name}`;
  return (
    <div
      className={cn(THUMB_STAGE, "flex flex-col justify-end", large ? "gap-3 px-7 pb-6 md:px-10 md:pb-9" : "gap-2 px-7 pb-6")}
      aria-hidden
    >
      <p
        className={cn(
          "truncate font-mono font-semibold leading-none tracking-tight text-foreground/90",
          large ? "text-[30px] md:text-[44px]" : "text-[30px]",
        )}
      >
        {command}
      </p>
      {ex?.body ? (
        <p className={cn("line-clamp-2 leading-snug text-muted-foreground", large ? "text-[14px] md:text-[16px]" : "text-[14px]")}>
          {ex.body}
        </p>
      ) : null}
    </div>
  );
}
