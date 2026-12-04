"use client";

/// 一覧の並べ方の試作（#1482・見比べ用）。`?layout=` で切り替える。

import * as React from "react";
import Link from "next/link";
import { useSearchParams } from "next/navigation";

import type { AppListing } from "@/lib/store-api";
import { cn } from "@/lib/utils";
import { SURFACE, SURFACE_ROW } from "./store-shared";
import { fieldTypeLabel, splitExample } from "./store-format";
import { WorkflowPreview } from "./workflow-preview";

export type StoreLayout = "current" | "grid" | "cards" | "rows" | "shelf" | "feature";
const LAYOUTS: StoreLayout[] = ["grid", "cards", "rows", "shelf", "feature"];

export function useStoreLayout(): StoreLayout {
  const v = useSearchParams().get("layout");
  return LAYOUTS.includes(v as StoreLayout) ? (v as StoreLayout) : "current";
}

export type CollectionItem = {
  key: string;
  href: string;
  title: string;
  /// 題の下の 1 行（短い事実）。
  meta: React.ReactNode;
  summary?: string | null;
  thumb: React.ReactNode;
  action?: React.ReactNode;
  /// 棚で分ける見出し（分類）。
  group: string;
  testId?: string;
};

const LINK =
  "outline-none after:absolute after:inset-0 after:z-0 after:content-[''] focus-visible:after:rounded-xl focus-visible:after:ring-2 focus-visible:after:ring-ring";
const THUMB = "overflow-hidden rounded-xl border bg-background transition-colors duration-fast group-hover/tile:border-foreground/25";

export function StoreCollection({ layout, label, items }: { layout: StoreLayout; label: string; items: CollectionItem[] }) {
  if (layout === "grid") {
    return (
      <ul aria-label={label} className="grid gap-x-5 gap-y-7 sm:grid-cols-2 xl:grid-cols-3">
        {items.map((it) => (
          <li key={it.key} data-testid={it.testId} className="group/tile relative min-w-0">
            <div className={cn(THUMB, "aspect-[16/10]")}>{it.thumb}</div>
            <TileText it={it} />
          </li>
        ))}
      </ul>
    );
  }
  if (layout === "cards") {
    return (
      <ul aria-label={label} className="grid gap-5 md:grid-cols-2">
        {items.map((it) => (
          <li
            key={it.key}
            data-testid={it.testId}
            className="group/tile relative flex min-w-0 flex-col overflow-hidden rounded-2xl border bg-card shadow-xs transition-colors duration-fast hover:border-foreground/25"
          >
            <div className="h-48 border-b bg-background">{it.thumb}</div>
            <div className="flex flex-1 flex-col gap-1 px-4 py-3.5">
              <div className="flex items-start justify-between gap-3">
                <Link href={it.href} className={cn(LINK, "min-w-0 truncate text-[14px] font-medium")}>
                  {it.title}
                </Link>
                {it.action ? <div className="relative z-10 flex shrink-0 items-center gap-2">{it.action}</div> : null}
              </div>
              {it.summary ? <p className="line-clamp-1 text-[12.5px] text-muted-foreground">{it.summary}</p> : null}
              <p className="mt-auto pt-2 text-xs text-muted-foreground/80">{it.meta}</p>
            </div>
          </li>
        ))}
      </ul>
    );
  }
  if (layout === "rows") {
    return (
      <ul aria-label={label} className={SURFACE}>
        {items.map((it) => (
          <li
            key={it.key}
            data-testid={it.testId}
            className={cn(
              SURFACE_ROW,
              "group/tile relative flex min-w-0 items-center gap-4 px-3 py-3 transition-colors duration-fast hover:bg-accent/40 sm:gap-5 sm:px-4",
            )}
          >
            <div className={cn(THUMB, "h-[72px] w-28 shrink-0 sm:h-24 sm:w-44")}>{it.thumb}</div>
            <div className="min-w-0 flex-1">
              <Link href={it.href} className={cn(LINK, "block truncate text-[14px] font-medium")}>
                {it.title}
              </Link>
              {it.summary ? (
                <p className="mt-0.5 line-clamp-2 text-[12.5px] text-muted-foreground sm:line-clamp-1">{it.summary}</p>
              ) : null}
              <p className="mt-1.5 text-xs text-muted-foreground/80">{it.meta}</p>
            </div>
            {it.action ? <div className="relative z-10 hidden shrink-0 items-center gap-2 sm:flex">{it.action}</div> : null}
          </li>
        ))}
      </ul>
    );
  }
  if (layout === "shelf") {
    const groups = new Map<string, CollectionItem[]>();
    for (const it of items) groups.set(it.group, [...(groups.get(it.group) ?? []), it]);
    return (
      <div aria-label={label} className="flex flex-col gap-8">
        {[...groups].map(([g, list]) => (
          <section key={g} aria-label={g}>
            <h3 className="mb-3 px-1 text-[13px] font-medium">
              {g}
              <span className="ml-2 text-xs font-normal text-muted-foreground">{list.length}</span>
            </h3>
            <ul className="-mx-4 flex snap-x gap-4 overflow-x-auto px-4 pb-2 scrollbar-none md:mx-0 md:px-0">
              {list.map((it) => (
                <li key={it.key} data-testid={it.testId} className="group/tile relative w-[260px] shrink-0 snap-start sm:w-[300px]">
                  <div className={cn(THUMB, "aspect-[16/10]")}>{it.thumb}</div>
                  <TileText it={it} />
                </li>
              ))}
            </ul>
          </section>
        ))}
      </div>
    );
  }
  // feature: 先頭を大きく、残りは見本と題だけの小さなタイル。
  const [head, ...tail] = items;
  return (
    <div aria-label={label} className="flex flex-col gap-7">
      {head ? (
        <div
          data-testid={head.testId}
          className="group/tile relative grid overflow-hidden rounded-2xl border bg-card shadow-xs transition-colors duration-fast hover:border-foreground/25 md:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]"
        >
          <div className="h-56 border-b bg-background md:h-72 md:border-b-0 md:border-r">{head.thumb}</div>
          <div className="flex flex-col gap-2 p-5 md:p-7">
            <p className="text-xs text-muted-foreground">{head.meta}</p>
            <Link href={head.href} className={cn(LINK, "text-[19px] font-semibold tracking-[-0.01em]")}>
              {head.title}
            </Link>
            {head.summary ? <p className="text-[13px] leading-relaxed text-muted-foreground">{head.summary}</p> : null}
            {head.action ? <div className="relative z-10 mt-auto flex items-center gap-2 pt-3">{head.action}</div> : null}
          </div>
        </div>
      ) : null}
      {tail.length > 0 ? (
        <ul className="grid grid-cols-2 gap-x-4 gap-y-6 lg:grid-cols-4">
          {tail.map((it) => (
            <li key={it.key} data-testid={it.testId} className="group/tile relative min-w-0">
              <div className={cn(THUMB, "aspect-[4/3]")}>{it.thumb}</div>
              <Link href={it.href} className={cn(LINK, "mt-2 block truncate px-0.5 text-[13px] font-medium")}>
                {it.title}
              </Link>
              <p className="truncate px-0.5 text-[11.5px] text-muted-foreground">{it.meta}</p>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

function TileText({ it }: { it: CollectionItem }) {
  return (
    <div className="mt-2.5 flex items-start justify-between gap-3 px-0.5">
      <div className="min-w-0">
        <Link href={it.href} className={cn(LINK, "block truncate text-[13.5px] font-medium leading-snug")}>
          {it.title}
        </Link>
        <p className="mt-0.5 truncate text-xs text-muted-foreground">{it.meta}</p>
      </div>
      {it.action ? <div className="relative z-10 flex shrink-0 items-center gap-1.5">{it.action}</div> : null}
    </div>
  );
}

/// ワークフローの見本（エディタと同じブロック）。
export function WorkflowThumb({ ir }: { ir: unknown }) {
  return <WorkflowPreview ir={ir} zoom={0.55} className="h-full w-full" />;
}

/// スキルの見本: 頼み方の例を、チャットで送った吹き出しのように見せる。
export function SkillThumb({ name, example }: { name: string; example?: string }) {
  const body = example ? splitExample(example).body : "";
  return (
    <div className="flex h-full flex-col justify-end bg-muted/40 p-4">
      <div className="ml-auto max-w-[88%] rounded-2xl rounded-br-md border bg-card px-3.5 py-2.5 text-[12.5px] leading-relaxed shadow-xs [overflow-wrap:anywhere]">
        <span className="mr-1.5 font-mono text-[11.5px] text-muted-foreground">/{name}</span>
        <span className="line-clamp-3 inline">{body}</span>
      </div>
    </div>
  );
}

/// アプリの見本: 入れるとできるテーブル（表の名前のタブと、列の見出し・型）。
export function AppThumb({ listing, name }: { listing: AppListing | null; name: string }) {
  const tables = listing?.table_schemas ?? [];
  const first = tables[0];
  if (!first) {
    return (
      <div className="flex h-full items-center justify-center bg-muted/40 text-[13px] text-muted-foreground">{name}</div>
    );
  }
  const cols = first.fields.slice(0, 4);
  return (
    <div className="flex h-full flex-col bg-muted/40 p-3">
      <div className="flex gap-1 text-[11px]">
        {tables.slice(0, 3).map((t, i) => (
          <span
            key={t.name}
            className={cn(
              "rounded-t-md border border-b-0 px-2 py-1",
              i === 0 ? "bg-card text-foreground" : "border-transparent text-muted-foreground",
            )}
          >
            {t.name}
          </span>
        ))}
      </div>
      <div className="min-h-0 flex-1 overflow-hidden rounded-b-md rounded-tr-md border bg-card">
        <div className="grid text-[11px]" style={{ gridTemplateColumns: `repeat(${Math.max(cols.length, 1)}, minmax(0,1fr))` }}>
          {cols.map((f) => (
            <div key={f.name} className="truncate border-b border-r px-2 py-1.5 font-medium last:border-r-0">
              {f.name}
            </div>
          ))}
          {cols.map((f) => (
            <div key={`${f.name}-t`} className="truncate border-r px-2 py-1.5 text-muted-foreground last:border-r-0">
              {fieldTypeLabel(f.type)}
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
