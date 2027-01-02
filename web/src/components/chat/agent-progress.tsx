"use client";

/**
 * 自律エージェントの進捗 UI（Phase 5 / Task 5.11。計画は task-panel.tsx）:
 * - 承認ダイアログ（破壊系/egress/高コスト操作の human-in-the-loop）
 * - 予算警告バナー
 * チャットの content blocks レンダリングと同じ器に差し込む（既存 UI を再利用）。
 */

import type * as React from "react";
import dynamic from "next/dynamic";
import { Loader2 } from "lucide-react";

import { Skeleton } from "@/components/ui/skeleton";
import type { ToolName } from "@/generated/gui-spec";

import { DataWriteSummary } from "./data-approval-summary";
import { DataTableSummary } from "./data-table-approval-summary";
import { DriveMoveSummary } from "./drive-move-approval-summary";
import { PptxCreateSummary } from "./pptx-approval-summary";
import { ToolApprovalSummary } from "./tool-approval-summary";
import type { ApprovalRequest } from "@/lib/chat-api";
import { isWithheld, pptxApproval } from "@/lib/pptx-approval";

/// 試運転のカードの中身は、承認を待つときにだけ読み込む（ブロックの名前を引くワークフローのカタログを、会話の画面の
/// 最初の読み込みに載せない）。読み込むまでは中身と同じ骨組みを出す。
const TryWorkflowSummary = dynamic(() => import("./try-approval-summary").then((m) => m.TryWorkflowSummary), {
  ssr: false,
  loading: () => (
    <div className="mb-2 space-y-2" aria-busy="true">
      <p className="flex items-center gap-1.5 text-[12px] text-muted-foreground">
        <Loader2 className="size-3.5 animate-spin" aria-hidden />
        試運転の内容を確かめています…
      </p>
      <Skeleton className="h-4 w-3/4" />
      <Skeleton className="h-16 w-full rounded-lg" />
    </div>
  ),
});

/// 承認カードで、生の JSON の代わりに読める形の中身を出すツール（名前は生成した語彙で縛る）。
const SUMMARIZED_TOOLS = [
  "data_record_write",
  "data_table_create",
  "data_table_update",
  "drive.move",
  "pptx.create",
  "try_workflow",
] as const satisfies readonly ToolName[];
type SummarizedTool = (typeof SUMMARIZED_TOOLS)[number];

function isSummarized(name: string): name is SummarizedTool {
  return (SUMMARIZED_TOOLS as readonly string[]).includes(name);
}

/// 承認カードの読める形の中身（業務データの書込はテーブル名・対象・変える列を、ファイルの移動は何をどこへ移すかを、
/// PowerPoint の作成は見本・保存先・枠ごとの中身を、試運転はどのワークフローのどの版を誰が作ったか・入力・起きることを）。
function ApprovalSummary({ name, input }: { name: SummarizedTool; input: unknown }) {
  switch (name) {
    case "data_record_write":
      return <DataWriteSummary input={input} />;
    case "data_table_create":
    case "data_table_update":
      return <DataTableSummary name={name} input={input} />;
    case "drive.move":
      return <DriveMoveSummary input={input} />;
    case "pptx.create": {
      const content = pptxApproval(input);
      return content ? <PptxCreateSummary content={content} /> : <PptxUnreadable withheld={isWithheld(input)} />;
    }
    case "try_workflow":
      return <TryWorkflowSummary input={input} />;
  }
}

/// 承認する中身を読めないとき（画面とサーバの版が違うなど）。中身を見ずに承認させない。
function PptxUnreadable({ withheld }: { withheld: boolean }) {
  if (withheld) {
    return (
      <p className="mb-2 text-[13px] text-muted-foreground">
        PowerPoint の作成を、頼んだ人が確かめています。中身は頼んだ人にだけ見えます。
      </p>
    );
  }
  return (
    <p role="alert" className="mb-2 text-[13px] text-amber-700 dark:text-amber-300">
      作る中身を表示できません。画面を再読み込みしても直らなければ、却下してください。
    </p>
  );
}

/** 予算警告バナー（上限接近）。 */
export function BudgetBanner({ kind, used, limit }: { kind: string; used: number; limit: number }) {
  const label =
    { steps: "ステップ", time: "時間", tokens: "トークン", cost: "コスト" }[kind] ?? kind;
  const pct = limit > 0 ? Math.min(100, Math.round((used / limit) * 100)) : 0;
  return (
    <div className="rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-[12px] text-amber-700 dark:text-amber-300">
      予算警告: {label}が上限に接近しています（{used.toLocaleString()} / {limit.toLocaleString()}・{pct}%）
    </div>
  );
}

/** 承認ダイアログ（破壊系操作の確認・block しているエージェントを解く）。 */
export function ApprovalCard({
  request,
  pending,
  onDecision,
  cardRef,
}: {
  request: ApprovalRequest;
  pending: boolean;
  onDecision: (approved: boolean) => void;
  /// 画面外にあるかの判定と「確認する」での移動先（承認待ちの帯・approval-notice.tsx）。
  cardRef?: React.Ref<HTMLDivElement>;
}) {
  // 中身を見せられないものは、却下だけできる（何ができるか分からないまま承認させない）。
  const unreadable = request.name === "pptx.create" && pptxApproval(request.input) === null;
  return (
    <div
      ref={cardRef}
      role="group"
      tabIndex={-1}
      aria-label="承認が必要です"
      data-testid="approval-card"
      className="rounded-xl border border-primary/40 bg-primary/5 p-3 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      <div className="mb-1 flex items-center gap-2">
        <span className="inline-flex size-5 items-center justify-center rounded-full bg-primary/15 text-primary">
          <svg viewBox="0 0 24 24" className="size-3.5" fill="none" stroke="currentColor" strokeWidth="2">
            <path d="M12 9v4m0 4h.01M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0Z" />
          </svg>
        </span>
        <span className="text-[13px] font-semibold text-foreground">承認が必要です</span>
      </div>
      {isSummarized(request.name) ? (
        <>
          {/* 読める形で出し、生の id と JSON は畳んでおく。 */}
          <ApprovalSummary name={request.name} input={request.input} />
          <details className="mb-2 text-[11px] text-muted-foreground">
            <summary className="cursor-pointer select-none">送る内容（JSON）</summary>
            <pre className="mt-1 max-h-24 overflow-auto overscroll-contain rounded-lg bg-secondary/60 p-2 text-foreground/70">
              {safeJson(request.input)}
            </pre>
          </details>
        </>
      ) : (
        <>
          {/* どのファイルに・何をして・何が起きるかを読める形で（生のツール名と JSON は畳んでおく・#1339）。 */}
          <ToolApprovalSummary request={request} />
          <details className="mb-2 text-[11px] text-muted-foreground">
            <summary className="cursor-pointer select-none">送る内容（JSON）</summary>
            <p className="mt-1">
              ツール <code className="rounded bg-secondary px-1 py-0.5">{request.name}</code>
            </p>
            <pre className="mt-1 max-h-24 overflow-auto overscroll-contain rounded-lg bg-secondary/60 p-2 text-foreground/70">
              {safeJson(request.input)}
            </pre>
          </details>
        </>
      )}
      {/* スマホは親指で押しやすいよう幅いっぱいの 2 分割（誤タップしないよう間隔を空ける）。 */}
      <div className="flex items-center gap-2 max-md:gap-3">
        <button
          type="button"
          disabled={pending || unreadable}
          onClick={() => onDecision(true)}
          className="inline-flex h-8 items-center justify-center rounded-full bg-primary px-3 text-[13px] font-medium text-primary-foreground disabled:opacity-50 max-md:h-11 max-md:flex-1 max-md:text-sm"
        >
          承認して続行
        </button>
        <button
          type="button"
          disabled={pending}
          onClick={() => onDecision(false)}
          className="inline-flex h-8 items-center justify-center rounded-full border border-border px-3 text-[13px] font-medium text-foreground/80 hover:bg-secondary disabled:opacity-50 max-md:h-11 max-md:flex-1 max-md:text-sm"
        >
          却下
        </button>
      </div>
    </div>
  );
}

function safeJson(v: unknown): string {
  try {
    return JSON.stringify(v, null, 2);
  } catch {
    return String(v);
  }
}
