"use client";

/// テーブルの作業画面（Task 15.5）。テーブル・閲覧者の文脈・保存ビューの一覧を読んでから描く。

import { Database, Loader2 } from "lucide-react";
import { use } from "react";
import * as React from "react";

import { TableWorkspace } from "@/components/data/table-workspace";
import { usePageChrome } from "@/components/shell/page-header-context";
import { EmptyState } from "@/components/ui/empty-state";
import {
  DataApiError,
  getTable,
  getViewerContext,
  listViews,
  type DataTable,
  type DataViewSummary,
  TABLE_NOT_FOUND,
  type TableViewerContext,
} from "@/lib/data-api";

function Pending({ error }: { error: string | null }) {
  usePageChrome(() => ({ back: { href: "/data", label: "テーブル一覧へ" } }), []);
  if (!error) {
    return (
      <div className="flex h-full items-center justify-center gap-2 text-sm text-muted-foreground" role="status">
        <Loader2 className="size-4 animate-spin" aria-hidden />
        読み込み中…
      </div>
    );
  }
  return (
    <div className="flex h-full items-center justify-center p-8">
      <EmptyState icon={Database} title="テーブルを開けません" description={error} />
    </div>
  );
}

/// スキーマの取り直しが一時的に失敗したときの再試行の間隔（1 秒から倍々・上限 30 秒）。
const SCHEMA_RETRY_MS = (attempt: number) => Math.min(30_000, 1_000 * 2 ** attempt);

export default function DataTablePage({ params }: { params: Promise<{ id: string }> }) {
  const { id } = use(params);
  const [table, setTable] = React.useState<DataTable | null>(null);
  const [viewer, setViewer] = React.useState<TableViewerContext | null>(null);
  const [views, setViews] = React.useState<DataViewSummary[]>([]);
  const [error, setError] = React.useState<string | null>(null);

  const reloadViews = React.useCallback(() => {
    listViews(id)
      .then(setViews)
      .catch(() => undefined);
  }, [id]);
  // 追加だけの共有（自分が追加したレコードだけ見られる）では保存ビューを使わない（サーバも一覧を返さない）。
  const loadViews = React.useCallback(
    (v: TableViewerContext): Promise<DataViewSummary[]> => (v.add_only ? Promise.resolve([]) : listViews(id)),
    [id],
  );

  /// スキーマの改訂を受けたとき・読取が 404 になったとき: 列（追加・削除・読めない列）と閲覧者の文脈を取り直す。
  /// テーブルが見えなくなっていれば（共有の解除・削除＝404）ページを「開けません」に切り替える。一時的な失敗
  /// （通信の失敗・5xx・429）は今の表示を保ったまま、間隔を空けて取り直す。グリッドは改訂の後の位置から購読を
  /// 続けるので、同じ `schema.changed` はもう届かない（取り直さないと古い列・閲覧者の文脈のまま残る）。
  const schemaReload = React.useRef<{ gen: number; timer: ReturnType<typeof setTimeout> | null }>({ gen: 0, timer: null });
  const reloadSchema = React.useCallback(() => {
    const r = schemaReload.current;
    if (r.timer) clearTimeout(r.timer);
    r.timer = null;
    const gen = ++r.gen;
    const attempt = (n: number) => {
      Promise.all([getTable(id), getViewerContext(id)])
        .then(([t, v]) => {
          if (gen !== r.gen) return;
          setTable(t);
          setViewer(v);
        })
        .catch((e) => {
          if (gen !== r.gen) return;
          if (e instanceof DataApiError && e.status === 404) {
            setTable(null);
            setViewer(null);
            setError(TABLE_NOT_FOUND);
            return;
          }
          const transient = !(e instanceof DataApiError) || e.status >= 500 || e.status === 429 || e.status === 408;
          if (!transient) return;
          r.timer = setTimeout(() => {
            r.timer = null;
            if (gen === r.gen) attempt(n + 1);
          }, SCHEMA_RETRY_MS(n));
        });
    };
    attempt(0);
  }, [id]);
  // 別のテーブルへ移った・画面を離れた: 予約中の取り直しを止める。
  React.useEffect(() => {
    const r = schemaReload.current;
    return () => {
      r.gen += 1;
      if (r.timer) clearTimeout(r.timer);
      r.timer = null;
    };
  }, [id]);

  React.useEffect(() => {
    let active = true;
    setError(null);
    Promise.all([getTable(id), getViewerContext(id)])
      .then(async ([t, v]) => {
        const vs = await loadViews(v);
        if (!active) return;
        setTable(t);
        setViewer(v);
        setViews(vs);
      })
      .catch((e) => {
        if (!active) return;
        // 存在しない・削除済み・見る権限が無い（サーバはどれも 404）・id の形が違う（400）は同じ文言にする
        // （どれかを言い分けると存在が分かる・A P3）。
        if (e instanceof DataApiError && [400, 404, 410].includes(e.status)) setError(TABLE_NOT_FOUND);
        else setError(e instanceof Error ? e.message : "読み込みに失敗しました");
      });
    return () => {
      active = false;
    };
  }, [id, loadViews]);

  if (!table || !viewer) return <Pending error={error} />;
  return (
    <React.Suspense fallback={<Pending error={null} />}>
      <TableWorkspace
        table={table}
        viewer={viewer}
        views={views}
        onTableChanged={setTable}
        onViewsChanged={reloadViews}
        onSchemaStale={reloadSchema}
      />
    </React.Suspense>
  );
}
