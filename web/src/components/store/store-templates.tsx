"use client";

/// ストアのテンプレートの欄（#1482）。中身の見た目（1 ページ目）を並べ、押すと詳細へ移る。種類のページでは左で
/// 提供元（公式・社内）と形式で絞り、名前順に並べ替えられる。
///
/// 見た目そのものが中身なので、縮小した 1 ページ目に細い枠だけを付け、題と事実の 1 行を下に置く（箱で囲まない）。
/// 社内のテンプレート（ドライブの Office ファイルから出したもの）を先に、公式のものを後に並べる。

import * as React from "react";
import Link from "next/link";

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
import {
  KindSection,
  SectionEmpty,
  SectionFailed,
  SectionLoading,
  ShowMore,
  SortSelect,
  facetOptions,
  type FacetGroup,
  publisherLabel,
  useLoad,
  usePaged,
} from "./store-shared";

export const FORMAT_LABEL: Record<TemplateFormat, string> = {
  slide: "スライド",
  note: "ノート",
  table: "テーブル",
};

/// 題の下の 1 行（形式・枚数・提供元）。
export function templateMeta(t: TemplateSummary): string {
  const size = t.format === "slide" ? `スライド ${t.page_count} 枚` : FORMAT_LABEL[t.format];
  return `${size} · ${publisherLabel(t.publisher)}`;
}

type Sort = "recommended" | "name";
const SORTS: { value: Sort; label: string }[] = [
  { value: "recommended", label: "おすすめ順" },
  { value: "name", label: "名前順" },
];

const sourceOf = (t: Tile) => (t.org ? "org" : "official");
const formatOf = (t: Tile) => (t.org ? t.org.kind : t.catalog.format);
const titleOf = (t: Tile) => (t.org ? t.org.title : t.catalog.title);
const SOURCE_LABEL: Record<string, string> = { org: "社内", official: "公式" };
const formatLabel = (k: string) =>
  (FORMAT_LABEL as Record<string, string>)[k] ?? (ORG_TEMPLATE_KIND_LABEL as Record<string, string>)[k] ?? k;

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
  const [source, setSource] = React.useState("all");
  const [format, setFormat] = React.useState("all");
  const [sort, setSort] = React.useState<Sort>("recommended");
  const { data: catalog, error: catalogError, reload: reloadCatalog } = useLoad(
    () => listStoreTemplates({ format: null, q: query }),
    [query],
  );
  const org = useLoad(() => listOrgTemplates(query), [query]);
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
  const error = source === "org" ? org.error && !org.data : catalogError && !catalog;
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

  const all = data ?? [];
  const bySource = (t: Tile) => source === "all" || sourceOf(t) === source;
  const byFormat = (t: Tile) => format === "all" || formatOf(t) === format;
  const filtered = all.filter((t) => bySource(t) && byFormat(t));
  const sorted = sort === "name" ? [...filtered].sort((a, b) => titleOf(a).localeCompare(titleOf(b), "ja")) : filtered;
  const { visible, rest, more } = usePaged(sorted, `${query}|${source}|${format}|${sort}`);
  if (query && data && data.length === 0 && onMore) return null;
  const overview = Boolean(onMore);
  const items = data === null ? null : overview ? all.slice(0, limit) : visible;

  const facets: FacetGroup[] = [
    {
      title: "提供元",
      options: facetOptions(all.filter(byFormat), sourceOf, source, (k) => SOURCE_LABEL[k] ?? k),
      value: source,
      onChange: setSource,
    },
    {
      title: "形式",
      options: facetOptions(all.filter(bySource), formatOf, format, formatLabel),
      value: format,
      onChange: setFormat,
    },
  ];

  return (
    <KindSection
      id="store-templates"
      title="テンプレート"
      testId="store-templates"
      overview={overview}
      count={query ? data?.length : undefined}
      onMore={onMore}
      facets={facets}
      total={data ? filtered.length : null}
      sort={<SortSelect value={sort} options={SORTS} onChange={setSort} />}
    >
      {error ? (
        <SectionFailed what="テンプレート" onRetry={reload} />
      ) : items === null ? (
        <SectionLoading />
      ) : items.length === 0 ? (
        <SectionEmpty>
          {query
            ? `「${query}」に合うテンプレートはありません。`
            : source === "org"
              ? "社内のテンプレートはまだありません。ドライブの Word・Excel・PowerPoint のファイルのメニューから「テンプレートにする」で出せます。"
              : "合うテンプレートはありません。"}
        </SectionEmpty>
      ) : (
        <>
          <ul
            className="grid grid-cols-2 gap-x-4 gap-y-7 pt-2 sm:gap-x-6 sm:gap-y-9 xl:grid-cols-3"
            aria-label="テンプレート"
          >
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
          {overview ? null : <ShowMore rest={rest} onMore={more} />}
        </>
      )}
    </KindSection>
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
      <p className="mt-3 truncate text-[15px] font-semibold leading-snug group-hover:underline group-hover:decoration-muted-foreground/50 group-hover:underline-offset-4">
        {t.title}
      </p>
      <p className="mt-1 truncate text-[13px] text-muted-foreground">{orgTemplateMeta(t)}</p>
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
      <p className="mt-3 truncate text-[15px] font-semibold leading-snug group-hover:underline group-hover:decoration-muted-foreground/50 group-hover:underline-offset-4">
        {t.title}
      </p>
      <p className="mt-1 truncate text-[13px] text-muted-foreground">{templateMeta(t)}</p>
    </Link>
  );
}
