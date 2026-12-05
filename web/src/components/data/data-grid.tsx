"use client";

/// 構造化データの仮想化グリッド（Task 15.5・glide-data-grid）。
///
/// - **keyset カーソルで無限スクロール**: 先頭ページを取ってすぐ描き、見えている範囲が読み込み済みの
///   末尾に近づいたら `next_cursor` で次のページを取る（OFFSET を使わないので何ページ目でも同じコスト）。
///   行は `csv-grid.tsx` と同じく canvas で仮想化して描く（DOM は見えている分だけ）。
/// - **セル編集は `rev` の楽観ロック**: 書いた値を先に見せ、409（他の人が先に更新）はその行を読み直す。
/// - **変更の購読（SSE）**: 先頭ページの `snapshot_seq` から購読し、`(record_id, rev)` で冪等に適用する
///   （手元の rev 以下・派生値だけの再配信で rev 未満は捨てる）。手元に無い行の出現は件数だけ数えて
///   「読み込む」を出す（並び順の途中に勝手に差し込まない）。`stream.reset` は手元を捨てて読み直す
///   （権限の変更 `authz_changed`・テーブルの削除は直前の行を薄く残さず**即時に消して**から読み直す）。
///   購読が 403 などで繋ぎ直せなくなったら止め、REST で原因を確かめて案内する（再接続の嵐にしない）。
/// - **awareness**: 選んでいるセルの位置（行 id・列の参照名だけ・値なし）を送り、他の人の位置を色付きの
///   枠で描く（data-platform §9.5）。
/// - 行グループ化は並べ替えの先頭キーで区切った見出し行、条件付き書式は表示中の値で評価する。

import "@glideapps/glide-data-grid/dist/index.css";

import {
  CompactSelection,
  DataEditor,
  GridCellKind,
  type DataEditorRef,
  type EditableGridCell,
  type GridCell,
  type GridColumn,
  type GridSelection,
  type Item,
  type ProvideEditorCallbackResult,
  type Rectangle,
  type TextCell,
  type Theme,
} from "@glideapps/glide-data-grid";
import { AlertTriangle, Loader2, Plus, RefreshCw, Trash2, WifiOff } from "lucide-react";
import * as React from "react";
import { flushSync } from "react-dom";

import { resolveColor, useGlideTheme } from "@/components/csv/glide-theme";
import { type A11yRow, GridA11yTable } from "@/components/data/grid-a11y-table";
import { makeGridTextEditor, useGridTypeAhead } from "@/components/data/grid-text-editor";
import { useLiveAnnouncer } from "@/components/data/live-announcer";
import { isRefField, refCellEditor, type RefCellPayload } from "@/components/data/ref-picker";
import {
  transitionCellEditor,
  transitionErrorMessage,
  type FsmInfo,
} from "@/components/data/transition-editor";
import { ConfirmDialog } from "@/components/drive/dialogs";
import { cn } from "@/lib/utils";
import { toast } from "@/components/ui/use-toast";
import {
  AWARENESS_HEARTBEAT_MS,
  PEER_TTL_MS,
  peerColor,
  withAlpha,
  type Peer,
} from "@/lib/data-awareness";
import {
  DataApiError,
  deleteRecord,
  getAllowedTransitions,
  getRecord,
  getViewerContext,
  postAwareness,
  runQuery,
  subscribeRecords,
  TABLE_NOT_FOUND,
  transitionRecord,
  updateRecord,
  type RecordSubscription,
  type CountResult,
  type DataQuery,
  type DataRecord,
  type FieldDef,
  type GridView,
  type QueryResult,
} from "@/lib/data-api";
import {
  cellValue,
  displayCell,
  fileRefIds,
  FORMAT_COLORS,
  formatFor,
  formatValue,
  isEditable,
  parseInput,
  roleRefIds,
  userRefIds,
  withFieldLabels,
  type ColumnModel,
} from "@/lib/data-view";
import { cachedNodeName } from "@/lib/node-name-cache";
import { cachedRoleName, resolveRoleNames } from "@/lib/role-names";
import { cachedUserName, resolveUserNames } from "@/lib/user-names";
import { useFileNames } from "./use-file-names";

/// 先頭ページは小さく（初回描画を速く）、以降は上限いっぱいで取る。
const FIRST_PAGE = 100;
const NEXT_PAGE = 200;
/// 読み込み済みの末尾からこの行数以内が見えたら次のページを取る。
const PREFETCH_ROWS = 120;
/// ファイルの列の名前を引く範囲: 見えている行の前後に足す行数と、範囲を丸める単位（スクロールのたびに範囲を
/// 変えない）。名前は見えている範囲の行のものだけを引き、引き直す（読み込んだ全部の行を引き直し続けない・GAP-150）。
const FILE_NAME_OVERSCAN = 50;
const FILE_NAME_STEP = 25;

/// 表示行の `window`（表示行の位置の範囲）に出る行（群の見出しは見出しの文字を作った行）。
function rowsInWindow(display: readonly DisplayRow[], source: readonly DataRecord[], window: { from: number; to: number }): DataRecord[] {
  const out: DataRecord[] = [];
  for (let i = Math.max(0, window.from); i < Math.min(display.length, window.to); i++) {
    const d = display[i];
    const r = source[d.kind === "row" ? d.index : d.first];
    if (r) out.push(r);
  }
  return out;
}
/// 続きがあるときに末尾に置く「読み込み中」の行数。
const LOADING_ROWS = 20;

const ROW_HEIGHTS = { short: 34, medium: 56, tall: 88 } as const;

const GRID_KEYBINDINGS = { activateCell: " |Enter|shift+Enter|F2", delete: "Backspace|Delete" } as const;
/// glide が canvas の中に置く読み上げ用の表は止め、canvas の外の GridA11yTable で公開する（#116）。
const GLIDE_EXPERIMENTAL = { disableAccessibilityTree: true } as const;
/// 読み上げ用の表に出す行数の上限。見えている行は全部出す（行の高さ 34px で 17,000px の画面まで）。
/// 範囲の情報が壊れたときに全件を描かないための安全弁。
const A11Y_MAX_ROWS = 500;

/// glide は window の click を MouseEvent か TouchEvent だと決めつけて座標を読む。Radix の Switch・Checkbox が
/// フォームへの反映に送る合成の click（素の Event）で `changedTouches[0]` が無く TypeError になっていた
/// （取込のダイアログの「不合格の行があれば何も取り込まない」・A P3）。座標の無い合成の click は、対象の
/// 要素（React は document で受ける）に届いた後、window の glide へは流さない。
function useGuardSyntheticClicks() {
  React.useEffect(() => {
    const guard = (ev: Event) => {
      if (ev instanceof MouseEvent) return;
      if (typeof TouchEvent !== "undefined" && ev instanceof TouchEvent) return;
      ev.stopPropagation();
    };
    document.addEventListener("click", guard);
    return () => document.removeEventListener("click", guard);
  }, []);
}

type DisplayRow =
  /// `open`: 読み込んだ最後の行を含む群（続きのページにまだ同じ群の行があり得る）。並びは群の順なので、
  /// それ以外の群の件数は確定している。
  /// `first`: 群の見出しの文字を作った行（群の最初の行・ファイル名を引く対象を決めるのに使う）。
  | { kind: "group"; level: number; key: string; label: string; count: number; open: boolean; first: number }
  | { kind: "row"; index: number };

export type DataGridHandle = {
  /// 手元を捨てて先頭から読み直す。
  reload: () => void;
};

export type DataGridStatus = {
  loaded: number;
  done: boolean;
  count: CountResult | null;
  firstRenderMs: number | null;
  /// 並べ替えが索引の先頭の一部の文字で決まる（長い値は完全な順にならない・data-platform §3.3）。
  sortPrecision?: "exact" | "prefix" | null;
  /// この並べ替えの組み合わせは複合索引の準備中で、深いページほど遅い（§5.3）。
  sortDegraded?: boolean;
};

type Props = {
  tableId: string;
  /// 表示する列（非表示を除いた表示順）。
  columns: ColumnModel[];
  /// 実行するクエリ（`cursor` と `limit` はグリッドが決める）。
  query: DataQuery;
  grid: GridView | null;
  canEdit: boolean;
  /// 現在の並べ替え（見出しの矢印）。
  sortState: Map<string, "asc" | "desc">;
  onHeaderClick?: (key: string) => void;
  onColumnResize?: (key: string, width: number, done: boolean) => void;
  onColumnMove?: (fromKey: string, toKey: string) => void;
  onHeaderMenu?: (key: string, bounds: Rectangle) => void;
  /// 読み込みの失敗（索引の準備中・承認待ちを含む）。画面側が案内を出す。
  onQueryError?: (e: DataApiError | Error) => void;
  onStatus?: (s: DataGridStatus) => void;
  /// ページの取り方の差し替え（ミニアプリの ```data_grid は保存ビューの束縛で取る）。指定すると
  /// 件数・変更の購読はしない（読み取り専用の埋め込み表）。
  fetchPage?: (cursor: string | null, limit: number) => Promise<QueryResult>;
  /// 枠線・角丸を付けない（埋め込み先が枠を持つとき）。
  bare?: boolean;
  /// 索引の準備中・承認待ちの案内（失敗ではない待ちの状態・整ったら呼び出し側が `reload` する）。
  waiting?: { message: string; progress: number | null } | null;
  /// 未索引の列での並べ替え・絞り込みを索引の自動昇格の契機にする（/data の画面で利用者が操作したときだけ・
  /// data-platform §10）。埋め込み（`fetchPage`）では使わない。
  promoteIndexes?: boolean;
  /// 他ユーザーの位置が変わった（ツールバーに顔ぶれを出すため）。
  onPeers?: (peers: Peer[]) => void;
  /// 自分の取込の最中（取り込んだ行の出現を「新しいレコード」と数えない・終わったら呼び出し側が読み直す）。
  importing?: boolean;
  /// 行が 1 件も無いときの「レコードを追加」（編集できる人と、追加だけの人）。
  onAddRecord?: () => void;
  /// 追加だけで共有されている（D-113）: 編集はできないが追加はでき、見えるのは自分が追加したレコードだけ。
  addOnly?: boolean;
  /// 追加だけの人が自分のレコードで状態を進められる・直せる状態（D-127・サーバの閲覧者の文脈 `own_records`）。
  /// 自分（`me`）が追加した行のうち、状態が `moveFrom` の行の状態のセルと、`editIn` の行の直接入力できるセルだけを
  /// 開けるようにする（実際に書けるかはサーバが行ごとに決める）。
  ownEdit?: { me: string; moveFrom: readonly string[]; editIn: readonly string[] } | null;
  /// 閲覧者が読めるスキーマの列（サーバの文言の参照名を表示名に直す・非表示の列を含む）。
  fields?: readonly FieldDef[];
  /// FSM の状態の列（セルは「進める先」のメニューで開き、遷移 API を呼ぶ・2-C-P2-4）。
  fsm?: FsmInfo | null;
  /// 購読で新しい版の `schema.changed` を受けた（読み込み済みの版以下では呼ばない・呼び出し側がテーブルのスキーマ・閲覧者の文脈を取り直す・§9.3）。
  onSchemaChanged?: () => void;
  /// 画面が持っているテーブルのスキーマの版（`schema_version`）。読み始めた時点の版以下の `schema.changed`
  /// （読取の時点でまだ採番されていなかった、読み込み済みの改訂）では読み直さない。
  schemaVersion?: number;
};

/// 新しい行の判定で見込む端末とサーバの時計のずれ。
const CLOCK_SKEW_MS = 5_000;

/// 行の削除の同時実行数（多数の行を選んで消しても、ブラウザ・サーバへ一度に投げない）。
const DELETE_CONCURRENCY = 6;

/// `Promise.allSettled` と同じ結果を、同時実行を `limit` 件までに抑えて返す。
async function settleLimited<T, R>(items: readonly T[], limit: number, f: (x: T) => Promise<R>): Promise<PromiseSettledResult<R>[]> {
  const out: PromiseSettledResult<R>[] = new Array(items.length);
  let next = 0;
  const worker = async () => {
    while (next < items.length) {
      const i = next++;
      try {
        out[i] = { status: "fulfilled", value: await f(items[i]) };
      } catch (reason) {
        out[i] = { status: "rejected", reason };
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker));
  return out;
}

/// 自分の取込が終わった後も、取込の行の通知（要約・1 件ずつ）が遅れて届く間は「新しいレコード」と数えない。
const OWN_IMPORT_GRACE_MS = 20_000;

/// 行のセル（編集を始めた時点の行 id と rev を持たせる）。
///
/// glide は編集を開いた瞬間のセルの内容を編集欄に写し取り、確定時はその写し（`{...cell, data}`）を
/// `onCellEdited` に渡す。行 id と rev をセルに載せておけば、編集中に SSE で行が新しい rev に置き換わっても
/// **編集を始めた時点の rev** で `expected_rev` を送れる（他の人の更新を黙って上書きしない・D-1）。
/// 表示行の位置も編集中に行の出現・消滅でずれうるので、確定先は位置ではなく行 id で引く。
type RowCell = TextCell & {
  /// `value` は編集を始めた時点のこの列の値（JSON）。409 のとき、相手が変えたのが別の列かを見分ける。
  rowRef?: { id: string; rev: number; value?: string };
  /// FSM の状態の列（編集欄は遷移のメニュー）。
  fsmState?: string | null;
  /// 参照の列（ユーザー・部署・リンク）: 列の参照名と今の値（編集欄が候補から選ぶ）。
  refField?: string;
  refValue?: RefCellPayload;
};

/// 購読が止まった理由（グリッドの下に案内を出す）。`reconnecting` はサーバに届かない間（停止・再起動中）で、
/// 間隔を空けて自動で繋ぎ直す。
type LiveProblem = { kind: "disconnected" } | { kind: "signed_out" } | { kind: "reconnecting" };

/// サーバに届かないときの繋ぎ直しの間隔（2, 4, 8, 10, 10… 秒）。
const RECONNECT_MS = (attempt: number) => Math.min(10_000, 2_000 * 2 ** attempt);

function groupLabel(r: DataRecord, key: string, col: ColumnModel | undefined): string {
  const s = col
    ? displayCell(r, col, cachedUserName, cachedRoleName, cachedNodeName).text
    : formatValue(cellValue(r, key), null, key);
  return s === "" ? "（空）" : s;
}

export const DataGrid = React.forwardRef<DataGridHandle, Props>(function DataGrid(
  {
    tableId,
    columns,
    query,
    grid,
    canEdit,
    sortState,
    onHeaderClick,
    onColumnResize,
    onColumnMove,
    onHeaderMenu,
    onQueryError,
    onStatus,
    fetchPage,
    bare,
    waiting,
    promoteIndexes,
    onPeers,
    importing,
    onAddRecord,
    addOnly,
    ownEdit,
    fields,
    fsm,
    onSchemaChanged,
    schemaVersion,
  },
  ref,
) {
  /// セルを開ける操作（編集の受け口）を渡すか（編集できる人か、自分のレコードの一部を直せる追加だけの人）。
  const editHandlers = canEdit || Boolean(ownEdit && (ownEdit.moveFrom.length > 0 || ownEdit.editIn.length > 0));
  const importingRef = React.useRef(importing);
  importingRef.current = importing;
  const onSchemaChangedRef = React.useRef(onSchemaChanged);
  onSchemaChangedRef.current = onSchemaChanged;
  const schemaVersionRef = React.useRef(schemaVersion);
  schemaVersionRef.current = schemaVersion;
  /// 今の行を読み始めた時点で画面が持っていたスキーマの版（読取はそれ以降に始まるので、行はこの版以上のスキーマで
  /// 読んである）。画面の取り直しが終わる前に届いた版へは進めない（取り直しに失敗したまま同じ改訂を読み飛ばさない）。
  const loadedSchemaVersion = React.useRef<number | undefined>(undefined);
  /// 自分の取込が終わった時刻（終わった直後に遅れて届く取込の通知を「新しいレコード」と数えない）。
  const importEndedAt = React.useRef(0);
  const wasImporting = React.useRef(importing);
  if (wasImporting.current && !importing) importEndedAt.current = Date.now();
  wasImporting.current = importing;
  const ownImport = () => importingRef.current || Date.now() - importEndedAt.current < OWN_IMPORT_GRACE_MS;
  const fieldsRef = React.useRef(fields);
  fieldsRef.current = fields;
  const fsmRef = React.useRef(fsm);
  fsmRef.current = fsm;
  const tableIdRef = React.useRef(tableId);
  tableIdRef.current = tableId;
  const fetchPageRef = React.useRef(fetchPage);
  fetchPageRef.current = fetchPage;
  const embedded = Boolean(fetchPage);
  const { theme: glideTheme, editedBg } = useGlideTheme();
  useGuardSyntheticClicks();
  const rows = React.useRef<DataRecord[]>([]);
  const indexById = React.useRef<Map<string, number>>(new Map());
  const cursor = React.useRef<string | null>(null);
  const done = React.useRef(false);
  const loading = React.useRef(false);
  const generation = React.useRef(0);
  /// 先頭からの読み直し（fetchNext より後で定義する reset を、fetchNext の中から呼ぶため）。
  const resetRef = React.useRef<(() => void) | null>(null);
  const fetchNextRef = React.useRef<(() => Promise<void>) | null>(null);
  const lastCursorReset = React.useRef(0);
  /// 最後に知らされた見えている範囲（行の位置）。
  const visibleRegion = React.useRef<Rectangle | null>(null);
  /// 保存中の行（行 id → 保存中の件数・薄く色を付ける）。
  const pending = React.useRef<Map<string, number>>(new Map());
  /// 同じ行の保存は順に送る（行 id → 直前の保存の完了）。自分の保存で進んだ rev（送った rev → 新しい rev）を
  /// 覚えておき、保存の応答より前に同じ行の編集を始めていても**自分の更新だけ**を辿って rev を進める
  /// （自分の直前の保存を「他の人の更新」と取り違えて 409 にしない）。他の人の更新は辿らないので 409 のまま。
  const saveChain = React.useRef<Map<string, Promise<void>>>(new Map());
  const ownAdvance = React.useRef<Map<string, Map<number, number>>>(new Map());
  const followOwn = (id: string, rev: number): number => {
    const adv = ownAdvance.current.get(id);
    let r = rev;
    for (let guard = 0; adv?.has(r) && guard < 1000; guard++) r = adv.get(r)!;
    return r;
  };
  /// 読み直しの間（並べ替え・絞り込みの変更・索引の準備中）に薄く見せておく直前の行。
  /// 新しい先頭ページが届いたら捨てる。見せている間は編集させない（新しい条件の行ではないため）。
  const stale = React.useRef<DataRecord[]>([]);
  const [version, setVersion] = React.useState(0);
  const bump = React.useCallback(() => setVersion((v) => v + 1), []);
  const [initial, setInitial] = React.useState<"loading" | "ready" | "error" | "preparing">("loading");
  const [newRows, setNewRows] = React.useState(0);
  /// 件数の分からない新着（件数を含まない一括取込の知らせ）がある。
  const [newRowsUncounted, setNewRowsUncounted] = React.useState(false);
  /// 手元に無い新しい行の id（同じ行の再配信・更新を重ねて数えない）。
  const newIds = React.useRef<Set<string>>(new Set());
  /// 読み直しを始めた時刻（壁時計）。これより後に作られた行は、配信の時点で更新済み（rev > 1）でも新しい行。
  const loadedAtWall = React.useRef(Date.now());
  const hasNewRows = newRows > 0 || newRowsUncounted;
  const [collapsed, setCollapsed] = React.useState<Set<string>>(new Set());
  const editorRef = React.useRef<DataEditorRef>(null);
  const [selection, setSelection] = React.useState<GridSelection>({
    columns: CompactSelection.empty(),
    rows: CompactSelection.empty(),
  });
  const status = React.useRef<DataGridStatus>({ loaded: 0, done: false, count: null, firstRenderMs: null });
  const startedAt = React.useRef(0);
  const onStatusRef = React.useRef(onStatus);
  onStatusRef.current = onStatus;
  const onErrorRef = React.useRef(onQueryError);
  onErrorRef.current = onQueryError;
  const promoteRef = React.useRef(promoteIndexes);
  promoteRef.current = promoteIndexes;
  const onPeersRef = React.useRef(onPeers);
  onPeersRef.current = onPeers;
  const [live, setLive] = React.useState<LiveProblem | null>(null);
  /// 編集欄を開いている行（開いた時点の id・rev）。編集中にその行が他の人に更新されたら知らせる。
  const editing = React.useRef<{ id: string; rev: number } | null>(null);
  const [editStale, setEditStale] = React.useState(false);
  /// 読み込みの失敗の文言（権限を失ったときは既定の「読み込めませんでした」より具体的に出す）。
  const [failure, setFailure] = React.useState<string | null>(null);
  const peers = React.useRef<Map<string, Peer>>(new Map());
  const [peerVersion, setPeerVersion] = React.useState(0);
  const publishPeers = React.useCallback(() => {
    setPeerVersion((v) => v + 1);
    onPeersRef.current?.([...peers.current.values()]);
  }, []);

  const queryKey = JSON.stringify(query);
  const groupKeys = React.useMemo(() => (grid?.group_by ?? []).map((g) => g.field), [grid]);

  const report = React.useCallback((patch: Partial<DataGridStatus>) => {
    status.current = { ...status.current, ...patch };
    onStatusRef.current?.(status.current);
  }, []);

  const rebuildIndex = () => {
    const m = new Map<string, number>();
    rows.current.forEach((r, i) => m.set(r.id, i));
    indexById.current = m;
  };

  const fetchNext = React.useCallback(async () => {
    if (loading.current || done.current) return;
    loading.current = true;
    const gen = generation.current;
    const first = rows.current.length === 0;
    try {
      const q: DataQuery = JSON.parse(queryKey) as DataQuery;
      const limit = first ? FIRST_PAGE : NEXT_PAGE;
      // 昇格の要求は並べ替え・絞り込みがあるときだけ（無ければ索引は関係しない）。
      const promote = Boolean(promoteRef.current) && Boolean(q.filter || q.sort?.length);
      const res = fetchPageRef.current
        ? await fetchPageRef.current(cursor.current, limit)
        : await runQuery(
            tableId,
            { ...q, limit, cursor: cursor.current ?? undefined, with_count: false },
            { promoteIndexes: promote },
          );
      if (gen !== generation.current) return;
      const items = res.items ?? [];
      for (const r of items) {
        if (indexById.current.has(r.id)) continue; // ライブページングの重複は捨てる
        indexById.current.set(r.id, rows.current.length);
        rows.current.push(r);
      }
      cursor.current = res.next_cursor ?? null;
      done.current = !res.next_cursor;
      if (first) {
        stale.current = [];
        setInitial("ready");
        report({
          sortPrecision: (res.sort_precision as DataGridStatus["sortPrecision"]) ?? null,
          sortDegraded: Boolean(res.sort_degraded),
        });
        // 初回描画の所要（クエリ発行から先頭ページを描くまで）を計測に残す。
        requestAnimationFrame(() => {
          const ms = Math.round(performance.now() - startedAt.current);
          performance.mark("data-grid:first-render");
          report({ firstRenderMs: ms });
        });
        if (!fetchPageRef.current) {
          subscribe(res.snapshot_seq ?? null, gen);
          void fetchCount(gen);
        }
      }
      report({ loaded: rows.current.length, done: done.current });
      bump();
      // 見えている範囲が既に末尾に届いている（行が少ないページ・行の権限で絞られて短いページ）なら、スクロールを
      // 待たずに続きを取る（glide は見える範囲が変わったときしか知らせない）。
      const v = visibleRegion.current;
      if (!done.current && v && v.y + v.height + PREFETCH_ROWS >= rows.current.length) {
        window.setTimeout(() => {
          if (gen === generation.current) void fetchNextRef.current?.();
        }, 0);
      }
    } catch (e) {
      if (gen !== generation.current) return;
      // 続きのページの位置（カーソル）が使えなくなった（サーバの再起動で鍵が変わった・スナップショットの保持
      // 切れ）: 空行のまま止めず、先頭から読み直す（D-9）。
      if (
        !first &&
        e instanceof DataApiError &&
        (e.code === "cursor_invalid" || e.status === 410) &&
        // 読み直しても続きが同じ理由で読めない（位置の失効ではない）なら繰り返さない。
        Date.now() - lastCursorReset.current > 15_000
      ) {
        lastCursorReset.current = Date.now();
        loading.current = false;
        toast({
          title: "読み込み位置が古くなったため、先頭から読み直しました",
          description: "サーバーの再起動などで続きの位置が使えなくなりました。",
        });
        resetRef.current?.();
        return;
      }
      // 索引の準備中・承認待ちは画面側の案内（進捗・承認）に任せ、ここは失敗として見せない。
      const waiting = e instanceof DataApiError && (e.indexPreparing || e.approvalRequired);
      if (first) {
        setFailure(
          e instanceof DataApiError && e.fieldUnavailable
            ? // 絞り込み・並べ替えに、存在しないか読めない列が入っている（ビューの古い条件など）。
              "絞り込み・並べ替えに、存在しないか見られない列が含まれています。条件を見直してください"
            : e instanceof DataApiError && e.status === 404
            ? // 見えないテーブルは存在しない・削除済みと同じ 404（ページの「見つかりません」と同じ文言）。
              TABLE_NOT_FOUND
            : e instanceof DataApiError && (e.readTimeout || e.status === 400 || e.code === "upstream_unavailable")
              ? // 負荷で時間切れ（少し待てば読める）・条件の誤り（構造化した理由）・サーバに届かないはその文言を出す
                // （列は表示名に直す）。
                e.retryAfterSec
                ? `${e.message}（${e.retryAfterSec} 秒ほど）`
                : withFieldLabels(e.message, fieldsRef.current ?? [])
              : null,
        );
        setInitial(waiting ? "preparing" : "error");
      }
      onErrorRef.current?.(e instanceof Error ? e : new Error(String(e)));
    } finally {
      if (gen === generation.current) loading.current = false;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tableId, queryKey, bump, report]);

  /// 件数は別リクエストで非同期に取る（ページの描画を待たせない・data-platform §5.4）。
  const fetchCount = async (gen: number) => {
    try {
      const q: DataQuery = JSON.parse(queryKey) as DataQuery;
      const res = await runQuery(tableId, { ...q, limit: 1, cursor: undefined, with_count: true, select: [] });
      if (gen === generation.current) report({ count: res.count ?? null });
    } catch {
      // 件数は付加情報（失敗しても行は見える）。
    }
  };

  /// 行の出現・消滅（権限の変更で見えなくなった行を含む）の後に件数を取り直す（まとめて 1 回・B-P3-5）。
  const countTimer = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const refreshCountSoon = (gen: number) => {
    if (countTimer.current) clearTimeout(countTimer.current);
    countTimer.current = setTimeout(() => {
      countTimer.current = null;
      if (gen === generation.current) void fetchCount(gen);
    }, 400);
  };

  const closeStream = React.useRef<RecordSubscription | null>(null);
  /// 非表示のタブで止めている購読の再開位置（`since`）。HTTP/1.1 では同じホストへの接続が 6 本までなので、
  /// 裏のタブが購読を持ち続けると新しいタブが開けなくなる（D-4）。非表示の間は閉じて、表示されたら続きから
  /// 繋ぎ直す（保持期間を過ぎていればサーバが stream.reset を送り、読み直す）。
  const paused = React.useRef<{ since: number | null; gen: number } | null>(null);
  const reconnectTimer = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const reconnectAttempt = React.useRef(0);
  /// 予約中の繋ぎ直しの位置（非表示になったら予約を止めて、表示されたらここから繋ぐ）。
  const retryAt = React.useRef<{ since: number | null; gen: number } | null>(null);
  const clearReconnect = () => {
    if (reconnectTimer.current) clearTimeout(reconnectTimer.current);
    reconnectTimer.current = null;
  };
  const subscribe = (since: number | null, gen: number) => {
    closeStream.current?.();
    closeStream.current = null;
    clearReconnect();
    if (typeof document !== "undefined" && document.visibilityState === "hidden") {
      paused.current = { since, gen };
      return;
    }
    paused.current = null;
    let opened = false;
    closeStream.current = subscribeRecords(tableId, since, {
      onOpen: () => {
        if (gen !== generation.current) return;
        opened = true;
        reconnectAttempt.current = 0;
        setLive((l) => (l?.kind === "reconnecting" ? null : l));
      },
      onUpserted: ({ record, derived }) => {
        if (gen !== generation.current) return;
        const i = indexById.current.get(record.id);
        if (i === undefined) {
          if (derived) return;
          // 読み直しの後に作られた行だけを新しいレコードと数える（配信は今の行を載せるので、作成直後に更新された
          // 行は rev > 1 で届く。作成時刻で見る・端末の時計のずれを少し見込む）。手元に無い既存の行（未読込の
          // 先の行）の更新は数えない。自分の取込で現れた行も数えない（取込が終われば読み直す）。
          const created = record.rev === 1 || Date.parse(record.created_at) >= loadedAtWall.current - CLOCK_SKEW_MS;
          if (created && !ownImport() && !newIds.current.has(record.id)) {
            newIds.current.add(record.id);
            setNewRows(newIds.current.size);
          }
          refreshCountSoon(gen);
          return;
        }
        const cur = rows.current[i];
        // 冪等: 手元より新しい rev だけ（派生値だけの再配信は同じ rev でも適用）。
        if (derived ? record.rev < cur.rev : record.rev <= cur.rev) return;
        rows.current[i] = record;
        // 編集中の行が他の人に更新された（自分の保存の反映は保存中か、自分の保存で進んだ rev かで区別する）:
        // 確定すると競合になるので、編集中のまま知らせる。
        const ed = editing.current;
        if (
          ed &&
          ed.id === record.id &&
          !derived &&
          !pending.current.has(record.id) &&
          record.rev > followOwn(record.id, ed.rev)
        ) {
          setEditStale(true);
        }
        bump();
      },
      onRemoved: ({ record_id }) => {
        if (gen !== generation.current) return;
        // 見えていた行が消えた（削除・権限の変更で不可視）: 手元に無い行でも件数には入っていた。
        refreshCountSoon(gen);
        if (newIds.current.delete(record_id)) setNewRows(newIds.current.size);
        if (!indexById.current.has(record_id)) return;
        rows.current = rows.current.filter((r) => r.id !== record_id);
        rebuildIndex();
        report({ loaded: rows.current.length });
        bump();
      },
      onReset: (reason, schema) => {
        if (gen !== generation.current) return;
        // 読み込み済みの改訂: ライブページングの `snapshot_seq` は読取の時点で採番済みの位置で、コミット済みでも
        // 未採番の改訂は購読を始めた後に届く。行はその版以上のスキーマで読んであるので、読み直さず（選択・
        // 開きかけの編集を外さず）続きから購読する。続きの位置（このイベントの番号）が分からなければ、行の変更を
        // 取りこぼさないよう今までどおり読み直す。
        const v = schema?.schemaVersion;
        const base = loadedSchemaVersion.current;
        const resumeAt = schema?.lastEventId;
        if (reason === "schema_changed" && v != null && base != null && v <= base && resumeAt != null) {
          subscribe(resumeAt, gen);
          return;
        }
        // スキーマが変わった: 列（追加・削除・読めない列）も取り直してもらう（行だけ読み直すと古い列のまま）。
        // 権限が変わった（共有の役割の変更など）: 閲覧者の文脈（編集・取込の可否）も取り直す。
        if (reason === "schema_changed" || reason === "authz_changed") onSchemaChangedRef.current?.();
        // 権限が変わった・テーブルが消えた: 見えなくなったかもしれない行を一瞬でも残さない。
        reset({ dropStale: reason === "authz_changed" || reason === "table_deleted" });
      },
      onBulk: () => {
        if (gen !== generation.current) return;
        // 取込などでまとめて作られた行: 並び順の途中に差し込まず「新しいレコードがあります · 表示する」を出す
        // （見える件数は読み直さないと分からない）。
        if (!ownImport()) setNewRowsUncounted(true);
        refreshCountSoon(gen);
      },
      onAwareness: (a) => {
        if (gen !== generation.current) return;
        if (!a.record_id) peers.current.delete(a.principal);
        else peers.current.set(a.principal, { principal: a.principal, recordId: a.record_id, field: a.field ?? null, seenAt: Date.now() });
        publishPeers();
      },
      onError: () => {
        // ブラウザが繋ぎ直している（Last-Event-ID 付き）。案内は諦めたときだけ出す。
      },
      onTerminal: (lastId) => {
        if (gen !== generation.current) return;
        closeStream.current = null;
        void diagnoseStream(gen, lastId, opened);
      },
    });
  };

  /// 購読が繋ぎ直せなくなった理由を REST で確かめる（EventSource は状態コードを読めない）。
  ///
  /// - REST も届かない（サーバの停止・再起動中・BFF の 502）: 「再接続しています」を出し、間隔を空けて最後に
  ///   受け取った番号から繋ぎ直す
  /// - REST は読める: 一度は繋がっていた購読が切れた（再起動の直後など）なら 1 回だけすぐ繋ぎ直す。最初から
  ///   繋がらない（購読だけ拒否された）なら止めて「読み直す」を出す（繋ぎ直しの嵐にしない）
  /// - 403・404: 見る権限を失った。401: ログインが切れた
  const diagnoseStream = async (gen: number, lastId: number | null, wasOpen: boolean) => {
    const retryLater = () => {
      setLive({ kind: "reconnecting" });
      clearReconnect();
      retryAt.current = { since: lastId, gen };
      const wait = RECONNECT_MS(reconnectAttempt.current);
      reconnectAttempt.current += 1;
      reconnectTimer.current = setTimeout(() => {
        reconnectTimer.current = null;
        if (gen === generation.current) subscribe(lastId, gen);
      }, wait);
    };
    try {
      await getViewerContext(tableId);
      if (gen !== generation.current) return;
      if (wasOpen) subscribe(lastId, gen);
      else setLive({ kind: "disconnected" });
    } catch (e) {
      if (gen !== generation.current) return;
      if (e instanceof DataApiError && e.status === 404) {
        // 見る権限を失った・削除された（どちらも 404）: 手元の行を即時に捨てて案内だけにする。
        generation.current += 1;
        rows.current = [];
        stale.current = [];
        indexById.current = new Map();
        peers.current.clear();
        publishPeers();
        setFailure(TABLE_NOT_FOUND);
        setInitial("error");
        report({ loaded: 0, done: false, count: null });
        bump();
        // 画面側にも知らせる（/data はページごと「開けません」に切り替え、編集・取込の操作を残さない・#864）。
        onErrorRef.current?.(e);
      } else if (e instanceof DataApiError && e.status === 401) {
        setLive({ kind: "signed_out" });
      } else {
        retryLater();
      }
    }
  };

  const reset = React.useCallback((opts?: { dropStale?: boolean }) => {
    generation.current += 1;
    loadedSchemaVersion.current = schemaVersionRef.current;
    closeStream.current?.();
    closeStream.current = null;
    paused.current = null;
    clearReconnect();
    reconnectAttempt.current = 0;
    if (opts?.dropStale) stale.current = [];
    else if (rows.current.length) stale.current = rows.current;
    rows.current = [];
    indexById.current = new Map();
    cursor.current = null;
    done.current = false;
    loading.current = false;
    pending.current.clear();
    saveChain.current.clear();
    ownAdvance.current.clear();
    if (peers.current.size) {
      peers.current.clear();
      publishPeers();
    }
    setLive(null);
    setFailure(null);
    setNewRows(0);
    setNewRowsUncounted(false);
    newIds.current.clear();
    // 読み直しの前の選択は新しい行と対応しないので外す（薄く残す直前の行に枠を残さない）。
    setSelection({ columns: CompactSelection.empty(), rows: CompactSelection.empty() });
    setInitial("loading");
    startedAt.current = performance.now();
    loadedAtWall.current = Date.now();
    report({ loaded: 0, done: false, count: null, firstRenderMs: null });
    bump();
    void fetchNext();
  }, [bump, fetchNext, report, publishPeers]);

  React.useEffect(() => {
    reset();
    return () => {
      generation.current += 1;
      closeStream.current?.();
      clearReconnect();
      if (countTimer.current) clearTimeout(countTimer.current);
    };
  }, [reset]);

  // 非表示のタブは購読を止め、表示されたら続きから繋ぎ直す（D-4）。
  React.useEffect(() => {
    if (embedded) return;
    const onVisibility = () => {
      if (document.visibilityState === "hidden") {
        const sub = closeStream.current;
        if (sub) {
          paused.current = { since: sub.lastEventId(), gen: generation.current };
          sub();
          closeStream.current = null;
        } else if (reconnectTimer.current && retryAt.current) {
          paused.current = retryAt.current;
        }
        clearReconnect();
      } else {
        const p = paused.current;
        if (p && p.gen === generation.current) subscribe(p.since, p.gen);
      }
    };
    document.addEventListener("visibilitychange", onVisibility);
    return () => document.removeEventListener("visibilitychange", onVisibility);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [embedded, tableId]);

  resetRef.current = () => reset();
  // セルの保存・行の削除の結果を読み上げソフトに知らせる（追加の結果は表示形式によらず TableWorkspace が知らせる）。
  const [announcer, announce] = useLiveAnnouncer("data-grid-announce");
  React.useImperativeHandle(ref, () => ({ reload: () => reset() }), [reset]);

  // ---- 表示行（グループ見出しを挟む） ----
  const colByKey = React.useMemo(() => new Map(columns.map((c) => [c.key, c])), [columns]);
  const showingStale = initial !== "ready" && rows.current.length === 0 && stale.current.length > 0;
  const source = showingStale ? stale.current : rows.current;
  // user_ref 列・作成者列の表示名を引く（手元の行に出てきた未解決の id だけ・引けたら描き直す）。
  const [namesVersion, setNamesVersion] = React.useState(0);
  React.useEffect(() => {
    const ids = userRefIds(source, columns).filter((id) => cachedUserName(id) === undefined);
    const roles = roleRefIds(source, columns).filter((id) => cachedRoleName(id) === undefined);
    if (ids.length === 0 && roles.length === 0) return;
    let active = true;
    void Promise.all([resolveUserNames(ids), resolveRoleNames(roles)]).then(([u, r]) => {
      if (active && (u || r)) setNamesVersion((v) => v + 1);
    });
    return () => {
      active = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [version, columns, showingStale]);
  // ファイルの列（file_ref）のファイル名を引く（閲覧者が開けるファイルだけ・引けたら描き直す）。引くのは見えている
  // 範囲とその前後の行の分だけ（範囲は下の effect が表示行から決める・GAP-150）。
  const hasFileColumns = React.useMemo(() => columns.some((c) => c.field?.type === "file_ref"), [columns]);
  const [fileWindow, setFileWindow] = React.useState({ from: 0, to: 2 * FILE_NAME_OVERSCAN });
  const [fileIds, setFileIds] = React.useState<readonly string[]>([]);
  const fileNamesVersion = useFileNames(fileIds);

  const display: DisplayRow[] = React.useMemo(() => {
    if (groupKeys.length === 0) return source.map((_, index) => ({ kind: "row", index }));
    const out: DisplayRow[] = [];
    const counts = new Map<string, number>();
    const pathOf = (r: DataRecord) =>
      groupKeys.map((k) => JSON.stringify(cellValue(r, k) ?? null));
    for (const r of source) {
      const p = pathOf(r);
      for (let l = 0; l < p.length; l++) {
        const key = p.slice(0, l + 1).join("\u0001");
        counts.set(key, (counts.get(key) ?? 0) + 1);
      }
    }
    // 読み込んだ最後の行が属する群（とその祖先）だけは、続きのページで件数が増え得る。
    const last = source.length ? pathOf(source[source.length - 1]) : [];
    const openKeys = new Set(last.map((_, l) => last.slice(0, l + 1).join("\u0001")));
    let prev: string[] = [];
    source.forEach((r, index) => {
      const p = pathOf(r);
      let hiddenBy = false;
      for (let l = 0; l < p.length; l++) {
        const key = p.slice(0, l + 1).join("\u0001");
        if (prev.slice(0, l + 1).join("\u0001") !== key) {
          // 祖先が畳まれていれば見出しも出さない。
          const ancestorCollapsed = p.slice(0, l).some((_, j) => collapsed.has(p.slice(0, j + 1).join("\u0001")));
          if (!ancestorCollapsed) {
            const col = colByKey.get(groupKeys[l]);
            out.push({
              kind: "group",
              level: l,
              key,
              label: `${col?.label ?? groupKeys[l]}: ${groupLabel(r, groupKeys[l], col)}`,
              count: counts.get(key) ?? 0,
              open: openKeys.has(key),
              first: index,
            });
          }
        }
        if (collapsed.has(key)) hiddenBy = true;
      }
      prev = p;
      if (!hiddenBy) out.push({ kind: "row", index });
    });
    return out;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [version, groupKeys, collapsed, colByKey, showingStale, namesVersion, fileNamesVersion]);

  // 名前を引くファイルの id（見えている範囲の行の分）。同じ顔ぶれなら前の配列のまま（引き直しを始め直さない）。
  React.useEffect(() => {
    const next = hasFileColumns ? fileRefIds(rowsInWindow(display, source, fileWindow), columns) : [];
    setFileIds((prev) => (prev.length === next.length && prev.every((id, i) => id === next[i]) ? prev : next));
  }, [display, source, fileWindow, columns, hasFileColumns]);

  // 見えている範囲が表示行の末尾に届いていれば続きを読む。グループを畳むと読み込んだ行が表示行に現れない
  // ので、行数ではなく表示行で見る（7,500 行の群を畳むと 1 ページで止まっていた・A P3）。ページを読むたび
  // （version）にも見直し、畳んだ群の行だけが続く間は表示行が埋まるまで読み進める。
  React.useEffect(() => {
    const v = visibleRegion.current;
    if (!done.current && !loading.current && initial === "ready" && v && v.y + v.height + PREFETCH_ROWS >= display.length) {
      void fetchNext();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [collapsed, version, display.length]);

  // 空のテーブルを開いている間に別のタブ・他の人が行を足した（取込を含む）: 「まだレコードがありません」の
  // まま新着の知らせだけを出さず、読み直して行を出す（3-A-7）。並びの途中に差し込む問題は空なら起きない。
  // 絞り込み中は新着が条件に合うか分からないので、知らせ（「表示する」）に任せる（読み直しの繰り返しを避ける）。
  const emptyReloadAt = React.useRef(0);
  React.useEffect(() => {
    if (!hasNewRows || initial !== "ready" || !done.current || rows.current.length > 0 || query.filter || fetchPageRef.current) return;
    const wait = Math.max(0, emptyReloadAt.current + 2000 - Date.now());
    const t = window.setTimeout(() => {
      emptyReloadAt.current = Date.now();
      reset();
    }, wait);
    return () => window.clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hasNewRows, newRows, initial, version]);

  const loadingRows = done.current ? 0 : LOADING_ROWS;
  const totalRows = display.length + (initial === "ready" ? loadingRows : 0);

  const gridColumns: GridColumn[] = React.useMemo(
    () =>
      columns.map((c) => {
        const s = sortState.get(c.key);
        return {
          id: c.key,
          title: s ? `${c.label} ${s === "asc" ? "↑" : "↓"}` : c.label,
          width: c.width,
          hasMenu: Boolean(onHeaderMenu),
        };
      }),
    [columns, sortState, onHeaderMenu],
  );
  const freezeColumns = React.useMemo(() => {
    let n = 0;
    for (const c of columns) {
      if (!c.frozen) break;
      n += 1;
    }
    return n;
  }, [columns]);

  // 書式の色は glide が oklch を読めないので rgb に直して使う（テーマ切替で作り直す）。
  const formatTheme = React.useMemo(() => {
    const m = new Map<string, Partial<Theme>>();
    if (typeof document === "undefined") return m;
    for (const [k, v] of Object.entries(FORMAT_COLORS)) {
      const probe = document.createElement("div");
      probe.style.backgroundColor = v.bg;
      probe.style.color = v.fg;
      document.body.appendChild(probe);
      const cs = getComputedStyle(probe);
      m.set(k, { bgCell: resolveColor(cs.backgroundColor), textDark: resolveColor(cs.color) });
      probe.remove();
    }
    return m;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [glideTheme]);

  const getCellContent = React.useCallback(
    ([col, row]: Item): GridCell => {
      const d = display[row];
      if (!d) return { kind: GridCellKind.Loading, allowOverlay: false };
      if (d.kind === "group") {
        const open = !collapsed.has(d.key);
        return {
          kind: GridCellKind.Text,
          data: d.label,
          // 件数は桁区切り。「+」は続きのページで増え得る群（読み込んだ最後の行の群）だけ（3-A-9）。
          displayData: `${"　".repeat(d.level)}${open ? "▾" : "▸"} ${d.label}（${d.count.toLocaleString("ja-JP")}${d.open && !done.current ? "+" : ""}）`,
          allowOverlay: false,
          readonly: true,
          span: [0, columns.length - 1],
          themeOverride: { bgCell: glideTheme.bgHeader, baseFontStyle: "600 13px" },
        };
      }
      const r = source[d.index];
      const c = columns[col];
      if (!r || !c) return { kind: GridCellKind.Loading, allowOverlay: false };
      const v = cellValue(r, c.key);
      const shown = displayCell(r, c, cachedUserName, cachedRoleName, cachedNodeName);
      const text = shown.text;
      const isFsm = Boolean(fsm && c.key === fsm.field && c.field);
      // 追加だけの人は、自分が追加した行で、作成者として許された状態のときだけ（D-127）。
      const state = fsm ? cellValue(r, fsm.field) : null;
      const own =
        ownEdit != null &&
        r.owner === ownEdit.me &&
        typeof state === "string" &&
        (isFsm ? ownEdit.moveFrom.includes(state) : ownEdit.editIn.includes(state));
      const editable = (canEdit || own) && !showingStale && (isEditable(c.field) || isFsm);
      const fmt = formatFor(grid, r, c.key);
      const numeric = c.field?.type === "number" || c.field?.result_type === "number";
      const override: Partial<Theme> | undefined = pending.current.has(r.id)
        ? { bgCell: editedBg }
        : fmt
          ? { ...formatTheme.get(fmt.color), ...(fmt.bold ? { baseFontStyle: "600 13px" } : {}) }
          : shown.muted
            ? { textDark: glideTheme.textLight, baseFontStyle: "italic 12px" }
            : undefined;
      const ref = isRefField(c.field);
      const ids = (Array.isArray(v) ? v : v == null ? [] : [v]).filter((x): x is string => typeof x === "string");
      const cell: RowCell = {
        kind: GridCellKind.Text,
        data: Array.isArray(v) ? v.join(", ") : v == null ? "" : String(v),
        displayData: text,
        allowOverlay: editable,
        readonly: !editable,
        contentAlign: numeric ? "right" : undefined,
        themeOverride: override,
        rowRef: { id: r.id, rev: r.rev, value: JSON.stringify(v ?? null) },
        ...(isFsm ? { fsmState: typeof v === "string" ? v : null } : {}),
        ...(ref && !isFsm
          ? {
              refField: c.key,
              refValue: {
                ids,
                labels: Object.fromEntries(ids.map((id) => [id, displayCell({ ...r, data: { [c.key]: id } } as DataRecord, c, cachedUserName, cachedRoleName).text])),
              },
            }
          : {}),
      };
      return cell;
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [display, columns, canEdit, ownEdit, grid, collapsed, editedBg, formatTheme, glideTheme, version, source, showingStale, namesVersion, fileNamesVersion, fsm],
  );

  /// 行の保存を順に送る（同じ行の保存の完了を待ってから・保存中は薄く色を付ける）。
  const queueSave = (id: string, task: () => Promise<void>) => {
    pending.current.set(id, (pending.current.get(id) ?? 0) + 1);
    bump();
    const run = (saveChain.current.get(id) ?? Promise.resolve()).then(task).finally(() => {
      const n = (pending.current.get(id) ?? 1) - 1;
      if (n > 0) pending.current.set(id, n);
      else pending.current.delete(id);
      if (saveChain.current.get(id) === run) saveChain.current.delete(id);
      bump();
    });
    saveChain.current.set(id, run);
  };

  /// 保存の応答で手元の行を進める（自分の保存で進んだ rev を覚える）。
  const applySaved = (sentRev: number, saved: DataRecord) => {
    const adv = ownAdvance.current.get(saved.id) ?? new Map<number, number>();
    adv.set(sentRev, saved.rev);
    ownAdvance.current.set(saved.id, adv);
    const j = indexById.current.get(saved.id);
    if (j !== undefined && saved.rev >= rows.current[j].rev) rows.current[j] = saved;
  };

  /// 最新の行を読み直して見せる（409 の後）。
  const refetchRow = async (id: string) => {
    try {
      const latest = await getRecord(tableId, id);
      const j = indexById.current.get(id);
      if (j !== undefined && latest.rev >= rows.current[j].rev) rows.current[j] = latest;
    } catch {
      // 見えなくなった行は次の読み直しで消える。
    }
  };

  /// 別の列の同時更新の後、自分の値だけを最新の版にもう一度書く（利用者が選んだときだけ）。
  const reapply = (base: DataRecord, c: ColumnModel, value: unknown) => {
    const gen = generation.current;
    queueSave(base.id, async () => {
      try {
        const saved = await updateRecord(tableId, base.id, { [c.key]: value }, base.rev);
        if (gen !== generation.current) return;
        applySaved(base.rev, saved);
        toast({ title: `「${c.label}」を書き込みました` });
        announce(`「${c.label}」を書き込みました`);
      } catch (e) {
        if (gen !== generation.current) return;
        if (e instanceof DataApiError && e.revConflict) await refetchRow(base.id);
        toast({
          variant: "destructive",
          title: "書き込めませんでした",
          description:
            e instanceof DataApiError && e.revConflict
              ? "その後も他の人の更新が続いています。最新の内容を確かめてから、もう一度入力してください。"
              : e instanceof Error
                ? e.message
                : String(e),
        });
      }
    });
  };

  /// 状態を進める（FSM の遷移 API）。`seen` はメニューを開いたときにサーバが返した rev（メニューに出した
  /// 状態の版）。手元の行が古ければそちらで、その後に自分の保存で進んでいればその版で送る。
  const transition = (rowRef: { id: string; rev: number }, to: string, label: string, seen: number) => {
    const gen = generation.current;
    queueSave(rowRef.id, async () => {
      const rev = Math.max(followOwn(rowRef.id, rowRef.rev), followOwn(rowRef.id, seen));
      try {
        const saved = await transitionRecord(tableId, rowRef.id, to, rev);
        if (gen !== generation.current) return;
        applySaved(rev, saved);
        announce(`「${label}」を「${to}」に進めました`);
      } catch (e) {
        if (gen !== generation.current) return;
        if (e instanceof DataApiError && e.revConflict) await refetchRow(rowRef.id);
        toast({ variant: "destructive", title: `「${label}」を「${to}」に進められませんでした`, description: transitionErrorMessage(e) });
      }
    });
  };
  const reapplyRef = React.useRef(reapply);
  reapplyRef.current = reapply;
  const transitionRef = React.useRef(transition);
  transitionRef.current = transition;

  const onCellEdited = React.useCallback(
    ([col, row]: Item, cell: EditableGridCell) => {
      if (cell.kind !== GridCellKind.Text) return;
      const c = columns[col];
      if (!c?.field) return;
      // 状態の列は遷移でしか変わらない（貼り付け・Delete での消去も送らない）。
      if (fsmRef.current && c.key === fsmRef.current.field) {
        toast({ title: `「${c.label}」は直接書き換えられません`, description: "セルを開いて、進める先の状態を選んでください。" });
        return;
      }
      // 確定先は編集を始めた時点の行（id）と rev。位置からは引かない（編集中に行がずれうる）。
      const ref = (cell as RowCell).rowRef;
      const d = display[row];
      const i = ref ? indexById.current.get(ref.id) : d?.kind === "row" ? d.index : undefined;
      if (i === undefined) {
        toast({
          variant: "destructive",
          title: "保存できませんでした",
          description: "編集していた行は削除されたか、見られなくなりました。",
        });
        return;
      }
      const current = rows.current[i];
      const expectedRev = ref?.rev ?? current.rev;
      // 比較・巻き戻しは編集を始めた時点の値ではなく今の行（他の人の更新を巻き戻さない）。
      const before = current;
      const parsed = parseInput(cell.data, c.field);
      if (!parsed.ok) {
        toast({ variant: "destructive", title: `「${c.label}」を保存できません`, description: parsed.error });
        return;
      }
      const prevValue = cellValue(before, c.key);
      if (JSON.stringify(prevValue ?? null) === JSON.stringify(parsed.value ?? null)) return;
      // 先に見せる（保存中は薄く色を付ける）。参照の列は選んだ候補の見出しも添える。
      let pickedLabels: Record<string, string> = {};
      if (isRefField(c.field) && cell.data.startsWith("{")) {
        try {
          pickedLabels = (JSON.parse(cell.data) as RefCellPayload).labels ?? {};
        } catch {
          pickedLabels = {};
        }
      }
      rows.current[i] = {
        ...before,
        data: { ...(before.data as object), [c.key]: parsed.value },
        ...(c.field.type === "record_ref"
          ? { link_labels: { ...((before.link_labels ?? {}) as Record<string, string>), ...pickedLabels } }
          : {}),
      };
      const id = before.id;
      pending.current.set(id, (pending.current.get(id) ?? 0) + 1);
      bump();
      const gen = generation.current;
      const run = (saveChain.current.get(id) ?? Promise.resolve())
        .then(async () => {
          const rev = followOwn(id, expectedRev);
          const saved = await updateRecord(tableId, id, { [c.key]: parsed.value }, rev);
          if (gen !== generation.current) return;
          const adv = ownAdvance.current.get(id) ?? new Map<number, number>();
          adv.set(rev, saved.rev);
          ownAdvance.current.set(id, adv);
          const j = indexById.current.get(saved.id);
          if (j !== undefined && saved.rev >= rows.current[j].rev) rows.current[j] = saved;
          announce(`「${c.label}」を保存しました`);
        })
        .catch(async (e: unknown) => {
          if (gen !== generation.current) return;
          const j = indexById.current.get(before.id);
          if (e instanceof DataApiError && e.revConflict) {
            // 他の人が先に更新した: 最新を読み直して見せる（自分の入力は反映しない）。
            let latest: DataRecord | null = null;
            try {
              latest = await getRecord(tableId, before.id);
            } catch {
              latest = null;
            }
            // 読み直しの間に行が消えた・並びが変わったかもしれないので、位置は待った後に引き直す。
            if (gen !== generation.current) return;
            const k = indexById.current.get(before.id);
            if (k !== undefined) {
              if (latest) rows.current[k] = latest;
              else if (rows.current[k].rev <= before.rev) rows.current[k] = before;
            }
            // 相手が変えたのが別の列（この列は編集を始めた時の値のまま）なら、自分の値だけを最新の版に
            // もう一度書ける（相手の値は壊さない）。同じ列なら上書きになるので案内だけにする。
            const startValue = (cell as RowCell).rowRef?.value;
            const otherColumn =
              latest !== null && startValue !== undefined && JSON.stringify(cellValue(latest, c.key) ?? null) === startValue;
            if (otherColumn && latest) {
              const base = latest;
              let handle: { dismiss: () => void } | null = null;
              handle = toast({
                title: "他の人が同じ行の別の列を先に更新しました",
                description: (
                  <span className="flex flex-col items-start gap-2">
                    <span>
                      「{c.label}」は変わっていないので、入力した値をもう一度書き込めます（相手の変更はそのまま残ります）。
                    </span>
                    <button
                      type="button"
                      data-testid="data-grid-reapply"
                      className="rounded-md border bg-card px-2.5 py-1 text-xs font-medium text-foreground hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      onClick={() => {
                        handle?.dismiss();
                        reapplyRef.current(base, c, parsed.value);
                      }}
                    >
                      入力をもう一度書き込む
                    </button>
                  </span>
                ),
                duration: 15_000,
              });
            } else {
              toast({
                title: "他の人が先に更新しました",
                description: "同じ列が更新されていたため、最新の内容を読み込み直しました。必要ならもう一度入力してください。",
              });
            }
          } else {
            // 入力を元に戻す。ただし保存待ちの間に SSE で新しい版（他の人の更新）が届いていれば、それがサーバの
            // 今の内容なので古い版で上書きしない。
            if (j !== undefined && rows.current[j].rev <= before.rev) rows.current[j] = before;
            // 書けなくなった（共有が editor → viewer に変わった等・見える権限は残るので購読は閉じない）: テーブルと
            // 閲覧者の文脈を取り直し、編集・取込の操作を消す（以後の入力が 403 を繰り返さない）。
            if (e instanceof DataApiError && e.status === 403) onSchemaChangedRef.current?.();
            const recomputing = e instanceof DataApiError ? e.derivedRecomputing : null;
            const labelOf = (key: string) => columns.find((x) => x.key === key)?.label ?? key;
            // 重複した列はサーバが名指しする（読める列だけ・無ければ今書いた列）。
            const dup = e instanceof DataApiError && e.uniqueViolation ? columns.find((x) => x.key === (e.field ?? c.key)) ?? c : null;
            toast({
              variant: "destructive",
              title: dup
                ? dup.field?.type === "record_ref"
                  ? `「${dup.label}」のリンク先は既に他のレコードから参照されています`
                  : `「${dup.label}」に同じ値のレコードが既にあります`
                : recomputing
                  ? `「${labelOf(recomputing.field)}」を再計算しています`
                  : "保存できませんでした",
              description: dup
                ? dup.field?.type === "record_ref"
                  ? "一対一・一対多のリンクは、参照先を 1 つの行からしか指せません。別の参照先を選んでください（入力は元に戻しました）。"
                  : "この列は重複できません。別の値を入れてください（入力は元に戻しました）。"
                : recomputing
                    ? "参照先の変更を受けた再計算が終わるまで、この行は保存できません。しばらくしてから再試行してください。"
                    : e instanceof Error
                      ? withFieldLabels(e.message, fieldsRef.current ?? columns.flatMap((x) => (x.field ? [x.field] : [])))
                      : String(e),
            });
          }
        })
        .finally(() => {
          const n = (pending.current.get(id) ?? 1) - 1;
          if (n > 0) pending.current.set(id, n);
          else pending.current.delete(id);
          if (saveChain.current.get(id) === run) saveChain.current.delete(id);
          bump();
        });
      saveChain.current.set(id, run);
    },
    [display, columns, tableId, bump, announce],
  );

  /// 編集欄を開く（glide は開くときだけ呼ぶ）。確定の値を入力欄から読む編集欄を使い、開いた行を覚える
  /// （描画中に呼ばれるので state は触らず ref だけ・知らせの解除は確定／取消の `onFinishedEditing`）。
  const columnsRef = React.useRef(columns);
  columnsRef.current = columns;
  // 編集欄の部品が読み込まれる前（ページで最初に開くとき）の打鍵を預かる（3-A-1）。
  const getCellContentRef = React.useRef(getCellContent);
  getCellContentRef.current = getCellContent;
  const selectionRef = React.useRef(selection);
  selectionRef.current = selection;
  const typeAhead = useGridTypeAhead(
    (cell) => {
      const c = getCellContentRef.current(cell);
      return c.kind === GridCellKind.Text && c.allowOverlay && !c.readonly;
    },
    () => selectionRef.current.current?.cell,
  );
  const TextEditor = React.useMemo(() => makeGridTextEditor(typeAhead), [typeAhead]);
  const provideEditor = React.useCallback((cell: GridCell) => {
    if (cell.kind !== GridCellKind.Text) return undefined;
    const rc = cell as RowCell;
    editing.current = rc.rowRef ?? null;
    const textEditor = !(fsmRef.current && rc.fsmState !== undefined && rc.rowRef) && !(rc.refField && rc.refValue);
    typeAhead.loaded(textEditor);
    // 参照の列は候補から選ぶ編集欄（A-6）。
    const f = fsmRef.current;
    if (f && rc.fsmState !== undefined && rc.rowRef) {
      // 状態の列は「進める先」のメニュー（サーバがいま実行できると答えた遷移だけ・2-C-P2-4）。
      const col = columnsRef.current.find((c) => c.key === f.field);
      const rowRef = rc.rowRef;
      const label = col?.label ?? f.field;
      return transitionCellEditor({
        label,
        current: rc.fsmState,
        load: () => getAllowedTransitions(tableIdRef.current, rowRef.id),
        onPick: (to, rev) => transitionRef.current(rowRef, to, label, rev),
      }) as ProvideEditorCallbackResult<GridCell>;
    }
    const field = rc.refField ? columnsRef.current.find((c) => c.key === rc.refField)?.field : null;
    if (field && rc.refValue) return refCellEditor(field, rc.refValue) as ProvideEditorCallbackResult<GridCell>;
    return TextEditor as ProvideEditorCallbackResult<GridCell>;
  }, [typeAhead, TextEditor]);
  const onFinishedEditing = React.useCallback(() => {
    editing.current = null;
    setEditStale(false);
  }, []);

  const onSelectionChange = React.useCallback((s: GridSelection) => {
    flushSync(() => setSelection(s));
  }, []);

  // ---- 行の削除（行番号で行を選んで「削除」・A-4） ----
  const selectedRecords = React.useMemo(() => {
    if (embedded || !canEdit || showingStale) return [];
    const out: DataRecord[] = [];
    for (const y of selection.rows) {
      const d = display[y];
      if (d?.kind !== "row") continue;
      const r = rows.current[d.index];
      if (r) out.push(r);
    }
    return out;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selection.rows, display, embedded, canEdit, showingStale, version]);
  const [confirmDelete, setConfirmDelete] = React.useState<DataRecord[] | null>(null);
  const deleteRecords = async (targets: DataRecord[]) => {
    const gen = generation.current;
    const results = await settleLimited(targets, DELETE_CONCURRENCY, (r) => deleteRecord(tableId, r.id, r.rev));
    if (gen !== generation.current) return;
    const gone = new Set<string>();
    let conflicts = 0;
    let firstError: string | null = null;
    results.forEach((res, i) => {
      if (res.status === "fulfilled") gone.add(targets[i].id);
      else if (res.reason instanceof DataApiError && res.reason.revConflict) conflicts += 1;
      else firstError ??= res.reason instanceof Error ? res.reason.message : String(res.reason);
    });
    if (gone.size) {
      rows.current = rows.current.filter((r) => !gone.has(r.id));
      rebuildIndex();
      report({ loaded: rows.current.length });
      setSelection({ columns: CompactSelection.empty(), rows: CompactSelection.empty() });
      refreshCountSoon(gen);
      bump();
    }
    if (conflicts || firstError) {
      const title = gone.size ? `${gone.size} 件を削除し、${targets.length - gone.size} 件は削除できませんでした` : "削除できませんでした";
      // 読み上げにも、残った行があることを伝える（成功件数だけだと全件消えたように聞こえる）。
      announce(conflicts ? `${title}。他の人が先に更新した行があります` : title);
      toast({
        variant: "destructive",
        title,
        description: conflicts
          ? "他の人が先に更新した行があります。内容を確かめてからもう一度削除してください。"
          : (firstError ?? undefined),
      });
      if (conflicts) resetRef.current?.();
    } else {
      toast({ title: `${gone.size.toLocaleString("ja-JP")} 件のレコードを削除しました` });
      announce(`${gone.size.toLocaleString("ja-JP")} 件のレコードを削除しました`);
    }
  };
  /// Delete キー: 行を選んでいるときはセルを空にせず、行の削除を確かめる（行ごと空にしない）。
  const onDelete = React.useCallback(
    (sel: GridSelection): boolean | GridSelection => {
      if (sel.rows.length > 0) {
        if (selectedRecords.length) setConfirmDelete(selectedRecords);
        return false;
      }
      return true;
    },
    [selectedRecords],
  );

  fetchNextRef.current = fetchNext;
  // 読み上げ用の表に出す範囲（見えている行・行の境目を越えたときだけ描き直す）。
  const [a11yWindow, setA11yWindow] = React.useState({ y: 0, height: 40 });
  const onVisibleRegionChanged = React.useCallback(
    (r: Rectangle) => {
      visibleRegion.current = r;
      setA11yWindow((w) => (w.y === r.y && w.height === r.height ? w : { y: r.y, height: r.height }));
      if (r.y + r.height + PREFETCH_ROWS >= display.length) void fetchNext();
      if (hasFileColumns) {
        const from = Math.max(0, Math.floor((r.y - FILE_NAME_OVERSCAN) / FILE_NAME_STEP) * FILE_NAME_STEP);
        const to = Math.ceil((r.y + r.height + FILE_NAME_OVERSCAN) / FILE_NAME_STEP) * FILE_NAME_STEP;
        setFileWindow((w) => (w.from === from && w.to === to ? w : { from, to }));
      }
    },
    [display.length, fetchNext, hasFileColumns],
  );

  /// 直前のクリック（mouseup）のセルと時刻。glide は「前のクリックから 500ms 以内」をセルに関係なくダブルクリック
  /// とみなすので、Enter で選択が移ったセルを直後にクリックすると編集が開いていた（2-D-P3-3）。
  const lastClick = React.useRef<{ col: number; row: number; at: number } | null>(null);
  /// 直前の 2 回の mouseup の時刻（どこで離したかを問わない）。前回の mouseup がこのグリッドのセルのクリック
  /// だったか（編集欄・メニューの中のクリックではないか）を見分ける。
  const ups = React.useRef<{ prev: number; last: number }>({ prev: 0, last: 0 });
  React.useEffect(() => {
    const onUp = () => {
      ups.current = { prev: ups.current.last, last: performance.now() };
    };
    window.addEventListener("mouseup", onUp, true);
    return () => window.removeEventListener("mouseup", onUp, true);
  }, []);
  const onCellClicked = React.useCallback(
    ([col, row]: Item, ev: { isDoubleClick?: boolean; preventDefault: () => void }) => {
      const prev = lastClick.current;
      lastClick.current = { col, row, at: performance.now() };
      // ダブルクリックとして編集を開くのは、前回の mouseup が同じセルのクリックだったときだけ。
      const prevWasThisCell =
        prev !== null && prev.col === col && prev.row === row && Math.abs(prev.at - ups.current.prev) < 100;
      if (ev.isDoubleClick && !prevWasThisCell) {
        // 同じセルの 2 回目のクリックではない（Enter で移った直後・メニューを閉じた直後）: 選ぶだけ。
        ev.preventDefault();
      }
      // glide はクリックしたセルを選んだあと、グリッドへのフォーカスを次の描画フレームまで遅らせる
      // （mousedown は既定の動作を止めているので、ブラウザもフォーカスを移さない）。その間のキー入力は
      // body に落ち、クリック直後の Enter・文字入力で編集が始まらない。クリックの確定（mouseup）で
      // 同期的にグリッドへフォーカスを移しておく（選択はこの時点で確定済み）。
      editorRef.current?.focus();
      const d = display[row];
      if (d?.kind !== "group") return;
      setCollapsed((s) => {
        const n = new Set(s);
        if (n.has(d.key)) n.delete(d.key);
        else n.add(d.key);
        return n;
      });
    },
    [display],
  );

  // ---- awareness（自分の位置を送る・他の人の位置を描く） ----
  const selectedCell = selection.current?.cell;
  const myPosition = React.useMemo(() => {
    if (embedded || !selectedCell || initial !== "ready") return null;
    const [col, row] = selectedCell;
    const d = display[row];
    const c = columns[col];
    if (d?.kind !== "row" || !c) return null;
    const r = rows.current[d.index];
    if (!r) return null;
    // 擬似列（作成日時など）はスキーマの列ではないので、行だけを知らせる。
    return { record_id: r.id, field: c.field ? c.key : null };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [embedded, selectedCell?.[0], selectedCell?.[1], display, columns, initial]);
  // ---- 読み上げ用の表（canvas の外・#116） ----
  const a11yRows = React.useMemo((): A11yRow[] => {
    if (initial !== "ready" && !showingStale) return [];
    const from = Math.max(0, a11yWindow.y);
    const to = Math.min(display.length, from + Math.min(A11Y_MAX_ROWS, Math.max(1, a11yWindow.height)));
    const out: A11yRow[] = [];
    for (let y = from; y < to; y++) {
      const d = display[y];
      if (d.kind === "group") {
        const cell = getCellContent([0, y]);
        out.push({ kind: "group", index: y, label: cell.kind === GridCellKind.Text ? cell.displayData.trim() : d.label });
      } else {
        out.push({
          kind: "row",
          index: y,
          cells: columns.map((_, x) => {
            const cell = getCellContent([x, y]);
            return cell.kind === GridCellKind.Text ? cell.displayData : "";
          }),
        });
      }
    }
    return out;
  }, [a11yWindow, display, columns, getCellContent, initial, showingStale]);
  // 選んだセルを読み上げる（glide の表を止めたので、フォーカスの移動では読まれない・矢印キーでの移動も含む）。
  const [cellAnnouncement, setCellAnnouncement] = React.useState("");
  React.useEffect(() => {
    if (!selectedCell || initial !== "ready") {
      // 選択を外したら消す（同じセルを選び直したとき、同じ文言でも改めて読み上げる）。
      setCellAnnouncement("");
      return;
    }
    const [col, row] = selectedCell;
    const d = display[row];
    const c = columns[col];
    if (!d || !c) return;
    const cell = getCellContentRef.current([col, row]);
    const text = cell.kind === GridCellKind.Text ? cell.displayData.trim() : "";
    setCellAnnouncement(d.kind === "group" ? text : `${c.label}: ${text || "空欄"}（${(row + 1).toLocaleString("ja-JP")} 行目）`);
    // 値の更新では読み直さない（選び直したときだけ・保存の結果は announce が知らせる）。列が変わったら同じ座標でも
    // 中身が違うので読み直す。並べ替え・絞り込みは読み直し（initial が ready を外れる）で一度消え、整ったら読み直す。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedCell?.[0], selectedCell?.[1], initial, columns]);
  const positionKey = myPosition ? `${myPosition.record_id}\u0001${myPosition.field ?? ""}` : "";
  const sentPosition = React.useRef("");
  React.useEffect(() => {
    if (embedded) return;
    const send = () => {
      sentPosition.current = positionKey;
      postAwareness(tableId, myPosition ?? { record_id: null, field: null }).catch(() => {
        // 位置は付加情報（失敗しても編集・閲覧は続ける）。
      });
    };
    // 選択の移動は少し待ってまとめる（矢印キーの連打で送り続けない）。離脱は前に送っていたときだけ。
    const t = window.setTimeout(() => {
      if (positionKey !== sentPosition.current) send();
    }, 250);
    // 選んでいる間は送り直す（サーバは 30 秒より古い位置を配らない）。
    const hb = myPosition ? window.setInterval(send, AWARENESS_HEARTBEAT_MS) : undefined;
    return () => {
      window.clearTimeout(t);
      if (hb) window.clearInterval(hb);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [positionKey, tableId, embedded]);
  // 画面を離れたら位置を消す（他の人の画面に古い枠を残さない）。
  React.useEffect(() => {
    if (embedded) return;
    return () => {
      if (sentPosition.current) {
        void postAwareness(tableId, { record_id: null, field: null }).catch(() => undefined);
        sentPosition.current = "";
      }
    };
  }, [tableId, embedded]);
  // 送り直しが途絶えた人（タブを閉じた等）は消す。
  React.useEffect(() => {
    if (embedded) return;
    const t = window.setInterval(() => {
      const now = Date.now();
      let changed = false;
      for (const [k, p] of peers.current) {
        if (now - p.seenAt > PEER_TTL_MS) {
          peers.current.delete(k);
          changed = true;
        }
      }
      if (changed) publishPeers();
    }, 5_000);
    return () => window.clearInterval(t);
  }, [embedded, publishPeers]);

  const highlightRegions = React.useMemo(() => {
    if (peers.current.size === 0 || showingStale) return undefined;
    const rowOf = new Map<number, number>();
    display.forEach((d, i) => {
      if (d.kind === "row") rowOf.set(d.index, i);
    });
    const colOf = new Map(columns.map((c, i) => [c.key, i]));
    // "solid" は塗り（透過色）＋枠（不透明の同じ色）。"solid-outline" は枠が背景と混ざって見えにくい。
    const out: { color: string; range: Rectangle; style: "solid" }[] = [];
    for (const p of peers.current.values()) {
      const idx = indexById.current.get(p.recordId);
      const y = idx === undefined ? undefined : rowOf.get(idx);
      if (y === undefined) continue;
      const x = p.field ? colOf.get(p.field) : undefined;
      out.push({
        color: withAlpha(peerColor(p.principal), 0.14),
        range: x === undefined ? { x: 0, y, width: columns.length, height: 1 } : { x, y, width: 1, height: 1 },
        style: "solid",
      });
    }
    return out.length ? out : undefined;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [peerVersion, display, columns, showingStale]);

  const rowHeight = ROW_HEIGHTS[grid?.row_height ?? "short"];

  // 右にまだ列があるときは右端に影を出す（スクロールバーが隠れる環境で、右端の列の右寄せの値が切れて
  // 空欄に見えていた・2-B-P3-7）。
  const containerRef = React.useRef<HTMLDivElement>(null);
  const [moreRight, setMoreRight] = React.useState(false);
  React.useEffect(() => {
    const scroller = containerRef.current?.querySelector<HTMLElement>(".dvn-scroller");
    if (!scroller) return;
    const update = () => setMoreRight(scroller.scrollLeft + scroller.clientWidth < scroller.scrollWidth - 2);
    update();
    scroller.addEventListener("scroll", update, { passive: true });
    const ro = new ResizeObserver(update);
    ro.observe(scroller);
    const inner = scroller.firstElementChild;
    if (inner) ro.observe(inner);
    return () => {
      scroller.removeEventListener("scroll", update);
      ro.disconnect();
    };
  }, [gridColumns, initial]);

  return (
    <div
      className={cn(
        "data-grid relative h-full w-full overflow-hidden bg-card",
        !bare && "rounded-lg border border-border shadow-xs",
      )}
      ref={containerRef}
      data-testid="data-grid"
      // 編集できるか（追加だけ・閲覧だけの人は 0・E2E が編集の操作を出していないことを確かめる）。
      data-editable={canEdit ? "1" : "0"}
      data-own-edit={!canEdit && editHandlers ? "1" : undefined}
      data-more-right={moreRight || undefined}
      data-loaded={status.current.loaded}
      data-first-render-ms={status.current.firstRenderMs ?? undefined}
    >
      <GridA11yTable
        label="レコードの一覧"
        headers={columns.map((c) => c.label)}
        rows={a11yRows}
        rowCount={done.current ? display.length + 1 : -1}
        selected={selectedCell ? [selectedCell[0], selectedCell[1]] : undefined}
      />
      {announcer}
      <p className="sr-only" aria-live="polite" aria-atomic="true" data-testid="data-grid-cell-announce">
        {cellAnnouncement}
      </p>
      {initial === "loading" && !showingStale ? (
        <div
          className="absolute inset-0 z-10 flex items-center justify-center gap-2 bg-card/70 text-sm text-muted-foreground"
          role="status"
        >
          <Loader2 className="size-4 animate-spin" aria-hidden />
          読み込み中…
        </div>
      ) : null}
      {/* 読み直し・準備中の間は直前の行を薄く残し、上に状態だけを出す（失敗の文言・再試行は出さない）。 */}
      {showingStale ? <div className="pointer-events-none absolute inset-0 z-10 bg-card/55" aria-hidden /> : null}
      {initial === "loading" && showingStale ? (
        <div className="absolute left-1/2 top-12 z-20 inline-flex -translate-x-1/2 items-center gap-1.5 rounded-full border bg-card px-3 py-1.5 text-xs text-muted-foreground shadow-md" role="status">
          <Loader2 className="size-3.5 animate-spin" aria-hidden />
          読み込み中…
        </div>
      ) : null}
      {initial === "preparing" ? (
        <div
          className={cn(
            "z-20 flex flex-col items-center justify-center gap-2 text-sm text-muted-foreground",
            showingStale
              ? "absolute left-1/2 top-12 w-[min(32rem,calc(100%-2rem))] -translate-x-1/2 rounded-xl border bg-card px-4 py-3 text-center shadow-md"
              : "absolute inset-0 bg-card",
          )}
          role="status"
          data-testid="data-grid-waiting"
        >
          <span className="inline-flex items-center gap-2 text-balance text-foreground">
            <Loader2 className="size-4 shrink-0 animate-spin text-primary" aria-hidden />
            {waiting?.message ?? "並べ替え・絞り込みの準備をしています"}
          </span>
          {waiting?.progress != null ? (
            <span className="h-1.5 w-48 overflow-hidden rounded-full bg-muted" aria-label={`進捗 ${Math.round(waiting.progress * 100)}%`}>
              <span
                className="block h-full rounded-full bg-primary transition-[width] duration-500"
                style={{ width: `${Math.max(4, Math.round(waiting.progress * 100))}%` }}
              />
            </span>
          ) : null}
          <span className="text-xs">準備ができたら自動で表示します</span>
        </div>
      ) : null}
      {initial === "error" ? (
        <div className="absolute inset-0 z-10 flex flex-col items-center justify-center gap-3 bg-card text-sm text-muted-foreground">
          <p className="max-w-sm text-balance text-center">{failure ?? "行を読み込めませんでした"}</p>
          <button
            type="button"
            onClick={() => reset()}
            className="inline-flex items-center gap-1.5 rounded-md border px-3 py-1.5 text-xs font-medium text-foreground hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <RefreshCw className="size-3.5" aria-hidden />
            もう一度読み込む
          </button>
        </div>
      ) : null}
      {initial === "ready" && display.length === 0 && done.current ? (
        // 0 行: 絞り込みが掛かっていれば「条件に合う行が無い」、無ければテーブルが空（D-13）。
        query.filter ? (
          <div className="pointer-events-none absolute inset-x-0 top-24 z-10 text-center text-sm text-muted-foreground" data-testid="data-grid-empty">
            条件に合うレコードはありません
          </div>
        ) : (
          <div
            className="absolute left-1/2 top-20 z-10 flex -translate-x-1/2 flex-col items-center gap-2.5 rounded-xl border bg-card px-6 py-5 text-center text-sm text-muted-foreground shadow-xs"
            data-testid="data-grid-empty"
          >
            {/* 追加だけの人に見えるのは自分が追加したレコードと個別に共有されたレコード（他の人のレコードの有無は言わない）。 */}
            <p>{addOnly ? "まだ自分が追加したレコードはありません" : "まだレコードがありません"}</p>
            {onAddRecord && (canEdit || addOnly) ? (
              <button
                type="button"
                onClick={onAddRecord}
                className="inline-flex items-center gap-1.5 rounded-md border bg-card px-3 py-1.5 text-xs font-medium text-foreground shadow-xs hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              >
                <Plus className="size-3.5" aria-hidden />
                最初のレコードを追加
              </button>
            ) : null}
          </div>
        )
      ) : null}
      {selectedRecords.length > 0 && !confirmDelete ? (
        <div
          role="toolbar"
          aria-label="選択した行の操作"
          data-testid="data-grid-selection"
          className={cn(
            "absolute left-4 z-20 flex items-center gap-2 rounded-xl border bg-card px-3 py-1.5 text-xs shadow-md",
            hasNewRows || live ? "bottom-16" : "bottom-4",
          )}
        >
          <span className="tabular-nums">{selectedRecords.length.toLocaleString("ja-JP")} 件を選択中</span>
          <button
            type="button"
            onClick={() => setConfirmDelete(selectedRecords)}
            data-testid="data-grid-delete-rows"
            className="inline-flex items-center gap-1 rounded-md border border-destructive/40 px-2 py-1 font-medium text-destructive hover:bg-destructive/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <Trash2 className="size-3.5" aria-hidden />
            削除
          </button>
          <button
            type="button"
            onClick={() => setSelection({ columns: CompactSelection.empty(), rows: CompactSelection.empty() })}
            className="rounded-md px-2 py-1 text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            選択を外す
          </button>
        </div>
      ) : null}
      <ConfirmDialog
        open={confirmDelete !== null}
        onOpenChange={(o) => !o && setConfirmDelete(null)}
        title={`${(confirmDelete?.length ?? 0).toLocaleString("ja-JP")} 件のレコードを削除しますか？`}
        description="削除したレコードは元に戻せません。リンクしている他のレコードからも外れます。"
        confirmLabel="削除する"
        destructive
        onConfirm={async () => {
          if (confirmDelete) await deleteRecords(confirmDelete);
        }}
      />
      {editStale ? (
        <div
          role="alert"
          data-testid="data-grid-edit-stale"
          className={cn(
            // 編集欄（行の位置）に重ならないよう下端に出す（「新しいレコード」の案内があればその上）。
            "absolute left-1/2 z-20 flex w-[min(32rem,calc(100%-2rem))] -translate-x-1/2 items-start gap-2 rounded-xl border border-destructive/40 bg-card px-3 py-2 text-xs shadow-md",
            hasNewRows || live ? "bottom-16" : "bottom-4",
          )}
        >
          <AlertTriangle className="mt-0.5 size-4 shrink-0 text-destructive" aria-hidden />
          <span className="flex-1 text-balance">
            編集中に他の人がこの行を更新しました。確定しても上書きはせず、最新の内容を読み込み直します（Esc で編集をやめられます）。
          </span>
        </div>
      ) : null}
      {hasNewRows ? (
        <button
          type="button"
          onClick={() => reset()}
          data-testid="data-grid-new-rows"
          className="absolute bottom-4 left-1/2 z-20 inline-flex -translate-x-1/2 items-center gap-1.5 rounded-full border border-primary/30 bg-card px-3 py-1.5 text-xs font-medium text-primary shadow-md transition-colors hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <RefreshCw className="size-3.5" aria-hidden />
          {newRowsUncounted
            ? newRows > 0
              ? `新しいレコード ${newRows.toLocaleString("ja-JP")} 件以上 · 表示する`
              : "新しいレコードがあります · 表示する"
            : `新しいレコード ${newRows.toLocaleString("ja-JP")} 件 · 表示する`}
        </button>
      ) : null}
      {live && initial === "ready" ? (
        <div
          role="status"
          data-testid="data-grid-live-problem"
          className="absolute bottom-4 left-1/2 z-20 flex w-[min(30rem,calc(100%-2rem))] -translate-x-1/2 items-center gap-2 rounded-xl border bg-card px-3 py-2 text-xs shadow-md"
        >
          {live.kind === "reconnecting" ? (
            <Loader2 className="size-4 shrink-0 animate-spin text-muted-foreground" aria-hidden />
          ) : (
            <WifiOff className="size-4 shrink-0 text-muted-foreground" aria-hidden />
          )}
          <span className="flex-1 text-balance">
            {live.kind === "signed_out"
              ? "ログインが切れたため、他の人の変更の自動反映を止めました。もう一度ログインしてください。"
              : live.kind === "reconnecting"
                ? "サーバーとの接続が切れました。再接続しています（表示中の行は古い可能性があります）。"
                : "他の人の変更の自動反映が止まりました。表示中の行は古い可能性があります。"}
          </span>
          {live.kind !== "signed_out" ? (
            <button
              type="button"
              onClick={() => reset()}
              className="inline-flex shrink-0 items-center gap-1 rounded-md border px-2 py-1 font-medium text-foreground hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              <RefreshCw className="size-3.5" aria-hidden />
              読み直す
            </button>
          ) : null}
        </div>
      ) : null}
      <DataEditor
        ref={editorRef}
        theme={glideTheme}
        columns={gridColumns}
        rows={totalRows}
        rowHeight={rowHeight}
        getCellContent={getCellContent}
        onCellEdited={editHandlers ? onCellEdited : undefined}
        provideEditor={editHandlers ? provideEditor : undefined}
        onFinishedEditing={editHandlers ? onFinishedEditing : undefined}
        onKeyDown={editHandlers ? typeAhead.onKeyDown : undefined}
        // 選択中のセルをもう一度クリックしても編集欄を開かない（開いたまま Enter を押すと「変更なしで確定 →
        // 1 つ下へ移動」になり、続けて打った文字が下の行に保存されていた・D-10）。編集は Enter・ダブルクリック・
        // 文字の入力で始める（表計算と同じ）。
        cellActivationBehavior="double-click"
        // F2 でも編集を始め、Backspace でも空にする（表計算と同じ・A P3）。
        keybindings={GRID_KEYBINDINGS}
        onCellClicked={onCellClicked}
        onVisibleRegionChanged={onVisibleRegionChanged}
        gridSelection={selection}
        // 選択は同期で確定する（クリック直後の Enter・打鍵が、選択の反映前の描画に届いて取りこぼされない）。
        onGridSelectionChange={onSelectionChange}
        onDelete={editHandlers && !embedded ? onDelete : undefined}
        highlightRegions={highlightRegions}
        onHeaderClicked={onHeaderClick ? (col) => columns[col] && onHeaderClick(columns[col].key) : undefined}
        onHeaderMenuClick={onHeaderMenu ? (col, b) => columns[col] && onHeaderMenu(columns[col].key, b) : undefined}
        onColumnResize={
          onColumnResize ? (c, w) => onColumnResize(String(c.id), w, false) : undefined
        }
        onColumnResizeEnd={
          onColumnResize ? (c, w) => onColumnResize(String(c.id), w, true) : undefined
        }
        onColumnMoved={
          onColumnMove
            ? (from, to) => {
                const a = columns[from];
                const b = columns[to];
                if (a && b) onColumnMove(a.key, b.key);
              }
            : undefined
        }
        freezeColumns={freezeColumns}
        // 見出しのクリックは並べ替え（列の選択にしない・選択色で見出しが読めなくなるのを避ける）。
        columnSelect="none"
        // 行番号のクリックで行を選ぶ（選んだ行を削除できる・A-4）。
        rowMarkers={embedded ? "none" : canEdit ? "clickable-number" : "number"}
        smoothScrollX
        smoothScrollY
        width="100%"
        height="100%"
        getCellsForSelection
        experimental={GLIDE_EXPERIMENTAL}
      />
      {moreRight ? (
        <div
          aria-hidden
          className="pointer-events-none absolute inset-y-0 right-0 z-[5] w-6 bg-gradient-to-l from-foreground/10 to-transparent"
          data-testid="data-grid-more-right"
        />
      ) : null}
      <div id="portal" style={{ position: "fixed", left: 0, top: 0, zIndex: 9999 }} />
    </div>
  );
});

