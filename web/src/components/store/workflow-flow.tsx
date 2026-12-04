/// ワークフローの流れの見せ方（#1482）。一覧は 1 行に起動 → 手順 → できるもの、詳細は縦の線でつないだ手順。
///
/// 色や絵で飾らず、線と番号と文字の太さだけで順番を見せる。

import { ArrowRight } from "lucide-react";

import { cn } from "@/lib/utils";

/// 一覧の 1 行の流れ: 起動・手順を細い線でつなぎ、最後に矢印とできるもの。幅が足りなければ折り返す。
export function FlowLine({ trigger, steps, result }: { trigger: string; steps: string[]; result: string }) {
  return (
    <ol aria-label="流れ" className="flex flex-wrap items-center gap-x-2 gap-y-1 text-[12.5px] leading-5 text-muted-foreground">
      <li className="text-foreground/80">{trigger}</li>
      {steps.map((s, i) => (
        <li key={`${i}-${s}`} className="flex items-center gap-2">
          <span aria-hidden className="h-px w-3 bg-foreground/25" />
          <span>{s}</span>
        </li>
      ))}
      <li className="flex items-center gap-1.5">
        <ArrowRight aria-hidden className="ml-0.5 size-3.5 text-foreground/40" />
        <span className="sr-only">できるもの: </span>
        <span className="font-medium text-foreground">{result}</span>
      </li>
    </ol>
  );
}

/// 詳細の流れ: 起動から手順を番号つきの縦の線でつなぎ、下にできるものを置く。
export function FlowRail({ trigger, steps, result }: { trigger: string; steps: string[]; result: string }) {
  const rows: { mark: string; label: string; text: string; last?: boolean }[] = [
    { mark: "", label: "起動", text: trigger },
    ...steps.map((s, i) => ({ mark: String(i + 1), label: `手順 ${i + 1}`, text: s })),
    { mark: "", label: "できるもの", text: result, last: true },
  ];
  return (
    <ol aria-label="流れ" className="flex flex-col">
      {rows.map((r, i) => (
        <li key={`${i}-${r.text}`} className="relative grid grid-cols-[2rem_minmax(0,1fr)] gap-4">
          {i < rows.length - 1 ? (
            <span aria-hidden className="absolute bottom-0 left-4 top-8 w-px -translate-x-1/2 bg-border" />
          ) : null}
          <span
            aria-hidden
            className={cn(
              "relative flex size-8 items-center justify-center rounded-full border bg-background text-[12px] tabular-nums",
              r.mark ? "text-muted-foreground" : "border-foreground/70",
            )}
          >
            {r.mark ? r.mark : <span className={cn("block size-2.5 border border-foreground/70", r.last ? "rounded-[2px]" : "rotate-45")} />}
          </span>
          <div className={cn("min-w-0 pt-1", r.last ? "pb-0" : "pb-6")}>
            <p className="text-[11.5px] text-muted-foreground">{r.label}</p>
            <p className={cn("mt-0.5 text-[15px] leading-snug", (r.last || !r.mark) && "font-medium")}>{r.text}</p>
          </div>
        </li>
      ))}
    </ol>
  );
}
