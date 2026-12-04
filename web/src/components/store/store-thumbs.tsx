/// ストアの見本（#1482）。テンプレートの縮小した 1 ページ目と同じく、作り物の絵ではなく中身から描く。
///
/// - スキル: 呼び出しのコマンドと、頼み方の例（チャットの吹き出し）。
/// - アプリ: 画面の見取り図（左にテーブルの切り替え、右に最初のテーブルの実際の列の見出しと空の行）。

import { cn } from "@/lib/utils";
import { FIELD_TYPE_LABELS } from "@/lib/data-view";
import type { AppListing } from "@/lib/store-api";

/// 頼み方の例を「/コマンド」と本文に分ける（コマンドが無ければ本文だけ）。
export function splitExample(text: string): { command: string | null; body: string } {
  const m = /^(\/[^\s]+)\s*(.*)$/s.exec(text.trim());
  return m ? { command: m[1], body: m[2] } : { command: null, body: text.trim() };
}

/// スキルの見本: 左上にコマンド、下に頼み方の例を吹き出しで 2 つまで。
export function SkillThumb({
  name,
  examples,
  large = false,
  className,
}: {
  name: string;
  examples: string[];
  large?: boolean;
  className?: string;
}) {
  const command = examples.map((e) => splitExample(e).command).find(Boolean) ?? `/${name}`;
  const bodies = examples.slice(0, 2).map((e) => splitExample(e).body);
  return (
    <div
      aria-hidden
      className={cn("flex h-full flex-col justify-between bg-muted/40", large ? "p-8" : "p-4", className)}
    >
      <p className={cn("font-mono font-semibold tracking-tight text-foreground", large ? "text-2xl" : "text-[17px]")}>
        {command}
      </p>
      {bodies.length > 0 ? (
        <div className={cn("flex flex-col items-end", large ? "gap-2.5" : "gap-1.5")}>
          {bodies.map((b, i) => (
            <p
              key={`${i}-${b}`}
              className={cn(
                "max-w-[88%] truncate rounded-2xl bg-secondary text-secondary-foreground",
                large ? "px-4 py-2 text-[15px]" : "px-3 py-1.5 text-[12px]",
                i > 0 && "opacity-60",
              )}
            >
              <span className="mr-1 font-mono text-[0.92em] font-medium">{command}</span>
              {b}
            </p>
          ))}
        </div>
      ) : (
        <p className="text-[12px] text-muted-foreground">社内で公開されたスキル</p>
      )}
    </div>
  );
}

/// アプリの見本: 画面の見取り図。テーブルが無ければ、画面・自動の処理・AI の有無を並べる。
export function AppThumb({
  name,
  listing,
  large = false,
  className,
}: {
  name: string;
  listing: AppListing | null;
  large?: boolean;
  className?: string;
}) {
  const tables = listing?.table_schemas?.length
    ? listing.table_schemas
    : (listing?.tables ?? []).map((t) => ({ name: t, fields: [] }));
  const first = tables[0] ?? null;
  const columns = (first?.fields ?? []).slice(0, large ? 6 : 4);
  const rows = large ? 7 : 4;
  return (
    <div aria-hidden className={cn("flex h-full flex-col bg-muted/40", large ? "p-6" : "p-3", className)}>
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-md border bg-background shadow-sm">
        <div
          className={cn(
            "flex items-center justify-between border-b",
            large ? "h-10 px-4 text-sm" : "h-7 px-2.5 text-[11px]",
          )}
        >
          <span className="truncate font-semibold">{name}</span>
          {listing?.tools?.length ? <span className="shrink-0 text-muted-foreground">AI</span> : null}
        </div>
        <div className="flex min-h-0 flex-1">
          {tables.length > 0 ? (
            <ul className={cn("shrink-0 border-r bg-muted/30", large ? "w-44 p-2" : "w-[34%] p-1.5")}>
              {tables.slice(0, large ? 8 : 4).map((t, i) => (
                <li
                  key={t.name}
                  className={cn(
                    "truncate rounded",
                    large ? "px-2.5 py-1.5 text-[13px]" : "px-1.5 py-1 text-[10.5px]",
                    i === 0 ? "bg-background font-medium shadow-sm" : "text-muted-foreground",
                  )}
                >
                  {t.name}
                </li>
              ))}
            </ul>
          ) : null}
          <div className="min-w-0 flex-1">
            {first ? (
              <table className="w-full table-fixed border-collapse">
                <thead>
                  <tr>
                    {(columns.length > 0 ? columns : [{ name: first.name, type: "text" as const }]).map((c) => (
                      <th
                        key={c.name}
                        className={cn(
                          "truncate border-b border-r text-left font-medium last:border-r-0",
                          large ? "px-3 py-2 text-[12.5px]" : "px-1.5 py-1 text-[10px]",
                        )}
                      >
                        {c.name}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {Array.from({ length: rows }).map((_, r) => (
                    <tr key={r}>
                      {(columns.length > 0 ? columns : [null]).map((_, c) => (
                        <td
                          key={c}
                          className={cn("border-b border-r last:border-r-0", large ? "h-8 px-3" : "h-[18px] px-1.5")}
                        >
                          <span
                            className={cn(
                              "block rounded-full bg-muted-foreground/15",
                              large ? "h-1.5" : "h-1",
                              (r + c) % 3 === 0 ? "w-3/4" : (r + c) % 3 === 1 ? "w-1/2" : "w-2/3",
                            )}
                          />
                        </td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <div className={cn("flex h-full flex-col justify-center gap-1 text-muted-foreground", large ? "p-6 text-sm" : "p-3 text-[11px]")}>
                {listing?.has_screen ? <span>画面あり</span> : null}
                {listing?.schedules?.length ? <span>定期実行 {listing.schedules?.length}</span> : null}
                {listing?.tools?.length ? <span>AI のツール {listing.tools?.length}</span> : null}
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

/// 列の型の呼び名（データのテーブルの画面と同じ言葉）。
export function fieldTypeLabel(t: string): string {
  return (FIELD_TYPE_LABELS as Record<string, string>)[t] ?? t;
}
