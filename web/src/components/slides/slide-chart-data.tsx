"use client";

/// グラフのデータシート。縦棒・折れ線・横棒グラフの 項目・値・強調 を表で編集し、行の追加・削除・並べ替えを
/// まとめて 1 回で反映する（取り消しも 1 回で戻る）。棒の長さは値の比から決まり、表の右端に
/// 反映後の長さを前もって描く。

import { GripVertical, Plus, Trash2 } from "lucide-react";
import * as React from "react";

import { keepCanvasFocus } from "@/components/slides/editor-bridge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  CHART_LABEL_MAX,
  CHART_ROWS_MAX,
  CHART_VALUE_MAX,
  type ChartData,
  type ChartRow,
  parseFigureValue,
  percentTotal,
  sameChart,
  scaleChart,
} from "@/lib/slides/chart-data";
import { cn } from "@/lib/utils";

interface Row extends ChartRow {
  key: number;
}

const isBlank = (r: ChartRow) => !r.label.trim() && !r.value.trim();

/// 変換の確定・取り消しのキーか（Safari は確定の Enter で isComposing を false にし、keyCode 229 を送る）。
const composing = (e: KeyboardEvent) => e.isComposing || e.keyCode === 229;

const CELL =
  "h-9 w-full min-w-0 rounded-[3px] bg-transparent px-2.5 text-sm outline-none placeholder:text-muted-foreground/60 focus-visible:bg-background focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset";

export function ChartDataDialog({
  data,
  open,
  onOpenChange,
  onApply,
}: {
  /// 選択中のグラフの今の行。表は開いた時点の行で始め、開いている間にグラフが他で変わったら
  /// （共同編集で直された・選択が外れた）反映を止めて知らせる。
  data: ChartData | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /// base は開いた時点の読み出し（砂箱でも同じ照合をして、古い表で上書きしない）。
  onApply: (rows: ChartRow[], base: ChartData) => void;
}) {
  const nextKey = React.useRef(0);
  const [base, setBase] = React.useState<ChartData | null>(null);
  const [rows, setRows] = React.useState<Row[]>([]);
  const [dragging, setDragging] = React.useState<number | null>(null);
  const grid = React.useRef<HTMLDivElement>(null);
  // 次に描いたあとでフォーカスを移すセル（行の追加・削除・並べ替えのあと）。
  const pendingFocus = React.useRef<{ row: number; col: number } | null>(null);

  const withKey = (r: ChartRow): Row => ({ ...r, key: nextKey.current++ });

  const load = (d: ChartData) => {
    setBase(d);
    setRows(d.rows.map(withKey));
  };

  React.useEffect(() => {
    if (open && data) load(data);
    else if (!open) setBase(null);
    // 開いた時点の行だけを使う（data は選択の更新のたびに作り直されるので依存に入れない）。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  React.useLayoutEffect(() => {
    const at = pendingFocus.current;
    if (!at) return;
    pendingFocus.current = null;
    grid.current?.querySelector<HTMLElement>(`[data-cell="${at.row}-${at.col}"]`)?.focus();
  });

  const filled = rows.filter((r) => !isBlank(r));
  // 縦棒に目標の線があれば、反映したときと同じく、棒と目標を合わせて決めた尺度（scaleChart）で見本を描く。
  const bars = base ? scaleChart(base.kind, filled.map((r) => r.value.trim()), base.target).bars : null;
  const trimmed = rows.map((r) => ({ ...r, label: r.label.trim(), value: r.value.trim() }));
  const changed = base !== null && !sameChart(base, { ...base, rows: trimmed });
  // 開いてからグラフが他で変わった（共同編集で直された・選択が外れた）。古い表では反映しない。
  const stale = base !== null && !sameChart(base, data);
  const full = rows.length >= CHART_ROWS_MAX;
  // 値の入った行が 1 つも無ければ、棒の長さはそのまま（決めようがない）なので注意は出さない。
  // 構成比で値がすべて 0 なら、輪を分けようがない。割合を今のままにして文字だけを 0 に書き換えると、
  // 輪と値が食い違うので、反映させない。
  const zeroTotal =
    base?.kind === "donut" && filled.length > 0 && filled.every((r) => parseFigureValue(r.value.trim())?.n === 0);
  const unfit = filled.length > 0 && bars === null && !zeroTotal;
  // 構成比で、% で書いた値の合計が 100 でない（片は値の比で描くので、書いた % と片の大きさがずれる）。
  const total = base?.kind === "donut" && bars ? percentTotal(filled.map((r) => r.value.trim())) : null;
  const offTotal = total !== null && Math.abs(total - 100) >= 0.5 ? total : null;
  const unit = base?.kind === "hbars" || base?.kind === "donut" ? "行" : "列";
  // 値の比で決まるもの（折れ線は点の高さ、構成比は割合、棒グラフは棒の長さ）。
  const size =
    base?.kind === "line-chart"
      ? { head: "高さ", what: "点の高さ" }
      : base?.kind === "donut"
        ? { head: "割合", what: "割合" }
        : { head: "棒", what: "棒の長さ" };

  const update = (key: number, patch: Partial<ChartRow>) =>
    setRows((rs) => rs.map((r) => (r.key === key ? { ...r, ...patch } : r)));

  const addRow = (focusCol = 1) => {
    if (full) return;
    pendingFocus.current = { row: rows.length, col: focusCol };
    setRows((rs) => [...rs, withKey({ label: "", value: "", strong: false, source: null })]);
  };

  const removeRow = (index: number) => {
    pendingFocus.current = rows.length > 1 ? { row: Math.min(index, rows.length - 2), col: 1 } : null;
    setRows((rs) => rs.filter((_, i) => i !== index));
  };

  const move = (from: number, to: number, focusCol?: number) => {
    if (to < 0 || to >= rows.length || from === to) return;
    if (focusCol !== undefined) pendingFocus.current = { row: to, col: focusCol };
    setRows((rs) => {
      const next = rs.slice();
      const [r] = next.splice(from, 1);
      next.splice(to, 0, r);
      return next;
    });
  };

  const apply = () => {
    if (!base || !filled.length || !changed || stale || zeroTotal) return;
    onApply(
      trimmed.filter((r) => r.label || r.value).map(({ label, value, strong, source }) => ({ label, value, strong, source })),
      base,
    );
    onOpenChange(false);
  };

  /// 表計算と同じ動き: Enter で下の行へ（最後の行なら行を足す）、Shift+Enter で上の行へ、
  /// Alt+↑↓ で行を入れ替える、⌘/Ctrl+Enter で反映する。
  const onCellKey = (e: React.KeyboardEvent<HTMLInputElement>, row: number, col: number) => {
    if (composing(e.nativeEvent)) return;
    if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      apply();
    } else if (e.key === "Enter") {
      e.preventDefault();
      const to = row + (e.shiftKey ? -1 : 1);
      if (to >= rows.length) addRow(col);
      else if (to >= 0) grid.current?.querySelector<HTMLElement>(`[data-cell="${to}-${col}"]`)?.focus();
    } else if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
      e.preventDefault();
      move(row, row + (e.key === "ArrowUp" ? -1 : 1), col);
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className="gap-5 sm:max-w-[560px]"
        onCloseAutoFocus={keepCanvasFocus}
        onOpenAutoFocus={(e) => {
          // 開いたら最初の項目名に入る（強調の切替より、文字を直すことの方が多い）。行は開いた直後の
          // 描画で入るので、その後で探す。
          e.preventDefault();
          const content = e.currentTarget as HTMLElement;
          requestAnimationFrame(() => content.querySelector<HTMLElement>('[data-cell="0-1"]')?.focus());
        }}
        // 変換を取り消す Escape で、表ごと閉じて編集を失わない。
        onEscapeKeyDown={(e) => {
          if (composing(e)) e.preventDefault();
        }}
        data-testid="slide-chart-data"
      >
        <DialogHeader>
          <DialogTitle>グラフのデータ</DialogTitle>
          <DialogDescription className="sr-only">
            {`項目と値を編集します。${size.what}は値の比で決まります。`}Enter で下の行へ移り、Alt と上下の矢印キーで
            行を並べ替えます。
          </DialogDescription>
        </DialogHeader>

        <div className="overflow-hidden rounded-lg border">
          <div
            ref={grid}
            role="table"
            aria-label="グラフのデータ"
            className="grid grid-cols-[28px_36px_minmax(0,1fr)_112px_88px_36px] text-sm"
          >
            <div role="row" className="contents">
              {["", "強調", "項目", "値", size.head, ""].map((h, i) => (
                <div
                  key={i}
                  role="columnheader"
                  className={cn(
                    "border-b bg-muted/40 px-2.5 py-2 text-xs font-medium text-muted-foreground",
                    (i === 0 || i === 1 || i === 5) && "px-0 text-center",
                    i === 3 && "text-right",
                  )}
                >
                  {h ? h : <span className="sr-only">{i === 0 ? "並べ替え" : "削除"}</span>}
                </div>
              ))}
            </div>
            {rows.map((r, i) => {
              const filledIndex = isBlank(r) ? -1 : filled.indexOf(r);
              const bar = bars && filledIndex >= 0 ? bars[filledIndex] : null;
              const name = r.label.trim() || `${i + 1} ${unit}目`;
              return (
                <div
                  key={r.key}
                  role="row"
                  className={cn("group contents", dragging === i && "[&>*]:bg-muted/60")}
                  data-testid="slide-chart-data-row"
                  onDragOver={(e) => {
                    if (dragging === null) return;
                    e.preventDefault();
                    if (dragging !== i) {
                      move(dragging, i);
                      setDragging(i);
                    }
                  }}
                >
                  <div
                    role="cell"
                    className="flex items-center justify-center border-b text-muted-foreground/50 group-last:border-b-0"
                  >
                    <span
                      draggable
                      onDragStart={(e) => {
                        e.dataTransfer.effectAllowed = "move";
                        // Firefox はデータの無いドラッグを始めない。
                        e.dataTransfer.setData("text/plain", "");
                        setDragging(i);
                      }}
                      onDragEnd={() => setDragging(null)}
                      className="cursor-grab rounded p-1 hover:bg-muted hover:text-foreground active:cursor-grabbing"
                      title="ドラッグで並べ替え（Alt+↑↓）"
                      aria-hidden
                    >
                      <GripVertical className="size-3.5" />
                    </span>
                  </div>
                  <div role="cell" className="flex items-center justify-center border-b group-last:border-b-0">
                    <button
                      type="button"
                      role="switch"
                      aria-checked={r.strong}
                      aria-label={`${name}を強調する`}
                      data-cell={`${i}-0`}
                      onClick={() => update(r.key, { strong: !r.strong })}
                      className="grid size-7 place-items-center rounded-md outline-none hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring"
                      data-testid="slide-chart-data-strong"
                    >
                      <span
                        className={cn(
                          "block size-3.5 rounded-[3px] transition-colors",
                          r.strong ? "bg-primary" : "bg-muted-foreground/25",
                        )}
                      />
                    </button>
                  </div>
                  <div role="cell" className="flex items-center border-b border-l px-1 group-last:border-b-0">
                    <input
                      className={CELL}
                      value={r.label}
                      maxLength={CHART_LABEL_MAX}
                      placeholder="項目名"
                      aria-label={`${i + 1} ${unit}目の項目`}
                      data-cell={`${i}-1`}
                      onChange={(e) => update(r.key, { label: e.target.value })}
                      onKeyDown={(e) => onCellKey(e, i, 1)}
                      data-testid="slide-chart-data-label"
                    />
                  </div>
                  <div role="cell" className="flex items-center border-b border-l px-1 group-last:border-b-0">
                    <input
                      className={cn(CELL, "text-right tabular-nums")}
                      value={r.value}
                      maxLength={CHART_VALUE_MAX}
                      placeholder="0"
                      aria-label={`${name}の値`}
                      data-cell={`${i}-2`}
                      onChange={(e) => update(r.key, { value: e.target.value })}
                      onKeyDown={(e) => onCellKey(e, i, 2)}
                      data-testid="slide-chart-data-value"
                    />
                  </div>
                  <div role="cell" className="flex items-center border-b border-l px-2.5 group-last:border-b-0">
                    <div className="h-2 w-full overflow-hidden rounded-full bg-muted" aria-hidden>
                      {bar !== null ? (
                        <div
                          className={cn(
                            "h-full rounded-full transition-[width] duration-200",
                            r.strong ? "bg-primary" : "bg-muted-foreground/40",
                          )}
                          style={{ width: `${bar}%` }}
                          data-testid="slide-chart-data-bar"
                        />
                      ) : null}
                    </div>
                  </div>
                  <div role="cell" className="flex items-center justify-center border-b group-last:border-b-0">
                    <Button
                      type="button"
                      variant="ghost"
                      size="icon"
                      className="size-7 text-muted-foreground opacity-60 group-hover:opacity-100 focus-visible:opacity-100"
                      aria-label={`${name}を削除`}
                      disabled={rows.length <= 1}
                      onClick={() => removeRow(i)}
                      data-testid="slide-chart-data-remove"
                    >
                      <Trash2 className="size-3.5" aria-hidden />
                    </Button>
                  </div>
                </div>
              );
            })}
          </div>
          <button
            type="button"
            onClick={() => addRow()}
            disabled={full}
            className="flex h-9 w-full items-center gap-1.5 border-t px-3 text-sm text-muted-foreground outline-none hover:bg-muted/50 hover:text-foreground focus-visible:bg-muted/50 focus-visible:text-foreground disabled:pointer-events-none disabled:opacity-50"
            data-testid="slide-chart-data-add"
          >
            <Plus className="size-3.5" aria-hidden />
            {full ? `${unit}は ${CHART_ROWS_MAX} つまでです` : `${unit}を追加`}
          </button>
        </div>

        <div role="status" className="-mt-2 empty:hidden">
          {stale ? (
            <p
              className="flex flex-wrap items-center gap-x-2 text-xs text-pretty text-destructive"
              data-testid="slide-chart-data-stale"
            >
              開いてから、このグラフが他で変更されました。
              {data ? (
                <button
                  type="button"
                  className="font-medium underline underline-offset-2"
                  onClick={() => load(data)}
                  data-testid="slide-chart-data-reload"
                >
                  最新の値を読み込む
                </button>
              ) : (
                "グラフを選び直して開き直してください。"
              )}
            </p>
          ) : zeroTotal ? (
            <p className="text-xs text-pretty text-muted-foreground" data-testid="slide-chart-data-zero">
              値がすべて 0 なので、割合を決められません。0 より大きい値を 1 つ以上入れてください
            </p>
          ) : unfit ? (
            <p className="text-xs text-pretty text-muted-foreground" data-testid="slide-chart-data-unfit">
              {`値が読めない${unit}・負の値・単位の違う${unit}があるため、${size.what}は今のままにします`}
            </p>
          ) : offTotal !== null ? (
            <p className="text-xs text-pretty text-muted-foreground" data-testid="slide-chart-data-total">
              {`値の合計が ${offTotal}% です。割合は値の比で描きます`}
            </p>
          ) : null}
        </div>

        <DialogFooter>
          <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
            キャンセル
          </Button>
          <Button
            type="button"
            onClick={apply}
            disabled={!filled.length || !changed || stale || zeroTotal}
            data-testid="slide-chart-data-apply"
          >
            反映
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
