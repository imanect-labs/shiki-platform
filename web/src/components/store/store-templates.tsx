"use client";

/// ストアのテンプレートの欄（#1482）。中身の見た目（1 ページ目）を並べ、押すと詳細へ移る。形式で絞れる。
///
/// 見た目そのものが中身なので、縮小した 1 ページ目に細い枠だけを付け、題と事実の 1 行を下に置く（箱で囲まない）。

import * as React from "react";
import Link from "next/link";

import { SegmentedControl } from "@/components/ui/segmented-control";
import { listStoreTemplates, type TemplateFormat, type TemplateSummary } from "@/lib/store-api";
import { TemplateThumb } from "./template-thumb";
import { SectionEmpty, SectionFailed, SectionHead, SectionLoading, publisherLabel, useLoad } from "./store-shared";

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
];

/// 題の下の 1 行（形式・枚数・提供元）。
export function templateMeta(t: TemplateSummary): string {
  const size = t.format === "slide" ? `スライド ${t.page_count} 枚` : FORMAT_LABEL[t.format];
  return `${size} · ${publisherLabel(t.publisher)}`;
}

export function StoreTemplates({
  query,
  limit,
  onMore,
  onCount,
}: {
  query: string;
  /// 「すべて」の一覧で出す数（未指定なら全部）。
  limit?: number;
  onMore?: () => void;
  /// 検索に合った数（ページの「N 件」に足す）。
  onCount?: (n: number) => void;
}) {
  const [format, setFormat] = React.useState("all");
  const { data, error, reload } = useLoad(
    () => listStoreTemplates({ format: format === "all" ? null : (format as TemplateFormat), q: query }),
    [format, query],
  );
  React.useEffect(() => {
    if (data) onCount?.(data.length);
  }, [data, onCount]);
  if (query && data && data.length === 0 && onMore) return null;
  const items = data && limit ? data.slice(0, limit) : data;

  return (
    <section aria-labelledby="store-templates" data-testid="store-templates">
      <SectionHead
        id="store-templates"
        title="テンプレート"
        count={query ? data?.length : undefined}
        onMore={onMore}
      >
        {onMore ? null : (
          <SegmentedControl
            size="sm"
            aria-label="形式"
            options={FORMAT_OPTIONS}
            value={format}
            onValueChange={setFormat}
          />
        )}
      </SectionHead>
      {error && !data ? (
        <SectionFailed what="テンプレート" onRetry={reload} />
      ) : items === null ? (
        <SectionLoading />
      ) : items.length === 0 ? (
        <SectionEmpty>{query ? `「${query}」に合うテンプレートはありません。` : "テンプレートはありません。"}</SectionEmpty>
      ) : (
        <ul className="grid grid-cols-2 gap-x-3 gap-y-5 pt-2 sm:gap-x-5 sm:gap-y-6 lg:grid-cols-3" aria-label="テンプレート">
          {items.map((t) => (
            <li key={t.id}>
              <TemplateTile t={t} />
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

export function TemplateTile({ t }: { t: TemplateSummary }) {
  return (
    <Link
      href={`/store/templates/${encodeURIComponent(t.id)}`}
      data-testid="store-template-card"
      className="group block rounded-md outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-4 focus-visible:ring-offset-background"
    >
      <div className="overflow-hidden rounded-md border transition-colors duration-fast group-hover:border-foreground/25">
        <TemplateThumb id={t.id} title={t.title} preview={t.preview} className="rounded-none border-0 shadow-none" />
      </div>
      <p className="mt-2.5 truncate text-sm font-medium group-hover:underline group-hover:decoration-muted-foreground/50 group-hover:underline-offset-4">
        {t.title}
      </p>
      <p className="mt-0.5 truncate text-[12.5px] text-muted-foreground">{templateMeta(t)}</p>
    </Link>
  );
}
