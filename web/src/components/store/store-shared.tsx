"use client";

/// ストアの各欄で共用する部品（#1482）: 欄の見出し・絞り込みのチップ・言葉の一致・読み込みの状態。

import * as React from "react";
import { ArrowRight, Loader2 } from "lucide-react";

import { cn } from "@/lib/utils";

/// 検索語に合うか（空白で区切った語をすべて含む・大文字小文字と全角空白を区別しない）。サーバの
/// `store_catalog::matches_query` と同じ規則（クライアントで絞るスキルとアプリに使う）。
export function matchesQuery(query: string, ...fields: (string | null | undefined)[]): boolean {
  const terms = query
    .replace(/　/g, " ")
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean);
  if (terms.length === 0) return true;
  const hay = fields.filter(Boolean).join("\n").toLowerCase();
  return terms.every((t) => hay.includes(t));
}

/// 欄の見出し（題・ひとこと・右に絞り込み）と、「すべて」の一覧で欄の続きへ移るリンク。
export function SectionHead({
  id,
  title,
  note,
  count,
  onMore,
  children,
}: {
  id: string;
  title: string;
  note: string;
  count?: number;
  /// 「すべて」の一覧で、その種類だけの一覧へ移る。
  onMore?: () => void;
  /// 右に置く絞り込み。
  children?: React.ReactNode;
}) {
  return (
    <div className="mb-3 flex flex-wrap items-end justify-between gap-x-4 gap-y-2">
      <div className="min-w-0">
        <h2 id={id} className="flex items-baseline gap-2 text-[17px] font-semibold tracking-tight">
          {title}
          {count !== undefined ? (
            <span className="text-[13px] font-normal tabular-nums text-muted-foreground">{count} 件</span>
          ) : null}
        </h2>
        <p className="mt-0.5 text-[13px] text-muted-foreground">{note}</p>
      </div>
      <div className="flex flex-wrap items-center gap-1.5">
        {children}
        {onMore ? (
          <button
            type="button"
            onClick={onMore}
            className="inline-flex h-8 items-center gap-1 rounded-full px-2.5 text-[13px] font-medium text-primary outline-none hover:bg-primary/5 focus-visible:ring-2 focus-visible:ring-ring"
          >
            すべて見る
            <ArrowRight className="size-3.5" aria-hidden />
          </button>
        ) : null}
      </div>
    </div>
  );
}

/// 絞り込みのチップ（1 つ選ぶ）。
export function FilterChips<T extends string>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: readonly { value: T; label: string }[];
  value: T;
  onChange: (v: T) => void;
}) {
  return (
    <div role="radiogroup" aria-label={label} className="flex flex-wrap gap-1.5">
      {options.map((o) => {
        const selected = o.value === value;
        return (
          <button
            key={o.value}
            type="button"
            role="radio"
            aria-checked={selected}
            onClick={() => onChange(o.value)}
            className={cn(
              "h-8 rounded-full border px-3 text-[12.5px] outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring",
              selected
                ? "border-primary/25 bg-primary/10 font-semibold text-primary"
                : "border-border bg-card text-foreground/80 hover:bg-accent",
            )}
          >
            {o.label}
          </button>
        );
      })}
    </div>
  );
}

/// 欄の読み込み中。
export function SectionLoading({ rows = 1 }: { rows?: number }) {
  return (
    <div className="flex items-center justify-center gap-2 rounded-xl border border-dashed text-sm text-muted-foreground" style={{ minHeight: rows * 72 }}>
      <Loader2 className="size-4 animate-spin" aria-hidden />
      読み込み中…
    </div>
  );
}

/// 欄に何も無い・合うものが無い。
export function SectionEmpty({ children }: { children: React.ReactNode }) {
  return (
    <p className="rounded-xl border border-dashed px-4 py-6 text-center text-[13px] text-muted-foreground">
      {children}
    </p>
  );
}

/// 欄を読めなかった（空に見せない）。
export function SectionFailed({ what, onRetry }: { what: string; onRetry: () => void }) {
  return (
    <div role="alert" className="flex flex-wrap items-center justify-center gap-3 rounded-xl border border-destructive/30 px-4 py-5 text-[13px]">
      <span>{what}を読み込めませんでした。</span>
      <button
        type="button"
        onClick={onRetry}
        className="rounded-md px-2 py-1 font-medium text-primary outline-none hover:bg-primary/5 focus-visible:ring-2 focus-visible:ring-ring"
      >
        もう一度読み込む
      </button>
    </div>
  );
}

/// 読み込みの状態（読み込み中・失敗・中身）を 1 つにまとめた小さな hook。`deps` が変わったら読み直す。
export function useLoad<T>(load: () => Promise<T>, deps: React.DependencyList) {
  const [state, setState] = React.useState<{ data: T | null; error: boolean }>({ data: null, error: false });
  const [tick, setTick] = React.useState(0);
  React.useEffect(() => {
    let alive = true;
    load()
      .then((data) => alive && setState({ data, error: false }))
      .catch(() => alive && setState((s) => ({ data: s.data, error: true })));
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, tick]);
  const reload = React.useCallback(() => setTick((t) => t + 1), []);
  return { ...state, reload };
}
