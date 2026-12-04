"use client";

/// ストアの一覧の行の右に置く見本（#1482）: スキルは頼み方の例をチャットで送った吹き出しで、アプリは入れると
/// できるテーブル（表の名前のタブと列の見出し・型）で見せる。ワークフローはエディタと同じブロック
/// （`WorkflowPreview`）。

import type { AppListing } from "@/lib/store-api";
import { cn } from "@/lib/utils";
import { fieldTypeLabel, splitExample } from "./store-format";

/// スキルの見本: 頼み方の例を、チャットで送った吹き出しのように見せる。
export function SkillThumb({ name, example }: { name: string; example?: string }) {
  const body = example ? splitExample(example).body : "";
  return (
    <div className="flex h-full flex-col justify-end bg-muted/40 p-4">
      <div className="ml-auto max-w-[88%] rounded-2xl rounded-br-md border bg-card px-3.5 py-2.5 text-[12.5px] leading-relaxed shadow-xs [overflow-wrap:anywhere]">
        <span className="mr-1.5 font-mono text-[11.5px] text-muted-foreground">/{name}</span>
        <span className="line-clamp-3 inline">{body}</span>
      </div>
    </div>
  );
}

/// アプリの見本: 入れるとできるテーブル（表の名前のタブと、列の見出し・型）。
export function AppThumb({ listing, name }: { listing: AppListing | null; name: string }) {
  const tables = listing?.table_schemas ?? [];
  const first = tables[0];
  if (!first) {
    return (
      <div className="flex h-full items-center justify-center bg-muted/40 text-[13px] text-muted-foreground">{name}</div>
    );
  }
  const cols = first.fields.slice(0, 4);
  return (
    <div className="flex h-full flex-col bg-muted/40 p-3">
      <div className="flex gap-1 text-[11px]">
        {tables.slice(0, 3).map((t, i) => (
          <span
            key={t.name}
            className={cn(
              "rounded-t-md border border-b-0 px-2 py-1",
              i === 0 ? "bg-card text-foreground" : "border-transparent text-muted-foreground",
            )}
          >
            {t.name}
          </span>
        ))}
      </div>
      <div className="min-h-0 flex-1 overflow-hidden rounded-b-md rounded-tr-md border bg-card">
        <div className="grid text-[11px]" style={{ gridTemplateColumns: `repeat(${Math.max(cols.length, 1)}, minmax(0,1fr))` }}>
          {cols.map((f) => (
            <div key={f.name} className="truncate border-b border-r px-2 py-1.5 font-medium last:border-r-0">
              {f.name}
            </div>
          ))}
          {cols.map((f) => (
            <div key={`${f.name}-t`} className="truncate border-r px-2 py-1.5 text-muted-foreground last:border-r-0">
              {fieldTypeLabel(f.type)}
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
