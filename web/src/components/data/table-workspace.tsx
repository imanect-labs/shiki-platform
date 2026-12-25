"use client";

/// テーブルの作業画面（Task 15.5）: ビュー切替・絞り込み/並べ替え・列の表示・グループ化・書式・
/// スキーマ編集・レコード追加と、仮想化グリッド／カード系ビュー。
///
/// 表示の状態（列の順・見出し・幅・非表示・固定・グループ・書式・条件・並べ替え）は**ビューの版**として
/// 保存する（自分のビューは新しい版を追記・他人のビューは「名前を付けて保存」で自分のものにする）。
/// 行は保存ビューでも毎回 `run_query` で**閲覧者本人の権限**で取る（作成者の権限を引き継がない）。

import {
  AlertTriangle,
  CalendarDays,
  Columns3,
  KanbanSquare,
  LayoutGrid,
  Loader2,
  Plus,
  Save,
  Settings2,
  SquareTerminal,
  Share2,
  Table2,
  Upload,
  Workflow,
} from "lucide-react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import * as React from "react";

import { CalendarMonth, GalleryGrid, KanbanBoard } from "@/components/data/card-views";
import { DataGrid, type DataGridHandle, type DataGridStatus } from "@/components/data/data-grid";
import { ExportButton } from "@/components/data/export-button";
import { useLiveAnnouncer } from "@/components/data/live-announcer";
import { ImportDialog, importProgress, useImportJob } from "@/components/data/import-dialog";
import { RecordDialog } from "@/components/data/record-dialog";
import { useFsm } from "@/components/data/transition-editor";
import { SchemaEditor } from "@/components/data/schema-editor";
import { StateFlowEditor } from "@/components/data/state-flow-editor";
import { TableShareDialog } from "@/components/data/table-share-dialog";
import {
  ColumnsControl,
  FilterControl,
  FormatControl,
  GroupControl,
  SortControl,
} from "@/components/data/view-controls";
import { ViewSwitcher } from "@/components/data/view-switcher";
import { ChromeIconButton, usePageChrome } from "@/components/shell/page-header-context";
import { Button } from "@/components/ui/button";
import { SegmentedControl } from "@/components/ui/segmented-control";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { toast } from "@/components/ui/use-toast";
import { useMe } from "@/hooks/use-me";
import { directoryNames, peerColor, type Peer } from "@/lib/data-awareness";
import { useMediaQuery } from "@/hooks/use-media-query";
import {
  DataApiError,
  getView,
  listIndexes,
  promoteIndex,
  type Condition,
  type DataQuery,
  type DataTable,
  type DataViewSummary,
  type GridView,
  type SortKey,
  type TableViewerContext,
  type ViewSpec,
} from "@/lib/data-api";
import {
  buildFilter,
  columnsToConfig,
  defaultSpec,
  effectiveSort,
  isSortable,
  resolveColumns,
  unsortableReason,
  splitFilter,
  type ColumnModel,
  type FilterRow,
} from "@/lib/data-view";

type Loaded = {
  viewId: string | null;
  name: string;
  version: number | null;
  owner: string | null;
  spec: ViewSpec;
  query: DataQuery;
};

/// 同じテーブルを見ている他の人（色はグリッドの枠と同じ・値は含まない）。
function PeerStrip({ peers, label }: { peers: Peer[]; label: (p: Peer) => string }) {
  if (peers.length === 0) return null;
  const shown = peers.slice(0, 4);
  return (
    <div className="flex items-center" data-testid="data-peers" aria-label={`ほかに ${peers.length} 人が表示中`}>
      {shown.map((p) => {
        const text = label(p);
        return (
          <Tooltip key={p.principal}>
            <TooltipTrigger asChild>
              <span
                tabIndex={0}
                className="-ml-1.5 flex size-6 items-center justify-center rounded-full border-2 border-background text-[10px] font-semibold text-white outline-none first:ml-0 focus-visible:ring-2 focus-visible:ring-ring"
                style={{ backgroundColor: peerColor(p.principal) }}
                aria-label={text}
              >
                {text.slice(0, 1)}
              </span>
            </TooltipTrigger>
            <TooltipContent side="bottom">{text}</TooltipContent>
          </Tooltip>
        );
      })}
      {peers.length > shown.length ? (
        <span className="ml-1 text-[11px] text-muted-foreground">+{peers.length - shown.length}</span>
      ) : null}
    </div>
  );
}

/// 追加だけの人の帯の、自分が追加したレコードでできることの 1 文（D-127）。`edit_in` は `move_from` の一部。
function ownRecordsNote(own: { move_from: string[]; edit_in: string[] }, fsmLabel: string): string {
  const quoted = (xs: string[]) => xs.map((x) => `「${x}」`).join("と");
  const cell = `「${fsmLabel}」のセルを開いて進められ`;
  if (own.edit_in.length === 0) return `自分が追加したレコードは、${quoted(own.move_from)}のとき${cell}ます。`;
  if (own.edit_in.length === own.move_from.length) {
    return `自分が追加したレコードは、${quoted(own.move_from)}のあいだ直せ、${cell}ます。`;
  }
  return `自分が追加したレコードは、${quoted(own.move_from)}のとき${cell}、${quoted(own.edit_in)}のあいだは直せます。`;
}

function countLabel(s: DataGridStatus | null): string {
  if (!s) return "";
  const c = s.count;
  if (c && "exact" in c) return `${c.exact.toLocaleString("ja-JP")} 件`;
  if (c && "at_least" in c) return `${c.at_least.toLocaleString("ja-JP")} 件以上`;
  return s.done ? `${s.loaded.toLocaleString("ja-JP")} 件` : "";
}

export function TableWorkspace({
  table,
  viewer,
  views,
  onTableChanged,
  onViewsChanged,
  onSchemaStale,
}: {
  table: DataTable;
  viewer: TableViewerContext;
  views: DataViewSummary[];
  onTableChanged: (t: DataTable) => void;
  onViewsChanged: () => void;
  /// 他の人がスキーマを改訂した（購読の新しい版の `schema.changed`）: テーブルと閲覧者の文脈を取り直す。
  onSchemaStale?: () => void;
}) {
  const me = useMe();
  const router = useRouter();
  const params = useSearchParams();
  const viewParam = params.get("view");
  // 読めない列（古いサーバは名前を返す。新しいサーバは読めない列をスキーマから外して返し、ここは空・2-B-P2-1）。
  const masked = React.useMemo(() => new Set(viewer.masked_fields ?? []), [viewer]);
  const gridRef = React.useRef<DataGridHandle>(null);
  const fsm = useFsm(table, viewer);
  // 閲覧者が読める列（サーバの文言の参照名を表示名に直す）。
  const readableFields = React.useMemo(() => table.schema.fields.filter((f) => !masked.has(f.key)), [table, masked]);

  const [loaded, setLoaded] = React.useState<Loaded>({
    viewId: null,
    name: "既定のビュー",
    version: null,
    owner: null,
    spec: defaultSpec(),
    query: {},
  });
  const [spec, setSpec] = React.useState<ViewSpec>(defaultSpec());
  const [columns, setColumns] = React.useState<ColumnModel[]>([]);
  const [filterRows, setFilterRows] = React.useState<FilterRow[]>([]);
  const [advanced, setAdvanced] = React.useState<Condition | null>(null);
  const [sort, setSort] = React.useState<SortKey[]>([]);
  const [status, setStatus] = React.useState<DataGridStatus | null>(null);
  const [problem, setProblem] = React.useState<
    | { kind: "preparing"; field: string; progress: number | null }
    | { kind: "approval"; field: string; indexed: number; cap: number }
    | { kind: "error"; message: string }
    | null
  >(null);
  const [schemaOpen, setSchemaOpen] = React.useState(false);
  // 状態の進め方（GAP-44）。ワークフローのエディターの案内（`?panel=states`）から開いて来たら、最初から開く。
  const [statesOpen, setStatesOpen] = React.useState(() => params.get("panel") === "states");
  const [recordOpen, setRecordOpen] = React.useState(false);
  const [addedAnnouncer, announceAdded] = useLiveAnnouncer("data-workspace-announce");
  const [viewLoading, setViewLoading] = React.useState(false);
  const [importOpen, setImportOpen] = React.useState(false);
  const [shareOpen, setShareOpen] = React.useState(false);
  // テーブルの共有は owner だけ。ミニアプリ所有のテーブルはアプリのインストールで配るので共有しない（サーバも 403）。
  const canShare = viewer.can_manage && !table.app_id;
  // 追加だけの共有（D-113）: 追加の操作と自分が追加したレコードだけを出す（取込・保存ビューは出さない）。作成者として
  // 許された状態（D-127・`own_records`）では、自分が追加したレコードの状態を進め、直せる。
  const addOnly = viewer.add_only;
  const myId = me.data?.id ?? null;
  const fsmLabel = fsm ? (readableFields.find((f) => f.key === fsm.field)?.display_name || fsm.field) : "";
  const ownRecords = addOnly ? (viewer.own_records ?? null) : null;
  const ownEdit = React.useMemo(
    () => (ownRecords && myId ? { me: myId, moveFrom: ownRecords.move_from, editIn: ownRecords.edit_in } : null),
    [ownRecords, myId],
  );
  const importJob = useImportJob(table.id);
  const [peers, setPeers] = React.useState<Peer[]>([]);
  const [names, setNames] = React.useState<Map<string, string>>(new Map());

  const grid: GridView | null = spec.kind === "grid" ? spec : null;

  /// 読み込んだビューを画面の状態へ展開する。
  const apply = React.useCallback(
    (l: Loaded) => {
      setLoaded(l);
      setSpec(l.spec);
      setColumns(resolveColumns(table.schema.fields, l.spec.kind === "grid" ? l.spec : null, masked));
      const f = splitFilter(l.query.filter);
      setFilterRows(f.rows);
      setAdvanced(f.advanced);
      setSort(l.query.sort ?? []);
      setProblem(null);
    },
    [table.schema.fields, masked],
  );

  // ビューの名前・所有者の解決に使う最新の値（effect の依存には入れない。一覧の再読込でビューを開き直さないため）。
  const latest = React.useRef({ views, loaded });
  React.useEffect(() => {
    latest.current = { views, loaded };
  }, [views, loaded]);

  // ビューの切替（URL の ?view= が正）。
  React.useEffect(() => {
    let active = true;
    if (!viewParam) {
      apply({ viewId: null, name: "既定のビュー", version: null, owner: null, spec: defaultSpec(), query: {} });
      return;
    }
    setViewLoading(true);
    getView(viewParam)
      .then((v) => {
        if (!active) return;
        const { views: list, loaded: cur } = latest.current;
        const summary = list.find((x) => x.id === v.id);
        // 保存した直後は一覧の再読込が間に合わず、新しいビューがまだ一覧に無い。
        // 保存で入れた名前・所有者（同じビューのもの）を、一覧より先に使う。
        const same = cur.viewId === v.id ? cur : null;
        apply({
          viewId: v.id,
          name: same?.name ?? summary?.name ?? "ビュー",
          version: v.version,
          owner: same?.owner ?? summary?.owner ?? null,
          spec: v.display ?? defaultSpec(),
          query: v.query,
        });
      })
      .catch((e) => {
        if (!active) return;
        toast({ variant: "destructive", title: "ビューを開けませんでした", description: e instanceof Error ? e.message : String(e) });
        router.replace(`/data/${table.id}`);
      })
      .finally(() => active && setViewLoading(false));
    return () => {
      active = false;
    };
    // router・toast は開き直しの契機にしない（名前の解決は latest から読む）。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [viewParam, table.id, apply]);

  // スキーマが変わったら列を作り直す（並び・見出し・幅などの今の設定は保つ）。
  React.useEffect(() => {
    setColumns((prev) => {
      const g: GridView = { kind: "grid", columns: columnsToConfig(prev) } as GridView;
      return resolveColumns(table.schema.fields, prev.length ? g : grid, masked);
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [table.schema, masked]);

  const visible = React.useMemo(() => columns.filter((c) => !c.hidden), [columns]);

  // 実行するクエリ（表示する列だけを取る・グループ化の列を並べ替えの先頭に）。
  const query: DataQuery = React.useMemo(() => {
    const filter = buildFilter(filterRows, advanced, columns);
    const s = effectiveSort(spec, sort);
    const select = spec.kind === "grid" ? visible.filter((c) => !c.system).map((c) => c.key) : undefined;
    return {
      ...(filter ? { filter } : {}),
      ...(s.length ? { sort: s } : {}),
      ...(select ? { select } : {}),
    };
  }, [filterRows, advanced, columns, spec, sort, visible]);

  // 保存する本文（列の設定はビューごと）。
  const body = React.useMemo(() => {
    const display: ViewSpec =
      spec.kind === "grid" ? { ...spec, columns: columnsToConfig(columns) } : spec;
    const filter = buildFilter(filterRows, advanced, columns);
    const q: DataQuery = { ...(filter ? { filter } : {}), ...(sort.length ? { sort } : {}) };
    return { table_id: table.id, query: q, display };
  }, [spec, columns, filterRows, advanced, sort, table.id]);

  const savedBody = React.useMemo(() => {
    const display: ViewSpec =
      loaded.spec.kind === "grid"
        ? {
            ...loaded.spec,
            columns: columnsToConfig(
              resolveColumns(table.schema.fields, loaded.spec, masked),
            ),
          }
        : loaded.spec;
    const f = splitFilter(loaded.query.filter);
    const filter = buildFilter(f.rows, f.advanced, columns);
    const q: DataQuery = {
      ...(filter ? { filter } : {}),
      ...(loaded.query.sort?.length ? { sort: loaded.query.sort } : {}),
    };
    return { table_id: table.id, query: q, display };
  }, [loaded, table, masked, columns]);
  const dirty = JSON.stringify(body) !== JSON.stringify(savedBody);
  const mine = loaded.viewId !== null && loaded.owner === me.data?.id;

  // 並べ替えの矢印（代替列で並べている列にも出す）。
  const sortState = React.useMemo(() => {
    const m = new Map<string, "asc" | "desc">();
    for (const k of effectiveSort(spec, sort)) {
      for (const c of columns) {
        if ((c.sortBy ?? c.key) === k.field && !m.has(c.key)) m.set(c.key, k.descending ? "desc" : "asc");
      }
    }
    return m;
  }, [spec, sort, columns]);

  const onHeaderClick = React.useCallback(
    (key: string) => {
      const c = columns.find((x) => x.key === key);
      if (!c) return;
      // 並べ替えできない列（複数選択・リンク・索引のない派生列）はサーバへ送らず理由を出す（送ると 400 で
      // 表が消えていた・A-7）。代替列（sort_by）で並べる列は代替列で判断する。
      const target = c.sortBy ? columns.find((x) => x.key === c.sortBy) ?? c : c;
      if (!isSortable(target)) {
        toast({ title: `「${c.label}」では並べ替えできません`, description: unsortableReason(target) });
        return;
      }
      const field = c.sortBy ?? c.key;
      setSort((s) => {
        const cur = s.find((k) => k.field === field);
        // 昇順 → 降順 → 解除。
        if (!cur) return [{ field, descending: false }];
        if (!cur.descending) return [{ field, descending: true }];
        return [];
      });
    },
    [columns],
  );

  const onColumnResize = React.useCallback((key: string, width: number) => {
    setColumns((cs) => cs.map((c) => (c.key === key ? { ...c, width: Math.round(width) } : c)));
  }, []);

  const onColumnMove = React.useCallback((fromKey: string, toKey: string) => {
    setColumns((cs) => {
      const from = cs.findIndex((c) => c.key === fromKey);
      const to = cs.findIndex((c) => c.key === toKey);
      if (from < 0 || to < 0) return cs;
      const next = [...cs];
      const [m] = next.splice(from, 1);
      next.splice(to, 0, m);
      return next;
    });
  }, []);

  const onQueryError = React.useCallback((e: Error) => {
    if (e instanceof DataApiError) {
      const p = e.indexPreparing;
      if (p) return setProblem({ kind: "preparing", ...p });
      const a = e.approvalRequired;
      if (a) return setProblem({ kind: "approval", ...a });
      // テーブルが見つからない（共有が外れた・削除された＝404）・使えない列（403 field_unavailable）は
      // グリッドが本文で案内する（上の帯と二重に出さない）。404 はテーブルと閲覧者の文脈を取り直させ、
      // 本当に見えなくなっていればページごと「開けません」に切り替える（編集・取込の操作を残さない）。
      if (e.status === 404) {
        onSchemaStale?.();
        return setProblem(null);
      }
      if (e.fieldUnavailable) return setProblem(null);
    }
    setProblem({ kind: "error", message: e.message });
  }, [onSchemaStale]);

  // グリッドは条件の誤り（400 の構造化した理由）・時間切れ（503）を表の中で出すので、上の帯と二重に出さない。
  const onGridError = React.useCallback(
    (e: Error) => {
      if (e instanceof DataApiError && (e.status === 400 || e.readTimeout)) return setProblem(null);
      onQueryError(e);
    },
    [onQueryError],
  );

  // 条件・並べ替えを変えたら前の案内は捨てる（新しいクエリの結果で改めて決まる）。
  const queryKey = JSON.stringify(query);
  React.useEffect(() => setProblem(null), [queryKey]);

  // 索引の準備中は進捗を読み直し、整ったら読み直す。
  React.useEffect(() => {
    if (problem?.kind !== "preparing") return;
    const t = window.setInterval(async () => {
      try {
        const o = await listIndexes(table.id);
        const st = o.fields.find((f) => f.field === problem.field)?.status;
        if (st === "active") {
          setProblem(null);
          gridRef.current?.reload();
        } else {
          setProblem({ ...problem, progress: o.backfill_progress ?? problem.progress });
        }
      } catch {
        // 次の周期で再試行する。
      }
    }, 2000);
    return () => window.clearInterval(t);
  }, [problem, table.id]);

  const approve = async () => {
    if (problem?.kind !== "approval") return;
    try {
      const r = await promoteIndex(table.id, problem.field, true);
      setProblem(r.status === "active" ? null : { kind: "preparing", field: problem.field, progress: r.progress ?? null });
      if (r.status === "active") gridRef.current?.reload();
    } catch (e) {
      toast({ variant: "destructive", title: "索引を作れませんでした", description: e instanceof Error ? e.message : String(e) });
    }
  };

  // 取込が終わったら表を読み直す（取り込んだ行を見せる）。
  const importStatus = importJob.status?.status;
  const prevImportStatus = React.useRef(importStatus);
  React.useEffect(() => {
    const prev = prevImportStatus.current;
    prevImportStatus.current = importStatus;
    if (prev === importStatus) return;
    // 画面を開いて最初に見た進捗がもう「完了」のとき（CSV から作った直後など）は、表の最初の読込が取込の完了より
    // 先に始まったかもしれず、時刻では確かめられない。完了を見たら必ず読み直す（1 回だけ・同じタブで覚えている取込のみ）。
    // 終わりの通知は、直前（1 分以内）に終わった取込のときだけ出す（開き直すたびに古い通知を出さない）。
    let announce = true;
    if (!prev) {
      if (importStatus !== "done" && importStatus !== "indexing") return;
      const at = importJob.status?.finished_at;
      announce = !at || Math.abs(Date.now() - Date.parse(at)) < 60_000;
    }
    if (importStatus === "done" || importStatus === "indexing") {
      if (prev !== "indexing") gridRef.current?.reload();
      if (importStatus === "done" && !importOpen && announce) {
        const s = importJob.status;
        toast({
          title: "取込が終わりました",
          description: s ? `${s.rows_applied.toLocaleString("ja-JP")} 行を取り込みました` : undefined,
        });
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [importStatus]);

  // 他の人の表示名（初めて誰かが現れたときに 1 回だけ引く）。
  React.useEffect(() => {
    if (peers.length === 0 || peers.every((p) => names.has(p.principal))) return;
    let active = true;
    void directoryNames().then((m) => active && setNames(m));
    return () => {
      active = false;
    };
  }, [peers, names]);
  const peerLabel = React.useCallback(
    (p: Peer) => {
      const who = names.get(p.principal) ?? "他のユーザー";
      const col = p.field ? columns.find((c) => c.key === p.field)?.label : null;
      return col ? `${who}（「${col}」を選択中）` : `${who}（行を選択中）`;
    },
    [names, columns],
  );

  const switchKind = (kind: ViewSpec["kind"]) => {
    if (kind === spec.kind) return;
    const selectCol = columns.find((c) => c.field?.type === "select");
    const dateCol = columns.find((c) => c.field?.type === "date" || c.field?.type === "date_time");
    const firstText = columns.find((c) => !c.system)?.key;
    const cards = columns.filter((c) => !c.system && !c.hidden).slice(0, 4).map((c) => c.key);
    if (kind === "grid") setSpec({ kind: "grid", columns: columnsToConfig(columns), row_height: grid?.row_height ?? "short" });
    if (kind === "kanban" && selectCol) setSpec({ kind: "kanban", group_field: selectCol.key, card_fields: cards.filter((k) => k !== selectCol.key) });
    if (kind === "gallery") setSpec({ kind: "gallery", title_field: firstText, card_fields: cards.slice(1) });
    if (kind === "calendar") setSpec({ kind: "calendar", date_field: dateCol?.key ?? "_created_at", title_field: firstText });
  };
  const canKanban = columns.some((c) => c.field?.type === "select");
  const narrow = useMediaQuery("(max-width: 639.98px)");
  const kindOptions = [
    { value: "grid", label: "表", icon: Table2, testId: "view-kind-grid" },
    // カンバンは単一選択の列が要る（無いテーブルでは出さない）。
    ...(canKanban ? [{ value: "kanban", label: "カンバン", icon: KanbanSquare }] : []),
    { value: "gallery", label: "カード", icon: LayoutGrid },
    { value: "calendar", label: "カレンダー", icon: CalendarDays },
  ];

  usePageChrome(
    () => ({
      title: table.name,
      subtitle: loaded.viewId ? loaded.name : undefined,
      back: { href: "/data", label: "テーブル一覧へ" },
      // PC はバー右・スマホは右上に出る。
      actions: canShare ? (
        <ChromeIconButton label="テーブルを共有" onClick={() => setShareOpen(true)} data-testid="table-share-open">
          <Share2 aria-hidden />
        </ChromeIconButton>
      ) : undefined,
    }),
    [table.name, loaded.viewId, loaded.name, canShare],
  );

  const err = (e: Error) => onQueryError(e);
  const labelOf = (key: string) => columns.find((c) => c.key === key)?.label ?? key;
  // 索引の準備中・承認待ちは失敗ではなく「待ち」。グリッドは直前の行を薄く残して進捗を出す。
  const waiting =
    problem?.kind === "preparing"
      ? { message: `「${labelOf(problem.field)}」で並べ替え・絞り込みできるよう準備中です`, progress: problem.progress }
      : problem?.kind === "approval"
        ? { message: `「${labelOf(problem.field)}」の索引の承認を待っています`, progress: null }
        : null;

  return (
    <div className="flex h-full min-h-0 flex-col gap-2 px-3 pb-3 pt-2 md:px-5 md:pt-4">
      {/* スマホのシェルのヘッダは題名を出さないので、テーブル名をここに出す（A P3）。 */}
      <div className="min-w-0 md:hidden">
        <h1 className="truncate text-lg font-semibold leading-tight" data-testid="data-table-title">
          {table.name}
        </h1>
        {loaded.viewId ? <p className="truncate text-xs text-muted-foreground">{loaded.name}</p> : null}
      </div>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1.5">
        {addOnly ? null : (
          <>
            <ViewSwitcher
              table={table}
              views={views}
              current={loaded}
              mine={mine}
              dirty={dirty}
              body={body}
              onOpen={(id) => router.push(id ? `/data/${table.id}?view=${id}` : `/data/${table.id}`)}
              onSaved={(id, version, name) => {
                onViewsChanged();
                setLoaded((l) => ({ ...l, viewId: id, version, name, owner: me.data?.id ?? l.owner, spec: body.display, query: body.query }));
                if (id !== loaded.viewId) router.replace(`/data/${table.id}?view=${id}`);
              }}
            />
            {viewLoading ? <Loader2 className="size-4 animate-spin text-muted-foreground" aria-label="ビューを読み込み中" /> : null}
            <div className="mx-0.5 hidden h-5 w-px bg-border sm:block" aria-hidden />
          </>
        )}
        <div className="flex items-center gap-0.5 overflow-x-auto scrollbar-none max-sm:-mx-1 max-sm:w-full max-sm:px-1">
          <FilterControl
            columns={columns}
            rows={filterRows}
            onChange={setFilterRows}
            advanced={advanced !== null}
            onClearAdvanced={() => setAdvanced(null)}
          />
          <SortControl columns={columns} sort={sort} maxKeys={4 - (grid?.group_by?.length ?? 0)} onChange={setSort} />
          {spec.kind === "grid" ? (
            <>
              <ColumnsControl columns={columns} onChange={setColumns} />
              <GroupControl
                columns={columns}
                groups={grid?.group_by ?? []}
                onChange={(group_by) => setSpec({ ...(spec as GridView), kind: "grid", group_by } as ViewSpec)}
              />
              <FormatControl
                columns={columns}
                formats={grid?.conditional_format ?? []}
                onChange={(conditional_format) =>
                  setSpec({ ...(spec as GridView), kind: "grid", conditional_format } as ViewSpec)
                }
              />
            </>
          ) : null}
          {viewer.can_manage ? (
            <Button
              variant="ghost"
              size="sm"
              className="h-8 gap-1.5 px-2.5 text-[13px]"
              onClick={() => setSchemaOpen(true)}
              data-testid="schema-editor-open"
            >
              <Settings2 className="size-4" aria-hidden />
              <span className="max-sm:sr-only">列の編集</span>
            </Button>
          ) : null}
          {viewer.can_manage ? (
            <Button
              variant="ghost"
              size="sm"
              className="h-8 gap-1.5 px-2.5 text-[13px]"
              onClick={() => setStatesOpen(true)}
              data-testid="state-flow-open"
            >
              <Workflow className="size-4" aria-hidden />
              <span className="max-sm:sr-only">状態の進め方</span>
            </Button>
          ) : null}
        </div>
        <div className="ml-auto flex items-center gap-2 max-sm:w-full max-sm:justify-end">
          {spec.kind === "grid" ? <PeerStrip peers={peers} label={peerLabel} /> : null}
          {spec.kind === "grid" && (status?.sortPrecision === "prefix" || status?.sortDegraded) ? (
            <Tooltip>
              <TooltipTrigger asChild>
                <span
                  tabIndex={0}
                  className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] text-muted-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  data-testid="data-sort-warning"
                >
                  <AlertTriangle className="size-3" aria-hidden />
                  {status?.sortPrecision === "prefix" ? "並び順は概算" : "並べ替えに時間がかかります"}
                </span>
              </TooltipTrigger>
              <TooltipContent side="bottom" className="max-w-72">
                {status?.sortPrecision === "prefix"
                  ? "長い値の列で並べているため、並び順は先頭の一部の文字で決まります（同じ書き出しの値どうしは完全な順になりません）。完全な順が要るときは短いコードや読み仮名の列で並べてください。"
                  : "この並べ替えの組み合わせ用の索引を準備しています。深いページほど読み込みが遅くなります。"}
              </TooltipContent>
            </Tooltip>
          ) : null}
          {spec.kind === "grid" ? (
            // 件数は表の読み込みの状態から出す（カード系の表示は自分の件数を出す。表の件数を残さない・A P3）。
            <span className="whitespace-nowrap text-xs tabular-nums text-muted-foreground" data-testid="data-count" aria-live="polite">
              {countLabel(status)}
            </span>
          ) : null}
          {narrow ? (
            // 狭い画面はセグメントの文字が折り返すので、選択式にする。
            <Select value={spec.kind} onValueChange={(v) => switchKind(v as ViewSpec["kind"])}>
              <SelectTrigger aria-label="表示形式" className="h-8 w-auto min-w-24 gap-1.5 whitespace-nowrap text-[13px]">
                <SelectValue />
              </SelectTrigger>
              {/* 一覧は選択欄（狭い）の幅に揃えず、項目の幅に合わせる（「カレンダー」が折り返していた・3-A-5）。 */}
              <SelectContent className="w-auto min-w-[var(--radix-select-trigger-width)]">
                {kindOptions.map((o) => (
                  <SelectItem key={o.value} value={o.value} className="whitespace-nowrap">
                    <span className="inline-flex items-center gap-1.5 whitespace-nowrap">
                      <o.icon className="size-3.5" aria-hidden />
                      {o.label}
                    </span>
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          ) : (
            <SegmentedControl
              aria-label="表示形式"
              size="sm"
              value={spec.kind}
              onValueChange={(v) => switchKind(v as ViewSpec["kind"])}
              options={kindOptions}
            />
          )}
          {/* このテーブルを SQL で問い合わせる（結合・集計）。読める人なら誰でも使える。 */}
          <Button variant="ghost" size="sm" className="h-8 gap-1.5 px-2.5 text-[13px]" asChild>
            <Link href={`/data/sql?table=${table.id}`} data-testid="open-sql-table" aria-label="SQL で問い合わせる">
              <SquareTerminal className="size-4" aria-hidden />
              <span className="max-sm:sr-only">SQL</span>
            </Link>
          </Button>
          <ExportButton table={table} masked={masked} />
          {viewer.can_edit ? (
            <Button
              variant="ghost"
              size="sm"
              className="h-8 gap-1.5 px-2.5 text-[13px]"
              onClick={() => setImportOpen(true)}
              data-testid="import-open"
              aria-label={importJob.running ? "CSV の取込（進行中）" : "CSV から取り込む"}
            >
              {importJob.running ? (
                <Loader2 className="size-4 animate-spin text-primary" aria-hidden />
              ) : (
                <Upload className="size-4" aria-hidden />
              )}
              <span className="max-sm:sr-only">
                {importJob.running && importJob.status
                  ? `取込中${(() => {
                      const p = importProgress(importJob.status);
                      return p == null ? "" : ` ${Math.round(p * 100)}%`;
                    })()}`
                  : "取り込む"}
              </span>
            </Button>
          ) : null}
          {viewer.can_add ? (
            <Button size="sm" className="h-8" onClick={() => setRecordOpen(true)} data-testid="add-record">
              <Plus className="size-4" aria-hidden />
              <span className="max-sm:sr-only">レコード</span>
            </Button>
          ) : null}
        </div>
      </div>

      {addOnly ? (
        <p className="text-xs text-muted-foreground" data-testid="data-add-only-note">
          このテーブルは「追加だけ」で共有されています。表示しているのは、自分が追加したレコードと、個別に共有されたレコードです。
          {ownRecords ? ownRecordsNote(ownRecords, fsmLabel) : ""}
        </p>
      ) : null}

      {problem && !(problem.kind === "preparing" && spec.kind === "grid") ? (
        <div
          role="status"
          className="flex items-center gap-2 rounded-lg border px-3 py-2 text-xs"
          style={{
            borderColor: "color-mix(in oklab, var(--season-autumn) 40%, transparent)",
            backgroundColor: "color-mix(in oklab, var(--season-autumn) 8%, transparent)",
          }}
          data-testid="data-problem"
        >
          {problem.kind === "preparing" ? (
            <>
              <Loader2 className="size-4 shrink-0 animate-spin" aria-hidden />
              <span className="flex-1">
                「{columns.find((c) => c.key === problem.field)?.label ?? problem.field}」で並べ替え・絞り込みできるよう準備しています
                {problem.progress != null ? `（${Math.round(problem.progress * 100)}%）` : ""}。完了すると自動で表示します。
              </span>
            </>
          ) : problem.kind === "approval" ? (
            <>
              <AlertTriangle className="size-4 shrink-0" aria-hidden />
              <span className="flex-1">
                「{columns.find((c) => c.key === problem.field)?.label ?? problem.field}」で並べ替え・絞り込みするには索引が要ります（索引 {problem.indexed} / 上限 {problem.cap} 列）。
                {viewer.can_manage ? "" : " テーブルの管理者に依頼してください。"}
              </span>
              {viewer.can_manage ? (
                <Button size="sm" variant="outline" className="h-7 text-xs" onClick={approve}>
                  承認して索引を作る
                </Button>
              ) : null}
            </>
          ) : (
            <>
              <AlertTriangle className="size-4 shrink-0" aria-hidden />
              <span className="flex-1">{problem.message}</span>
              <Button size="sm" variant="ghost" className="h-7 text-xs" onClick={() => setProblem(null)}>
                閉じる
              </Button>
            </>
          )}
        </div>
      ) : null}

      <div className="min-h-0 flex-1">
        {spec.kind === "grid" ? (
          visible.length === 0 ? (
            <div className="flex h-full flex-col items-center justify-center gap-3 rounded-lg border border-dashed text-sm text-muted-foreground">
              <Columns3 className="size-6" aria-hidden />
              表示する列がありません
            </div>
          ) : (
            <DataGrid
              ref={gridRef}
              tableId={table.id}
              columns={visible}
              query={query}
              grid={grid}
              canEdit={viewer.can_edit}
              sortState={sortState}
              onHeaderClick={onHeaderClick}
              onColumnResize={onColumnResize}
              onColumnMove={onColumnMove}
              onQueryError={onGridError}
              onStatus={setStatus}
              waiting={waiting}
              // 利用者の並べ替え・絞り込みを索引の自動昇格の契機にする（/data のグリッドからだけ）。
              promoteIndexes
              onPeers={setPeers}
              importing={importJob.running}
              onAddRecord={() => setRecordOpen(true)}
              addOnly={addOnly}
              ownEdit={ownEdit}
              fields={readableFields}
              fsm={fsm}
              onSchemaChanged={onSchemaStale}
              schemaVersion={table.schema_version}
            />
          )
        ) : spec.kind === "kanban" ? (
          <KanbanBoard tableId={table.id} spec={spec} columns={columns} query={query} onError={err} />
        ) : spec.kind === "gallery" ? (
          <GalleryGrid tableId={table.id} spec={spec} columns={columns} query={query} onError={err} />
        ) : (
          <CalendarMonth tableId={table.id} spec={spec} columns={columns} query={query} onError={err} onSpecChange={setSpec} />
        )}
      </div>

      {dirty && loaded.viewId && !mine ? (
        <p className="text-[11px] text-muted-foreground">
          <Save className="mr-1 inline size-3" aria-hidden />
          このビューは他の人のものです。変更は「名前を付けて保存」で自分のビューにできます（元のビューは変わりません）。
        </p>
      ) : null}

      {viewer.can_edit ? (
        <ImportDialog open={importOpen} onOpenChange={setImportOpen} table={table} job={importJob} />
      ) : null}
      {canShare ? (
        <TableShareDialog
          open={shareOpen}
          onOpenChange={setShareOpen}
          tableId={table.id}
          name={table.name}
          shareUrl={typeof window === "undefined" ? undefined : `${window.location.origin}/data/${table.id}`}
        />
      ) : null}
      <SchemaEditor open={schemaOpen} onOpenChange={setSchemaOpen} table={table} onSaved={onTableChanged} />
      <StateFlowEditor
        open={statesOpen}
        onOpenChange={(o) => {
          setStatesOpen(o);
          // 案内のリンクで開いたときの印（?panel=states）は、閉じたら外す（再読み込みで開き直さない）。
          if (!o && params.get("panel")) router.replace(viewParam ? `/data/${table.id}?view=${viewParam}` : `/data/${table.id}`);
        }}
        table={table}
        onSaved={onTableChanged}
        // 状態の進め方の画面は、保存していない変更を確かめてから自分で閉じる（onOpenChange で ?panel=states も外す）。
        onOpenSchema={() => setSchemaOpen(true)}
        onOpenShare={canShare ? () => setShareOpen(true) : undefined}
      />
      {addedAnnouncer}
      <RecordDialog
        open={recordOpen}
        onOpenChange={setRecordOpen}
        table={table}
        masked={masked}
        fsm={fsm}
        onCreated={() => {
          gridRef.current?.reload();
          // 表示形式（表・カンバン・カード・カレンダー）と表の有無によらず知らせる。
          announceAdded("レコードを 1 件追加しました");
        }}
      />
    </div>
  );
}
