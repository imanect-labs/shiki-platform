"use client";

/// ストアのワークフローの欄（#1482）。見本はエディタと同じキャンバスで描いたひな形そのもの（繰り返しの枠・分かれ道・
/// 合流もエディタで開いたときと同じ形）。題・概要・起動を下に置き、押すと詳細のページへ移る。
///
/// 種類のページでは、左で起動のしかたと分類で絞り、名前順に並べ替えられる。数が多ければ 24 件ずつ足して出す。

import * as React from "react";

import { listStoreWorkflows, type WorkflowTemplateSummary } from "@/lib/store-api";
import {
  KindSection,
  SectionEmpty,
  SectionFailed,
  SectionLoading,
  ShowMore,
  SortSelect,
  StoreGrid,
  StoreTile,
  facetOptions,
  type FacetGroup,
  publisherLabel,
  useLoad,
  usePaged,
} from "./store-shared";
import { WorkflowPreview } from "./workflow-preview";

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
          <StoreGrid label="ワークフロー" wide>
            {items.map((w) => (
              <WorkflowTile key={w.id} w={w} />
            ))}
          </StoreGrid>
          {overview ? null : <ShowMore rest={rest} onMore={more} />}
        </>
      )}
    </KindSection>
  );
}

function WorkflowTile({ w }: { w: WorkflowTemplateSummary }) {
  return (
    <StoreTile
      href={`/store/workflows/${encodeURIComponent(w.id)}`}
      testId="store-workflow-row"
      wide
      thumb={<WorkflowPreview ir={w.ir} className="size-full" />}
      title={w.title}
      description={w.summary}
      meta={`${w.trigger.label} · ${w.steps.length} 手順 · ${publisherLabel(w.publisher)}`}
    />
  );
}
