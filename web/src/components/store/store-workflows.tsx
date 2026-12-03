"use client";

/// ストアのワークフローの欄（#1482）。「いつ動いて → 何をして → 何ができあがるか」を 1 行の流れで並べ、つなぐ先を
/// 添える。押すと説明・コピーの後に決めること・宣言する権限を確かめ、自分用にコピーできる（無効のまま作る。
/// 有効にするのはワークフローの画面の同意から）。

import * as React from "react";
import { useRouter } from "next/navigation";
import { ArrowRight, CalendarClock, Copy, Loader2, MousePointerClick, Zap } from "lucide-react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { toast } from "@/components/ui/use-toast";
import { cn } from "@/lib/utils";
import { listStoreWorkflows, type WorkflowTemplateSummary } from "@/lib/store-api";
import { copyStoreWorkflow } from "@/lib/store-create";
import { scopeLabel } from "@/lib/workflow-scopes";
import { FilterChips, SectionEmpty, SectionFailed, SectionHead, SectionLoading, useLoad } from "./store-shared";

const TRIGGER = {
  schedule: { label: "決まった時刻", icon: CalendarClock },
  event: { label: "ファイルや表が変わったとき", icon: Zap },
  interactive: { label: "手で始める", icon: MousePointerClick },
} as const;

const TRIGGER_OPTIONS = [
  { value: "all", label: "すべて" },
  { value: "schedule", label: "決まった時刻" },
  { value: "event", label: "変わったとき" },
  { value: "interactive", label: "手で始める" },
] as const;

export function StoreWorkflows({
  query,
  limit,
  onMore,
}: {
  query: string;
  limit?: number;
  onMore?: () => void;
}) {
  const [trigger, setTrigger] = React.useState<(typeof TRIGGER_OPTIONS)[number]["value"]>("all");
  const [open, setOpen] = React.useState<WorkflowTemplateSummary | null>(null);
  const { data, error, reload } = useLoad(() => listStoreWorkflows(query), [query]);
  const filtered = data?.filter((w) => trigger === "all" || w.trigger.kind === trigger) ?? null;
  const items = filtered && limit ? filtered.slice(0, limit) : filtered;

  return (
    <section aria-labelledby="store-workflows" data-testid="store-workflows">
      <SectionHead
        id="store-workflows"
        title="ワークフロー"
        note="いつ動いて、何ができあがるか。自分用にコピーして、フォルダや宛先を決めてから有効にします"
        onMore={onMore}
      >
        {onMore ? null : (
          <FilterChips label="きっかけ" options={TRIGGER_OPTIONS} value={trigger} onChange={setTrigger} />
        )}
      </SectionHead>
      {error && !data ? (
        <SectionFailed what="ワークフロー" onRetry={reload} />
      ) : items === null ? (
        <SectionLoading rows={2} />
      ) : items.length === 0 ? (
        <SectionEmpty>{query ? `「${query}」に合うワークフローはありません。` : "合うワークフローはありません。"}</SectionEmpty>
      ) : (
        <ul className="rule-soft overflow-hidden rounded-xl border bg-card" aria-label="ワークフロー">
          {items.map((w, i) => (
            <li key={w.id} className={cn(i > 0 && "shiki-dash-top")}>
              <WorkflowRow w={w} onOpen={() => setOpen(w)} />
            </li>
          ))}
        </ul>
      )}
      <WorkflowDialog w={open} onClose={() => setOpen(null)} />
    </section>
  );
}

function WorkflowRow({ w, onOpen }: { w: WorkflowTemplateSummary; onOpen: () => void }) {
  const t = TRIGGER[w.trigger.kind];
  const Icon = t.icon;
  return (
    <button
      type="button"
      onClick={onOpen}
      data-testid="store-workflow-row"
      className="flex w-full flex-col gap-2.5 px-4 py-3.5 text-left outline-none transition-colors duration-fast hover:bg-accent/40 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
    >
      <span className="flex w-full min-w-0 items-baseline justify-between gap-3">
        <span className="min-w-0 truncate text-[15px] font-semibold">{w.title}</span>
        <span className="shrink-0 text-[11.5px] text-muted-foreground">
          {w.publisher === "imanect" ? "imanect 公式" : w.publisher}
        </span>
      </span>
      <ol aria-label="流れ" className="flex flex-wrap items-center gap-1.5 text-[12.5px]">
        <li className="inline-flex items-center gap-1.5">
          <span className="inline-flex h-7 items-center gap-1.5 rounded-full bg-primary px-2.5 font-medium text-primary-foreground">
            <Icon className="size-3.5" aria-hidden />
            {w.trigger.label}
          </span>
          <ArrowRight className="size-3.5 text-muted-foreground" aria-hidden />
        </li>
        {w.steps.map((s) => (
          <li key={s} className="inline-flex items-center gap-1.5">
            <span className="inline-flex h-7 items-center rounded-full border bg-background px-2.5">{s}</span>
            <ArrowRight className="size-3.5 text-muted-foreground" aria-hidden />
          </li>
        ))}
        <li>
          <span className="inline-flex h-7 items-center rounded-full bg-[color-mix(in_oklab,var(--season-summer)_14%,transparent)] px-2.5 font-medium text-[var(--season-summer)]">
            {w.result}
          </span>
        </li>
      </ol>
      <span className="flex w-full items-center justify-between gap-3">
        <span className="flex flex-wrap gap-1">
          {w.connections.map((c) => (
            <span key={c} className="rounded-md bg-muted px-1.5 py-0.5 text-[11.5px] text-muted-foreground">
              {c}
            </span>
          ))}
        </span>
        <span className="shrink-0 text-[12.5px] font-medium text-primary">詳しく見る →</span>
      </span>
    </button>
  );
}

function WorkflowDialog({ w, onClose }: { w: WorkflowTemplateSummary | null; onClose: () => void }) {
  const router = useRouter();
  const [copying, setCopying] = React.useState(false);
  // 閉じる動きの間も中身を保つ。
  const [shown, setShown] = React.useState(w);
  React.useEffect(() => {
    if (w) setShown(w);
  }, [w]);

  const copy = async () => {
    if (!shown) return;
    setCopying(true);
    try {
      const created = await copyStoreWorkflow(shown.id);
      toast({ title: `「${created.name}」を作りました`, description: "フォルダや宛先を決めてから、有効にしてください。" });
      router.push(created.href);
    } catch (e) {
      toast({
        variant: "destructive",
        title: "コピーできませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
      setCopying(false);
    }
  };

  return (
    <Dialog open={w !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-w-lg">
        <DialogHeader>
          <DialogTitle>{shown?.title}</DialogTitle>
          <DialogDescription>{shown?.summary}</DialogDescription>
        </DialogHeader>
        {shown ? (
          <div className="space-y-4 text-[13.5px]">
            <div>
              <h3 className="mb-1.5 text-[12px] font-semibold text-muted-foreground">流れ</h3>
              <ol className="space-y-1">
                <li className="flex gap-2">
                  <span className="w-5 shrink-0 text-right tabular-nums text-muted-foreground">0</span>
                  <span>
                    <span className="font-medium">{shown.trigger.label}</span>
                    <span className="text-muted-foreground">（{TRIGGER[shown.trigger.kind].label}）</span>
                  </span>
                </li>
                {shown.steps.map((s, i) => (
                  <li key={s} className="flex gap-2">
                    <span className="w-5 shrink-0 text-right tabular-nums text-muted-foreground">{i + 1}</span>
                    <span>{s}</span>
                  </li>
                ))}
                <li className="flex gap-2">
                  <span className="w-5 shrink-0 text-right text-muted-foreground">→</span>
                  <span className="font-medium text-[var(--season-summer)]">{shown.result}</span>
                </li>
              </ol>
            </div>
            {shown.setup.length > 0 ? (
              <div>
                <h3 className="mb-1.5 text-[12px] font-semibold text-muted-foreground">コピーした後に決めること</h3>
                <ul className="list-inside list-disc space-y-0.5">
                  {shown.setup.map((s) => (
                    <li key={s}>{s}</li>
                  ))}
                </ul>
              </div>
            ) : null}
            <div>
              <h3 className="mb-1.5 text-[12px] font-semibold text-muted-foreground">有効にするときに同意する権限</h3>
              {shown.declared_scopes.length === 0 ? (
                <p className="text-muted-foreground">ありません。</p>
              ) : (
                <ul className="flex flex-wrap gap-1.5">
                  {shown.declared_scopes.map((s) => (
                    <li key={s} className="rounded-md border px-2 py-1 text-[12px]">
                      {scopeLabel(s)}
                      <span className="ml-1.5 font-mono text-[11px] text-muted-foreground">{s}</span>
                    </li>
                  ))}
                </ul>
              )}
            </div>
            <p className="rounded-lg bg-muted/60 px-3 py-2 text-[12.5px] text-muted-foreground">
              コピーは無効のまま作ります。動くのは、あなたが有効にして権限に同意してからで、あなたの権限の範囲でだけ動きます。
            </p>
          </div>
        ) : null}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            閉じる
          </Button>
          <Button onClick={() => void copy()} disabled={copying} data-testid="store-workflow-copy">
            {copying ? <Loader2 className="size-4 animate-spin" aria-hidden /> : <Copy className="size-4" aria-hidden />}
            自分用にコピー
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
