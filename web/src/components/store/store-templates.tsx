"use client";

/// ストアのテンプレートの欄（#1482）。できあがりの見た目（実物の 1 ページ目）を大きく並べ、押すと全ページと配色を
/// 確かめる詳細へ移る。形式（スライド・ノート・テーブル）で絞れる。

import * as React from "react";
import Link from "next/link";

import { cn } from "@/lib/utils";
import { listStoreTemplates, type TemplateFormat, type TemplateSummary } from "@/lib/store-api";
import { TemplateThumb } from "./template-thumb";
import { FilterChips, SectionEmpty, SectionFailed, SectionHead, SectionLoading, useLoad } from "./store-shared";

export const FORMAT_LABEL: Record<TemplateFormat, string> = {
  slide: "スライド",
  note: "ノート",
  table: "テーブル",
};

const FORMAT_OPTIONS = [
  { value: "all", label: "すべて" },
  { value: "slide", label: "スライド" },
  { value: "note", label: "ノート" },
  { value: "table", label: "テーブル" },
] as const;

/// カードの下の 1 行（形式・枚数・提供元）。
export function templateMeta(t: TemplateSummary): string {
  const size = t.format === "slide" ? `スライド ${t.page_count} 枚` : FORMAT_LABEL[t.format];
  return `${size}・${t.publisher === "imanect" ? "imanect 公式" : t.publisher}`;
}

export function StoreTemplates({
  query,
  limit,
  onMore,
}: {
  query: string;
  /// 「すべて」の一覧で出す数（未指定なら全部）。
  limit?: number;
  onMore?: () => void;
}) {
  const [format, setFormat] = React.useState<(typeof FORMAT_OPTIONS)[number]["value"]>("all");
  const { data, error, reload } = useLoad(
    () => listStoreTemplates({ format: format === "all" ? null : format, q: query }),
    [format, query],
  );
  const items = data && limit ? data.slice(0, limit) : data;

  return (
    <section aria-labelledby="store-templates" data-testid="store-templates">
      <SectionHead
        id="store-templates"
        title="テンプレート"
        note="できあがりの見た目で選べます。押すと全ページと配色を確かめられます"
        onMore={onMore}
      >
        {onMore ? null : <FilterChips label="形式" options={FORMAT_OPTIONS} value={format} onChange={setFormat} />}
      </SectionHead>
      {error && !data ? (
        <SectionFailed what="テンプレート" onRetry={reload} />
      ) : items === null ? (
        <SectionLoading rows={3} />
      ) : items.length === 0 ? (
        <SectionEmpty>{query ? `「${query}」に合うテンプレートはありません。` : "テンプレートはまだありません。"}</SectionEmpty>
      ) : (
        <ul className="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3" aria-label="テンプレート">
          {items.map((t) => (
            <li key={t.id}>
              <TemplateCard t={t} />
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

export function TemplateCard({ t, className }: { t: TemplateSummary; className?: string }) {
  return (
    <Link
      href={`/store/templates/${encodeURIComponent(t.id)}`}
      data-testid="store-template-card"
      className={cn(
        "group flex h-full flex-col overflow-hidden rounded-xl border bg-card outline-none transition-[box-shadow,transform] duration-fast",
        "hover:-translate-y-0.5 hover:shadow-md focus-visible:ring-2 focus-visible:ring-ring",
        className,
      )}
    >
      <div className="flex flex-1 items-center bg-muted/40 p-3">
        <div className="w-full overflow-hidden rounded-lg shadow-sm ring-1 ring-black/5">
          <TemplateThumb id={t.id} title={t.title} preview={t.preview} className="rounded-none border-0 shadow-none" />
        </div>
      </div>
      <div className="flex items-start justify-between gap-3 border-t px-4 py-3">
        <div className="min-w-0">
          <p className="truncate text-[14.5px] font-semibold">{t.title}</p>
          <p className="mt-0.5 truncate text-[12.5px] text-muted-foreground">{t.summary}</p>
        </div>
        <span className="mt-0.5 shrink-0 text-[11.5px] text-muted-foreground">{templateMeta(t)}</span>
      </div>
    </Link>
  );
}
