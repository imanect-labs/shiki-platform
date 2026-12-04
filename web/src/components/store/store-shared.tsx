"use client";

/// ストアの各欄・詳細で共用する部品（#1482）: 欄の見出し・一覧の行・読み込みの状態・言葉の一致・詳細の枠。
///
/// 見た目は既存の一覧（ドライブの表）に合わせる: 外枠の箱で囲まず、罫線で行を区切る。行の左に色の付いた
/// アイコンを置かない。状態は素の文字か小さなボタンで出す。

import * as React from "react";

import { Button } from "@/components/ui/button";
import Link from "next/link";
import { ChevronLeft, Loader2 } from "lucide-react";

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
    <div className="mb-2 flex min-h-9 flex-wrap items-center justify-between gap-x-4 gap-y-2">
      <h2 id={id} className="flex items-baseline gap-2 text-[15px] font-semibold">
        {title}
        {count !== undefined ? (
          <span className="text-[13px] font-normal tabular-nums text-muted-foreground">{count}</span>
        ) : null}
      </h2>
      {children}
      {onMore ? (
        <button
          type="button"
          onClick={onMore}
          className="rounded-md px-1.5 py-1 text-[13px] text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
        >
          すべて表示
        </button>
      ) : null}
    </div>
  );
}

/// 罫線で区切った一覧（外枠なし・先頭にも罫線）。
export function StoreList({ label, children, testId }: { label: string; children: React.ReactNode; testId?: string }) {
  return (
    <ul aria-label={label} data-testid={testId} className="divide-y border-y">
      {children}
    </ul>
  );
}

/// 一覧の 1 行。左に題と 1 行の説明（と中身の抜き出し）、右に事実（muted）と操作。行全体が詳細へのリンク。
/// 操作（ボタン）は行のリンクの外に置く（リンクの中にボタンを入れない）。
export function StoreRow({
  href,
  title,
  description,
  detail,
  facts,
  action,
  testId,
}: {
  href: string;
  title: string;
  description?: string | null;
  /// 説明の下に置く中身の抜き出し（ワークフローの流れ・スキルの頼み方など）。
  detail?: React.ReactNode;
  /// 右に寄せる事実（起動・提供元など）。狭い幅では説明の下に回る。
  facts?: React.ReactNode;
  /// 右端の操作（追加・申請など）。
  action?: React.ReactNode;
  testId?: string;
}) {
  return (
    <li data-testid={testId} className={cn("group/row relative flex gap-3", detail ? "items-start" : "items-center")}>
      <Link
        href={href}
        className={cn(
          "flex min-w-0 flex-1 flex-col gap-0.5 pr-2 outline-none after:absolute after:inset-0 after:content-[''] focus-visible:after:rounded-md focus-visible:after:ring-2 focus-visible:after:ring-inset focus-visible:after:ring-ring md:flex-row md:gap-6",
          detail ? "py-4 md:items-start" : "py-3 md:items-center",
        )}
      >
        <div className="min-w-0 flex-1">
          <span className="block truncate text-sm font-medium group-hover/row:underline group-hover/row:decoration-muted-foreground/50 group-hover/row:underline-offset-4">
            {title}
          </span>
          {description ? (
            <span className="mt-0.5 block truncate text-[13px] text-muted-foreground">{description}</span>
          ) : null}
          {detail ? <div className="mt-2.5">{detail}</div> : null}
        </div>
        {facts ? (
          <span
            className={cn(
              "flex shrink-0 flex-wrap items-center gap-x-3 text-[12.5px] text-muted-foreground md:justify-end",
              detail && "md:pt-0.5",
            )}
          >
            {facts}
          </span>
        ) : null}
      </Link>
      {action ? (
        <span className={cn("relative z-10 flex shrink-0 items-center gap-1", detail && "pt-4")}>{action}</span>
      ) : null}
    </li>
  );
}

/// 見本つきのタイル（テンプレートと同じ並び: 見本・題・説明 2 行・事実と操作）。見本に細い枠だけを付け、タイルは
/// 箱で囲まない。題と見本がリンク、操作（追加・申請）はリンクの外に置く。
export function StoreTile({
  href,
  thumb,
  title,
  description,
  meta,
  action,
  testId,
  wide = false,
}: {
  href: string;
  thumb: React.ReactNode;
  title: string;
  description?: string | null;
  meta?: React.ReactNode;
  action?: React.ReactNode;
  testId?: string;
  /// 見本の縦横比（横に長い流れを描くワークフローは 2:1）。
  wide?: boolean;
}) {
  return (
    <li data-testid={testId} className="group/tile flex min-w-0 flex-col">
      <Link
        href={href}
        className="block rounded-md outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-4 focus-visible:ring-offset-background"
      >
        <div
          className={cn(
            "overflow-hidden rounded-md border bg-muted/30 transition-colors duration-fast group-hover/tile:border-foreground/25",
            wide ? "aspect-[2/1]" : "aspect-[16/10]",
          )}
        >
          {thumb}
        </div>
        <p className="mt-3 truncate text-[15px] font-semibold leading-snug group-hover/tile:underline group-hover/tile:decoration-muted-foreground/50 group-hover/tile:underline-offset-4">
          {title}
        </p>
        {description ? (
          <p className="mt-1 line-clamp-2 min-h-[2lh] text-[13px] leading-relaxed text-muted-foreground">{description}</p>
        ) : null}
      </Link>
      {meta || action ? (
        <div className="mt-2 flex min-h-8 items-center justify-between gap-2">
          <span className="min-w-0 truncate text-[12.5px] text-muted-foreground">{meta}</span>
          {action ? <span className="flex shrink-0 items-center gap-1">{action}</span> : null}
        </div>
      ) : null}
    </li>
  );
}

/// タイルの並び（PC は 3 列・狭い幅は 2 列 → 1 列。`wide` は横に長い見本のため 2 列まで）。
export function StoreGrid({
  label,
  children,
  testId,
  wide = false,
}: {
  label: string;
  children: React.ReactNode;
  testId?: string;
  wide?: boolean;
}) {
  return (
    <ul
      aria-label={label}
      data-testid={testId}
      className={cn("grid gap-x-6 gap-y-9 pt-2 sm:grid-cols-2", !wide && "xl:grid-cols-3")}
    >
      {children}
    </ul>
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
          <p className="mb-1.5 hidden px-2.5 text-[12px] font-medium text-muted-foreground md:block">{g.title}</p>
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
                    "flex h-8 shrink-0 items-center justify-between gap-3 rounded-full border px-3 text-[13px] outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring md:h-8 md:w-full md:rounded-md md:border-0 md:px-2.5",
                    on
                      ? "border-foreground bg-foreground text-background md:bg-accent md:font-medium md:text-foreground"
                      : "text-muted-foreground hover:bg-accent hover:text-foreground",
                  )}
                >
                  <span className="truncate">{o.label}</span>
                  {o.count !== undefined ? (
                    <span className={cn("text-[12px] tabular-nums", on ? "md:text-foreground" : "text-muted-foreground")}>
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
        <div className="mb-3 flex min-h-9 items-center justify-between gap-3 border-b pb-3">
          <p className="text-[13px] tabular-nums text-muted-foreground" role="status">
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
    <label className="flex items-center gap-2 text-[13px] text-muted-foreground">
      <span className="sr-only md:not-sr-only">並び順</span>
      <select
        value={value}
        onChange={(e) => onChange(e.target.value as T)}
        className="h-8 rounded-md border bg-background px-2 text-[13px] text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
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
    <p className="flex items-center gap-2 border-y py-6 text-[13px] text-muted-foreground">
      <Loader2 className="size-4 animate-spin" aria-hidden />
      読み込み中…
    </p>
  );
}

/// 欄に何も無い・合うものが無い。
export function SectionEmpty({ children }: { children: React.ReactNode }) {
  return <p className="border-y py-6 text-[13px] text-muted-foreground">{children}</p>;
}

/// 欄を読めなかった（空に見せない）。
export function SectionFailed({ what, onRetry }: { what: string; onRetry: () => void }) {
  return (
    <div role="alert" data-testid="list-load-failed" className="flex flex-wrap items-center gap-3 border-y py-4 text-[13px]">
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
            <h1 className="text-[26px] font-bold leading-tight tracking-tight md:text-xl md:font-semibold">{title}</h1>
            {facts ? <p className="mt-1 text-[13px] text-muted-foreground">{facts}</p> : null}
            {description ? <div className="mt-3 text-sm leading-relaxed">{description}</div> : null}
          </div>
          {actions ? <div className="flex flex-wrap items-center gap-2 [&>a]:flex-1 [&>button]:flex-1">{actions}</div> : null}
        </div>
        <div className="flex min-w-0 flex-col gap-10 lg:col-start-1 lg:row-span-2 lg:row-start-1">{children}</div>
        {aside ? <div className="flex flex-col gap-6 lg:col-start-2 lg:row-start-2 lg:self-start">{aside}</div> : null}
      </div>
    </div>
  );
}

/// 詳細の右の列の事実の表（項目と値）。
export function FactList({ items }: { items: [string, React.ReactNode][] }) {
  return (
    <dl className="divide-y border-y text-[13px]">
      {items.map(([k, v]) => (
        <div key={k} className="flex justify-between gap-4 py-2">
          <dt className="shrink-0 text-muted-foreground">{k}</dt>
          <dd className="min-w-0 text-right">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

/// 右の列の注意書き。
export function AsideNote({ children }: { children: React.ReactNode }) {
  return <p className="text-[12.5px] leading-relaxed text-muted-foreground">{children}</p>;
}

/// 詳細ページの節（小見出し＋中身）。
export function DetailSection({ title, children }: { title: string; children: React.ReactNode }) {
  const id = React.useId();
  return (
    <section aria-labelledby={id}>
      <h2 id={id} className="mb-3 text-[13px] font-semibold text-muted-foreground">
        {title}
      </h2>
      <div className="text-sm leading-relaxed">{children}</div>
    </section>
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
