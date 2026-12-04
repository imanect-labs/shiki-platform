"use client";

/// ストアのワークフローの欄（#1482）。題・概要と、起動から手順・できるものまでの流れを罫線の一覧で並べ、押すと
/// 詳細のページへ移る（コピー後に設定すること・有効にするときに同意する権限は詳細で見せる）。

import * as React from "react";

import { SegmentedControl } from "@/components/ui/segmented-control";
import { listStoreWorkflows, type WorkflowTemplateSummary } from "@/lib/store-api";
import {
  SectionEmpty,
  SectionFailed,
  SectionHead,
  SectionLoading,
  StoreList,
  StoreRow,
  publisherLabel,
  useLoad,
} from "./store-shared";
import { FlowLine } from "./workflow-flow";

/// 起動のしかたの呼び名（ワークフローの一覧と同じ言葉）。
export const TRIGGER_KIND_LABEL: Record<WorkflowTemplateSummary["trigger"]["kind"], string> = {
  schedule: "スケジュール",
  event: "イベント",
  interactive: "手動",
};

const TRIGGER_OPTIONS = [
  { value: "all", label: "すべて" },
  { value: "schedule", label: "スケジュール" },
  { value: "event", label: "イベント" },
  { value: "interactive", label: "手動" },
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
  const { data, error, reload } = useLoad(() => listStoreWorkflows(query), [query]);
  React.useEffect(() => {
    if (data) onCount?.(data.length);
  }, [data, onCount]);
  if (query && data && data.length === 0 && onMore) return null;
  const filtered = data?.filter((w) => trigger === "all" || w.trigger.kind === trigger) ?? null;
  const items = filtered && limit ? filtered.slice(0, limit) : filtered;

  return (
    <section aria-labelledby="store-workflows" data-testid="store-workflows">
      <SectionHead id="store-workflows" title="ワークフロー" count={query ? data?.length : undefined} onMore={onMore}>
        {onMore ? null : (
          <SegmentedControl
            size="sm"
            aria-label="起動"
            options={TRIGGER_OPTIONS}
            value={trigger}
            onValueChange={setTrigger}
          />
        )}
      </SectionHead>
      {error && !data ? (
        <SectionFailed what="ワークフロー" onRetry={reload} />
      ) : items === null ? (
        <SectionLoading />
      ) : items.length === 0 ? (
        <SectionEmpty>{query ? `「${query}」に合うワークフローはありません。` : "合うワークフローはありません。"}</SectionEmpty>
      ) : (
        <StoreList label="ワークフロー">
          {items.map((w) => (
            <StoreRow
              key={w.id}
              href={`/store/workflows/${encodeURIComponent(w.id)}`}
              title={w.title}
              description={w.summary}
              testId="store-workflow-row"
              detail={<FlowLine trigger={w.trigger.label} steps={w.steps} result={w.result} />}
              facts={
                <>
                  <span>{TRIGGER_KIND_LABEL[w.trigger.kind]}</span>
                  <span>{publisherLabel(w.publisher)}</span>
                </>
              }
            />
          ))}
        </StoreList>
      )}
    </section>
  );
}
