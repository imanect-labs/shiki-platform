"use client";

/// ストアのテンプレートの欄（#1482）。中身の見た目（1 ページ目）を並べ、押すと詳細へ移る。形式で絞れる。
///
/// 見た目そのものが中身なので、縮小した 1 ページ目に細い枠だけを付け、題と事実の 1 行を下に置く（箱で囲まない）。
/// 社内のテンプレート（ドライブの Office ファイルから出したもの）を先に、公式のものを後に並べる。

import * as React from "react";
import Link from "next/link";

import { SegmentedControl } from "@/components/ui/segmented-control";
import { cn } from "@/lib/utils";
import { userLabel, useRefNames } from "@/components/approvals/approval-values";
import {
  listOrgTemplates,
  listStoreTemplates,
  ORG_TEMPLATE_KIND_LABEL,
  ORG_TEMPLATES_CHANGED_EVENT,
  type OrgTemplate,
  type TemplateFormat,
  type TemplateSummary,
} from "@/lib/store-api";
import { NoteThumb, TemplateThumb } from "./template-thumb";
import { SectionEmpty, SectionFailed, SectionHead, SectionLoading, publisherLabel, useLoad } from "./store-shared";

export const FORMAT_LABEL: Record<TemplateFormat, string> = {
  slide: "スライド",
  note: "ノート",
  table: "テーブル",
};

const FORMAT_OPTIONS = [
  { value: "all", label: "すべて" },
  { value: "org", label: "社内" },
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
  const official = format !== "org";
  const { data: catalog, error: catalogError, reload: reloadCatalog } = useLoad(
    () =>
      official
        ? listStoreTemplates({ format: format === "all" ? null : (format as TemplateFormat), q: query })
        : Promise.resolve([]),
    [format, query],
  );
  const showOrg = format === "all" || format === "org";
  const org = useLoad(() => (showOrg ? listOrgTemplates(query) : Promise.resolve([])), [showOrg, query]);
  const reloadOrg = org.reload;
  React.useEffect(() => {
    window.addEventListener(ORG_TEMPLATES_CHANGED_EVENT, reloadOrg);
    return () => window.removeEventListener(ORG_TEMPLATES_CHANGED_EVENT, reloadOrg);
  }, [reloadOrg]);
  // 社内のものが読めなくても公式のものは見せる（社内だけに絞ったときは読めなかったと言う）。
  const orgItems = org.data ?? (org.error ? [] : null);
  const data: Tile[] | null =
    catalog && orgItems
      ? [...orgItems.map((t) => ({ org: t }) as Tile), ...catalog.map((t) => ({ catalog: t }) as Tile)]
      : null;
  const error = format === "org" ? org.error && !org.data : catalogError && !catalog;
  const reload = () => {
    reloadCatalog();
    reloadOrg();
  };
  useRefNames(
    React.useMemo(() => [...new Set((org.data ?? []).map((t) => t.publisher))].sort(), [org.data]),
    [],
  );
  React.useEffect(() => {
    if (data) onCount?.(data.length);
  }, [data?.length, onCount]); // eslint-disable-line react-hooks/exhaustive-deps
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
      {error ? (
        <SectionFailed what="テンプレート" onRetry={reload} />
      ) : items === null ? (
        <SectionLoading />
      ) : items.length === 0 ? (
        <SectionEmpty>
          {query
            ? `「${query}」に合うテンプレートはありません。`
            : format === "org"
              ? "社内のテンプレートはまだありません。ドライブの Word・Excel・PowerPoint のファイルのメニューから「テンプレートにする」で出せます。"
              : "テンプレートはありません。"}
        </SectionEmpty>
      ) : (
        <ul className="grid grid-cols-2 gap-x-3 gap-y-5 pt-2 sm:gap-x-5 sm:gap-y-6 lg:grid-cols-3" aria-label="テンプレート">
          {items.map((t) =>
            t.org ? (
              <li key={`org-${t.org.id}`}>
                <OrgTemplateTile t={t.org} />
              </li>
            ) : (
              <li key={t.catalog.id}>
                <TemplateTile t={t.catalog} />
              </li>
            ),
          )}
        </ul>
      )}
    </section>
  );
}

type Tile = { org: OrgTemplate; catalog?: undefined } | { org?: undefined; catalog: TemplateSummary };

/// 社内のテンプレートの題の下の 1 行（形式・出した人）。
export function orgTemplateMeta(t: OrgTemplate): string {
  return `${ORG_TEMPLATE_KIND_LABEL[t.kind]} · ${t.mine ? "自分" : userLabel(t.publisher)}`;
}

/// 社内のテンプレートの見た目（出した時点の本文の冒頭。本文が無ければ形式の名前だけの紙）。
export function OrgTemplateThumb({
  t,
  large = false,
  className,
}: {
  t: OrgTemplate;
  large?: boolean;
  className?: string;
}) {
  if (t.preview_text.trim()) return <NoteThumb markdown={t.preview_text} large={large} className={className} />;
  return (
    <div
      aria-hidden
      className={cn(
        "flex aspect-video items-center justify-center bg-white text-zinc-400",
        large ? "text-base" : "text-[12px]",
        className,
      )}
    >
      {ORG_TEMPLATE_KIND_LABEL[t.kind]}
    </div>
  );
}

export function OrgTemplateTile({ t }: { t: OrgTemplate }) {
  return (
    <Link
      href={`/store/org-templates/${encodeURIComponent(t.id)}`}
      data-testid="store-org-template-card"
      className="group block rounded-md outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-4 focus-visible:ring-offset-background"
    >
      <div className="overflow-hidden rounded-md border transition-colors duration-fast group-hover:border-foreground/25">
        <OrgTemplateThumb t={t} />
      </div>
      <p className="mt-2.5 truncate text-sm font-medium group-hover:underline group-hover:decoration-muted-foreground/50 group-hover:underline-offset-4">
        {t.title}
      </p>
      <p className="mt-0.5 truncate text-[12.5px] text-muted-foreground">{orgTemplateMeta(t)}</p>
    </Link>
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
