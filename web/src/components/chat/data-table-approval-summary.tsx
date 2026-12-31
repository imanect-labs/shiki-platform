"use client";

/// テーブル（台帳）を作る・直す道具（`data_table_create` / `data_table_update`・T05）の承認カードの中身: 生の JSON の
/// 代わりに、テーブル名・列の一覧（表示名・型・必須・選択肢）・状態の進め方（どこからどこへ・誰が進められるか）を見せる。
///
/// 中身の組み立ては `lib/data-table-approval.ts`。直すときの既存のテーブル名・列の表示名は承認する人本人の権限で読む
/// （読めなければ指定のまま）。表示のための読み取りで、実行してよいかはサーバが改めて確かめる。

import { ArrowRight, Loader2 } from "lucide-react";
import * as React from "react";

import type { DataTable } from "@/lib/data-api";
import { tableApproval } from "@/lib/data-table-approval";

import { ApprovalTargetUnread, useApprovalTargetShown } from "./approval-target";
import { resolveTable } from "./data-approval-summary";

export function DataTableSummary({ name, input }: { name: "data_table_create" | "data_table_update"; input: unknown }) {
  const p = (input ?? {}) as Record<string, unknown>;
  const create = name === "data_table_create";
  const tableRef = !create && typeof p.table === "string" ? p.table : null;
  const [state, setState] = React.useState<{ loading: boolean; table: DataTable | null }>({
    loading: tableRef !== null,
    table: null,
  });
  const [attempt, setAttempt] = React.useState(0);
  React.useEffect(() => {
    if (!tableRef) return;
    let active = true;
    void resolveTable(tableRef).then((table) => {
      if (active) setState({ loading: false, table });
    });
    return () => {
      active = false;
    };
  }, [tableRef, attempt]);

  const unread = !create && !state.table;
  useApprovalTargetShown(!state.loading && !unread);
  if (state.loading) {
    return (
      <p className="mb-2 flex items-center gap-1.5 text-[12px] text-muted-foreground">
        <Loader2 className="size-3.5 animate-spin" aria-hidden />
        内容を確かめています…
      </p>
    );
  }
  const existing = Object.fromEntries((state.table?.schema.fields ?? []).map((f) => [f.key, f.display_name || f.key]));
  const { columns, status } = tableApproval(input, existing);
  const tableName = create ? (typeof p.name === "string" ? p.name : "（名前なし）") : (state.table?.name ?? tableRef ?? "（不明）");
  return (
    <div className="mb-2 space-y-2 text-[13px]" data-testid="data-table-summary">
      <p className="text-foreground [overflow-wrap:anywhere]">
        {create ? (
          <>
            テーブル「<b>{tableName}</b>」を新しく作ります。あなたが持ち主になります。
          </>
        ) : (
          <>
            テーブル「<b>{tableName}</b>」を変更します。
          </>
        )}
      </p>
      {unread ? (
        <ApprovalTargetUnread
          what="テーブル"
          onRetry={() => {
            setState({ loading: tableRef !== null, table: null });
            setAttempt((n) => n + 1);
          }}
        />
      ) : null}
      {columns.length ? (
        <section aria-label={create ? "列" : "足す列"}>
          <p className="mb-1 text-[12px] font-medium text-muted-foreground">{create ? "列" : "足す列"}</p>
          <dl className="divide-y rounded-lg border bg-card/60 text-[12px]">
            {columns.map((c, i) => (
              <div key={`${c.name}-${i}`} className="flex items-start gap-2 px-2.5 py-1.5">
                <dt className="w-28 shrink-0 font-medium text-foreground [overflow-wrap:anywhere]">{c.name}</dt>
                <dd className="min-w-0 flex-1 text-muted-foreground [overflow-wrap:anywhere]">
                  {[c.type, ...c.notes].filter(Boolean).join("・")}
                </dd>
              </div>
            ))}
          </dl>
        </section>
      ) : null}
      {status ? (
        <section aria-label="状態の進め方">
          <p className="mb-1 text-[12px] font-medium text-muted-foreground">
            状態の進め方（状態の列「{status.field}」
            {status.states.length ? `・最初は「${status.states[0]}」` : ""}）
          </p>
          <ul className="divide-y rounded-lg border bg-card/60 text-[12px]">
            {status.transitions.map((t, i) => (
              <li key={`${t.from}-${t.to}-${i}`} className="flex flex-wrap items-center gap-1 px-2.5 py-1.5">
                <span className="font-medium text-foreground">{t.from}</span>
                <ArrowRight className="size-3 shrink-0 text-muted-foreground" aria-label="から" />
                <span className="font-medium text-foreground">{t.to}</span>
                <span className="text-muted-foreground">：{t.who}が進められる</span>
              </li>
            ))}
          </ul>
        </section>
      ) : null}
    </div>
  );
}
