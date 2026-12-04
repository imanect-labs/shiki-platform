"use client";

/// ストアのワークフローの欄（#1482）。1 行に 1 つ: 左に題・概要と、いつ動き・何を使い・何ができるか、右にエディタと
/// 同じキャンバスで描いたひな形のブロック（繰り返しの枠・分かれ道・合流もエディタで開いたときと同じ形）を読める
/// 大きさで置く。押すと詳細のページへ移る。
///
/// 種類のページでは、左で起動のしかたと分類で絞り、名前順に並べ替えられる。数が多ければ 24 件ずつ足して出す。

import * as React from "react";
import { Workflow } from "lucide-react";

import { listStoreWorkflows, type WorkflowTemplateSummary } from "@/lib/store-api";
import {
  KindSection,
  SectionEmpty,
  SectionFailed,
  SectionLoading,
  ShowMore,
  SortSelect,
  EntryFacts,
  EntryList,
  StoreEntry,
  facetOptions,
  type FacetGroup,
  useLoad,
  usePaged,
} from "./store-shared";
import { WorkflowPreview } from "./workflow-preview";
import { StoreCollection, WorkflowThumb, useStoreLayout } from "./store-layouts";

/// 起動のしかたの呼び名（ワークフローの一覧と同じ言葉）。
export const TRIGGER_KIND_LABEL: Record<WorkflowTemplateSummary["trigger"]["kind"], string> = {
  schedule: "スケジュール",
  event: "イベント",
  interactive: "手動",
};

type Sort = "recommended" | "name";
const SORTS: { value: Sort; label: string }[] = [
  { value: "recommended", label: "おすすめ順" },
  { value: "name", label: "名前順" },
];

export function StoreWorkflows({
  query,
  limit,
  onMore,
  onCount,
}: {
  query: string;
  limit?: number;
  onMore?: () => void;
  onCount?: (n: number) => void;
}) {
  const [trigger, setTrigger] = React.useState("all");
  const [category, setCategory] = React.useState("all");
  const [sort, setSort] = React.useState<Sort>("recommended");
  const layout = useStoreLayout();
  const { data, error, reload } = useLoad(() => listStoreWorkflows(query), [query]);
  React.useEffect(() => {
    if (data) onCount?.(data.length);
  }, [data, onCount]);

  const all = data ?? [];
  const byTrigger = (w: WorkflowTemplateSummary) => trigger === "all" || w.trigger.kind === trigger;
  const byCategory = (w: WorkflowTemplateSummary) => category === "all" || w.category === category;
  const filtered = all.filter((w) => byTrigger(w) && byCategory(w));
  const sorted = sort === "name" ? [...filtered].sort((a, b) => a.title.localeCompare(b.title, "ja")) : filtered;
  const { visible, rest, more } = usePaged(sorted, `${query}|${trigger}|${category}|${sort}`);
  if (query && data && data.length === 0 && onMore) return null;
  const overview = Boolean(onMore);
  const items = overview ? all.slice(0, limit) : visible;

  const facets: FacetGroup[] = [
    {
      title: "起動",
      options: facetOptions(
        all.filter(byCategory),
        (w) => w.trigger.kind,
        trigger,
        (k) => TRIGGER_KIND_LABEL[k as WorkflowTemplateSummary["trigger"]["kind"]] ?? k,
      ),
      value: trigger,
      onChange: setTrigger,
    },
    {
      title: "分類",
      options: facetOptions(all.filter(byTrigger), (w) => w.category, category),
      value: category,
      onChange: setCategory,
    },
  ];

  return (
    <KindSection
      id="store-workflows"
      title="ワークフロー"
      testId="store-workflows"
      overview={overview}
      count={query ? data?.length : undefined}
      onMore={onMore}
      facets={facets}
      total={data ? filtered.length : null}
      sort={<SortSelect value={sort} options={SORTS} onChange={setSort} />}
    >
      {error && !data ? (
        <SectionFailed what="ワークフロー" onRetry={reload} />
      ) : data === null ? (
        <SectionLoading />
      ) : items.length === 0 ? (
        <SectionEmpty>{query ? `「${query}」に合うワークフローはありません。` : "合うワークフローはありません。"}</SectionEmpty>
      ) : (
        <>
          {layout === "current" ? (
            <EntryList label="ワークフロー">
              {items.map((w, i) => (
                <WorkflowEntry key={w.id} w={w} season={i} />
              ))}
            </EntryList>
          ) : (
            <StoreCollection
              layout={layout}
              label="ワークフロー"
              items={items.map((w) => ({
                key: w.id,
                href: `/store/workflows/${encodeURIComponent(w.id)}`,
                title: w.title,
                meta: `${w.trigger.label} · ${w.category}`,
                summary: w.summary,
                thumb: <WorkflowThumb ir={w.ir} />,
                group: w.category,
                testId: "store-workflow-row",
              }))}
            />
          )}
          {overview ? null : <ShowMore rest={rest} onMore={more} />}
        </>
      )}
    </KindSection>
  );
}

function WorkflowEntry({ w, season }: { w: WorkflowTemplateSummary; season: number }) {
  return (
    <StoreEntry
      href={`/store/workflows/${encodeURIComponent(w.id)}`}
      icon={Workflow}
      season={season}
      testId="store-workflow-row"
      title={w.title}
      aside={w.category}
      description={w.summary}
      media={
        <WorkflowPreview
          ir={w.ir}
          className="h-44 rounded-xl border bg-background transition-colors duration-fast group-hover/row:border-[var(--season)]/45"
        />
      }
    >
      <EntryFacts
        items={[
          ["起動", w.trigger.label],
          ["使うもの", w.connections.join("・")],
          ["できるもの", w.result],
        ]}
      />
    </StoreEntry>
  );
}
