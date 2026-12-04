"use client";

/// ストアの各欄・詳細で共用する部品（#1482）: 欄の見出し・並びの行・読み込みの状態・言葉の一致・詳細の枠。
///
/// 見た目は既存の一覧（ドライブの表）に合わせる: 外枠の箱で囲まず、罫線で行を区切る。行の左に色の付いた
/// アイコンを置かない。状態は素の文字か小さなボタンで出す。作り物の見本（灰色の棒で埋めた画面など）は描かず、
/// 中身の事実（列・定期実行・使うツール）を文字で見せる。どの行にも同じ言葉（「公式」「利用可」）は繰り返さない。

import * as React from "react";

import { Button } from "@/components/ui/button";
import Link from "next/link";
import { ChevronLeft, Loader2, type LucideIcon } from "lucide-react";

import { cn } from "@/lib/utils";
import { seasonAccentStyle } from "@/lib/season";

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

/// 提供元の表示（imanect が同梱したものは「公式」）。
export function publisherLabel(publisher: string): string {
  return publisher === "imanect" ? "公式" : publisher;
}

/// 欄の見出し（題・件数・右に絞り込みか「すべて表示」）。
export function SectionHead({
  id,
  title,
  count,
  onMore,
  children,
}: {
  id: string;
  title: string;
  count?: number;
  /// 「すべて」の一覧で、その種類だけの一覧へ移る。
  onMore?: () => void;
  /// 右に置く絞り込み。
  children?: React.ReactNode;
}) {
  return (
    <div className="mb-3 flex flex-wrap items-end justify-between gap-x-3 gap-y-2 px-1">
      <h2 id={id} className="flex items-baseline gap-2 text-[15px] font-semibold tracking-[-0.01em]">
        {title}
        {count !== undefined ? (
          <span className="text-[12.5px] font-normal tabular-nums text-muted-foreground">{count} 件</span>
        ) : null}
      </h2>
      {children}
      {onMore ? (
        <button
          type="button"
          onClick={onMore}
          className="rounded text-xs text-muted-foreground underline-offset-4 outline-none hover:text-foreground hover:underline focus-visible:ring-2 focus-visible:ring-ring"
        >
          すべて表示
        </button>
      ) : null}
    </div>
  );
}

/// シキの面（設定・ホームと同じ角の大きい面・行の間は控えめな荒い破線）。
export const SURFACE = "rule-soft overflow-hidden rounded-2xl border bg-card shadow-xs";
/// 面の中の 1 行の区切り（先頭の行には線を引かない）。
export const SURFACE_ROW = "shiki-dash-top first:bg-none";

/// ワークフロー・スキル・アプリの並び（面の中に行を並べる）。テンプレートだけは見た目が中身なので、
/// 別の格子（見本の縮小）で並べる。
export function EntryList({ label, children, testId }: { label: string; children: React.ReactNode; testId?: string }) {
  return (
    <ul aria-label={label} data-testid={testId} className={SURFACE}>
      {children}
    </ul>
  );
}

/// 並びの 1 行（設定の一覧の行と同じ形）: 左にアイコンの台（触れると四季の差し色で灯る）、題と短い事実・説明・
/// 中身の事実、右端に操作。PC では右に見本（ワークフローのブロック）を置き、狭い幅では説明の下に回す。行の
/// どこを押しても詳細へ移る（題のリンクを行に広げる）。操作はリンクの外に置く。
export function StoreEntry({
  href,
  icon: Icon,
  season,
  title,
  aside,
  description,
  children,
  action,
  media,
  testId,
}: {
  href: string;
  icon: LucideIcon;
  /// 差し色の季節（並びの順で巡回させる）。
  season: number;
  title: string;
  /// 題の横に添える短い事実（呼び出しのコマンド・版など）。
  aside?: React.ReactNode;
  description?: string | null;
  /// 説明の下の中身（`EntryFacts` など）。
  children?: React.ReactNode;
  action?: React.ReactNode;
  media?: React.ReactNode;
  testId?: string;
}) {
  return (
    <li
      data-testid={testId}
      style={seasonAccentStyle(season)}
      className={cn(
        SURFACE_ROW,
        "group/row relative flex min-w-0 flex-col gap-4 px-4 py-4 transition-colors duration-fast hover:bg-accent/40 sm:px-5 lg:flex-row lg:items-start lg:gap-8",
      )}
    >
      <div className="flex min-w-0 flex-1 gap-3.5">
        <span
          aria-hidden
          className="flex size-10 shrink-0 items-center justify-center rounded-xl border bg-background text-foreground/70 transition-colors duration-fast group-hover/row:border-[var(--season)]/45 group-hover/row:bg-[var(--season)]/[0.08] group-hover/row:text-[var(--season)]"
        >
          <Icon className="size-[18px]" />
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex items-start justify-between gap-3">
            <p className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5 pt-0.5">
              <Link
                href={href}
                className="text-[13.5px] font-medium outline-none after:absolute after:inset-0 after:content-[''] focus-visible:after:ring-2 focus-visible:after:ring-inset focus-visible:after:ring-ring"
              >
                {title}
              </Link>
              {aside ? <span className="text-xs text-muted-foreground">{aside}</span> : null}
            </p>
            {action ? <div className="relative z-10 flex shrink-0 items-center gap-2">{action}</div> : null}
          </div>
          {description ? (
            <p className="mt-0.5 line-clamp-2 text-[12.5px] leading-relaxed text-muted-foreground">{description}</p>
          ) : null}
          {children ? <div className="mt-2.5">{children}</div> : null}
        </div>
      </div>
      {media ? <div className="min-w-0 shrink-0 lg:w-[44%]">{media}</div> : null}
    </li>
  );
}

/// 行の中身の事実（項目と値の小さな表）。値は 1 行で切る（全部は詳細で見る）。
export function EntryFacts({ items }: { items: [string, React.ReactNode][] }) {
  if (items.length === 0) return null;
  return (
    <dl className="grid grid-cols-[4rem_minmax(0,1fr)] gap-x-3 gap-y-1 text-xs">
      {items.map(([k, v]) => (
        <React.Fragment key={k}>
          <dt className="text-muted-foreground">{k}</dt>
          <dd className="min-w-0 truncate text-foreground/80">{v}</dd>
        </React.Fragment>
      ))}
    </dl>
  );
}

export type FacetOption = { value: string; label: string; count?: number };
export type FacetGroup = {
  /// 見出し（読み上げにも使う）。
  title: string;
  options: FacetOption[];
  value: string;
  onChange: (v: string) => void;
};

/// 種類のページの左の絞り込み（分類・状態など・件数つき）。狭い幅は横に流れる選択肢の列にする。
/// 数が増えても見出しと件数で全体が見え、選ぶと右の並びが絞られる。
/// 出す見出し（「すべて」のほかに選べる値が 1 つしか無い見出しは、絞っても変わらないので出さない）。
function shownGroups(groups: FacetGroup[]): FacetGroup[] {
  return groups.filter((g) => g.options.length > 2 || g.value !== "all");
}

export function FacetRail({ groups }: { groups: FacetGroup[] }) {
  const shown = shownGroups(groups);
  if (shown.length === 0) return null;
  return (
    <nav aria-label="絞り込み" className="flex flex-col gap-3 md:sticky md:top-4 md:gap-7 md:self-start">
      {shown.map((g) => (
        <div key={g.title} role="radiogroup" aria-label={g.title}>
          <p className="mb-1.5 hidden px-2.5 text-[11px] font-semibold uppercase tracking-[0.08em] text-muted-foreground/70 md:block">
            {g.title}
          </p>
          <div className="-mx-4 flex gap-1.5 overflow-x-auto px-4 scrollbar-none md:mx-0 md:flex-col md:gap-0.5 md:overflow-visible md:px-0">
            <span aria-hidden className="flex shrink-0 items-center pr-1 text-[12px] text-muted-foreground md:hidden">
              {g.title}
            </span>
            {g.options.map((o) => {
              const on = o.value === g.value;
              return (
                <button
                  key={o.value}
                  type="button"
                  role="radio"
                  aria-checked={on}
                  onClick={() => g.onChange(o.value)}
                  className={cn(
                    "flex h-8 shrink-0 items-center justify-between gap-3 rounded-full px-3 text-[13px] outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring md:w-full md:rounded-lg md:px-2.5",
                    on
                      ? "bg-card font-medium text-foreground shadow-xs ring-1 ring-border"
                      : "bg-muted text-foreground/65 hover:text-foreground md:bg-transparent md:hover:bg-accent/60",
                  )}
                >
                  <span className="truncate">{o.label}</span>
                  {o.count !== undefined ? (
                    <span className="text-[11.5px] tabular-nums text-muted-foreground">
                      {o.count}
                    </span>
                  ) : null}
                </button>
              );
            })}
          </div>
        </div>
      ))}
    </nav>
  );
}

/// 絞り込みの選択肢（先頭に「すべて」・値ごとの件数・出てきた順）。選んでいる値が今の件数で 0 になっても
/// 選択肢から消さない（何で絞っているかが見えなくならないように）。
export function facetOptions<T>(
  items: T[],
  key: (t: T) => string,
  selected: string,
  label: (k: string) => string = (k) => k,
): FacetOption[] {
  const counts = new Map<string, number>();
  for (const it of items) {
    const k = key(it);
    counts.set(k, (counts.get(k) ?? 0) + 1);
  }
  if (selected !== "all" && !counts.has(selected)) counts.set(selected, 0);
  return [
    { value: "all", label: "すべて", count: items.length },
    ...[...counts].map(([k, n]) => ({ value: k, label: label(k), count: n })),
  ];
}

/// 「すべて」の一覧の 1 欄（見出し・すべて表示・先頭のいくつか）か、種類のページ（左の絞り込み・件数と並べ替え・
/// 並びとさらに表示）。どちらでも欄は `section` で、見出しは種類のページでは読み上げにだけ出す。
export function KindSection({
  id,
  title,
  testId,
  overview,
  count,
  onMore,
  facets,
  total,
  sort,
  children,
}: {
  id: string;
  title: string;
  testId: string;
  /// 「すべて」の一覧の 1 欄として出すか。
  overview: boolean;
  /// 検索中に見出しに添える数。
  count?: number;
  onMore?: () => void;
  /// 種類のページの左の絞り込み。
  facets: FacetGroup[];
  total: number | null;
  sort?: React.ReactNode;
  children: React.ReactNode;
}) {
  if (overview) {
    return (
      <section aria-labelledby={id} data-testid={testId}>
        <SectionHead id={id} title={title} count={count} onMore={onMore} />
        {children}
      </section>
    );
  }
  return (
    <section aria-labelledby={id} data-testid={testId}>
      <h2 id={id} className="sr-only">
        {title}
      </h2>
      <FacetLayout facets={facets} total={total} sort={sort}>
        {children}
      </FacetLayout>
    </section>
  );
}

/// 種類のページの枠: 左に絞り込み、右に件数・並べ替えと並び。絞り込める見出しが無ければ並びを全幅にする。
export function FacetLayout({
  facets,
  total,
  sort,
  children,
}: {
  facets: FacetGroup[];
  /// 絞り込んだ後の件数。
  total: number | null;
  sort?: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <div
      className={cn(
        "flex flex-col gap-5",
        shownGroups(facets).length > 0 && "md:grid md:grid-cols-[12rem_minmax(0,1fr)] md:gap-10",
      )}
    >
      <FacetRail groups={facets} />
      <div className="min-w-0">
        <div className="mb-3 flex min-h-8 items-center justify-between gap-3 px-1">
          <p className="text-[12.5px] tabular-nums text-muted-foreground" role="status">
            {total === null ? "" : `${total} 件`}
          </p>
          {sort}
        </div>
        {children}
      </div>
    </div>
  );
}

/// 並べ替えの選択（小さな select）。
export function SortSelect<T extends string>({
  value,
  options,
  onChange,
}: {
  value: T;
  options: { value: T; label: string }[];
  onChange: (v: T) => void;
}) {
  return (
    <label className="flex items-center gap-2 text-xs text-muted-foreground">
      <span className="sr-only md:not-sr-only">並び順</span>
      <select
        value={value}
        onChange={(e) => onChange(e.target.value as T)}
        className="h-8 rounded-lg border bg-card px-2 text-[13px] text-foreground shadow-xs outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        {options.map((o) => (
          <option key={o.value} value={o.value}>
            {o.label}
          </option>
        ))}
      </select>
    </label>
  );
}

/// 一度に並べる数（「さらに表示」で足す）。
export const PAGE_SIZE = 24;

/// 先頭から `shown` 件を並べ、残りがあれば「さらに表示」で足す。絞り込みが変わったら先頭に戻す。
export function usePaged<T>(items: T[], resetKey: string): { visible: T[]; rest: number; more: () => void } {
  const [shown, setShown] = React.useState(PAGE_SIZE);
  const [key, setKey] = React.useState(resetKey);
  if (key !== resetKey) {
    setKey(resetKey);
    setShown(PAGE_SIZE);
  }
  return {
    visible: items.slice(0, shown),
    rest: Math.max(0, items.length - shown),
    more: () => setShown((n) => n + PAGE_SIZE),
  };
}

export function ShowMore({ rest, onMore }: { rest: number; onMore: () => void }) {
  if (rest <= 0) return null;
  return (
    <div className="mt-10 flex justify-center">
      <Button variant="outline" onClick={onMore} data-testid="store-show-more">
        さらに表示（残り {rest} 件）
      </Button>
    </div>
  );
}

/// 欄の読み込み中。
export function SectionLoading() {
  return (
    <p className={cn(SURFACE, "flex items-center justify-center gap-2 px-5 py-7 text-[13px] text-muted-foreground")}>
      <Loader2 className="size-4 animate-spin" aria-hidden />
      読み込み中…
    </p>
  );
}

/// 欄に何も無い・合うものが無い。
export function SectionEmpty({ children }: { children: React.ReactNode }) {
  return <p className={cn(SURFACE, "px-5 py-7 text-center text-[13px] text-muted-foreground")}>{children}</p>;
}

/// 欄を読めなかった（空に見せない）。
export function SectionFailed({ what, onRetry }: { what: string; onRetry: () => void }) {
  return (
    <div
      role="alert"
      data-testid="list-load-failed"
      className={cn(SURFACE, "flex flex-wrap items-center justify-between gap-3 px-5 py-4 text-[13px]")}
    >
      <span>{what}を読み込めませんでした。</span>
      <Button variant="outline" size="sm" onClick={onRetry}>
        もう一度読み込む
      </Button>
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

/// 詳細ページの枠（テンプレートの詳細と同じ 2 列）: 左に中身（見本・流れ・節）、右に題・事実の 1 行・説明・
/// 主操作・事実の表。狭い幅では題と操作が先に来る。
export function DetailShell({
  backHref,
  title,
  facts,
  description,
  actions,
  aside,
  children,
}: {
  backHref: string;
  title: string;
  facts?: React.ReactNode;
  description?: React.ReactNode;
  actions?: React.ReactNode;
  /// 主操作の下に置くもの（事実の表・注意書き）。
  aside?: React.ReactNode;
  children?: React.ReactNode;
}) {
  return (
    <div className="mx-auto w-full max-w-6xl px-4 pb-12 pt-1 md:px-8 md:py-8">
      <Link
        href={backHref}
        className="-ml-1.5 mb-4 inline-flex items-center gap-0.5 rounded-md px-1.5 py-1 text-[13px] text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
      >
        <ChevronLeft className="size-4" aria-hidden />
        ストア
      </Link>
      {/* PC は左に中身・右に題と操作と事実。狭い幅は題と操作 → 中身 → 事実の順に縦に並べる。 */}
      <div className="grid gap-8 lg:grid-cols-[minmax(0,1fr)_300px] lg:grid-rows-[auto_1fr] lg:gap-x-12 lg:gap-y-6">
        <div className="flex flex-col gap-6 lg:col-start-2 lg:row-start-1">
          <div>
            <h1 className="text-[26px] font-bold leading-tight tracking-[-0.02em]">{title}</h1>
            {facts ? <p className="mt-1 text-[12.5px] text-muted-foreground">{facts}</p> : null}
            {description ? <div className="mt-3 text-[13.5px] leading-relaxed text-foreground/85">{description}</div> : null}
          </div>
          {actions ? <div className="flex flex-wrap items-center gap-2 [&>a]:flex-1 [&>button]:flex-1">{actions}</div> : null}
        </div>
        <div className="flex min-w-0 flex-col gap-9 lg:col-start-1 lg:row-span-2 lg:row-start-1">{children}</div>
        {aside ? <div className="flex flex-col gap-6 lg:col-start-2 lg:row-start-2 lg:self-start">{aside}</div> : null}
      </div>
    </div>
  );
}

/// 詳細の右の列の事実の表（項目と値）。
export function FactList({ items }: { items: [string, React.ReactNode][] }) {
  return (
    <dl className={cn(SURFACE, "text-[13px]")}>
      {items.map(([k, v]) => (
        <div key={k} className={cn(SURFACE_ROW, "flex justify-between gap-4 px-4 py-2.5")}>
          <dt className="shrink-0 text-muted-foreground">{k}</dt>
          <dd className="min-w-0 text-right">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

/// 右の列の注意書き。
export function AsideNote({ children }: { children: React.ReactNode }) {
  return <p className="px-1 text-[12.5px] leading-relaxed text-muted-foreground">{children}</p>;
}

/// 詳細ページの節（小見出し＋中身）。
/// 見出しは面の外に置き、面の中は行だけにする（設定の画面と同じ）。`bare` は面に入れない中身（見本の
/// キャンバスなど、それ自体が枠を持つもの）。
export function DetailSection({
  title,
  description,
  bare = false,
  children,
}: {
  title: string;
  description?: React.ReactNode;
  bare?: boolean;
  children: React.ReactNode;
}) {
  const id = React.useId();
  return (
    <section aria-labelledby={id} className="flex flex-col gap-3">
      <div className="px-1">
        <h2 id={id} className="text-[15px] font-semibold tracking-[-0.01em]">
          {title}
        </h2>
        {description ? (
          <p className="mt-0.5 text-[12.5px] leading-relaxed text-muted-foreground">{description}</p>
        ) : null}
      </div>
      <div className={cn("text-[13.5px] leading-relaxed", !bare && SURFACE)}>{children}</div>
    </section>
  );
}

/// 面の中の 1 行（左に項目・右に値。`mono` の値は等幅で控えめに）。
export function SurfaceRow({ label, children }: { label: React.ReactNode; children?: React.ReactNode }) {
  return (
    <div className={cn(SURFACE_ROW, "flex flex-col gap-1 px-5 py-3 sm:flex-row sm:items-baseline sm:justify-between sm:gap-6")}>
      <div className="min-w-0">{label}</div>
      {children !== undefined ? <div className="min-w-0 text-xs text-muted-foreground sm:text-right">{children}</div> : null}
    </div>
  );
}

/// 詳細ページの読み込み中・失敗。
export function DetailLoading() {
  return (
    <div className="flex items-center justify-center gap-2 py-24 text-sm text-muted-foreground">
      <Loader2 className="size-4 animate-spin" aria-hidden />
      読み込み中…
    </div>
  );
}

export function DetailMissing({ what, backHref }: { what: string; backHref: string }) {
  return (
    <div className="mx-auto max-w-3xl px-4 py-16 text-center md:px-8">
      <p className="text-sm font-medium">{what}を開けませんでした</p>
      <p className="mt-1 text-[13px] text-muted-foreground">見つからないか、読み込みに失敗しました。</p>
      <Link href={backHref} className="mt-4 inline-block text-[13px] font-medium text-primary hover:underline">
        ストアに戻る
      </Link>
    </div>
  );
}
