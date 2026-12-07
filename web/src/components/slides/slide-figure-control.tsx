"use client";

import { ChartColumn, Minus, Plus, Ruler, Table2 } from "lucide-react";
import * as React from "react";

import { keepCanvasFocus, type FigureState } from "@/components/slides/editor-bridge";
import { ChartDataDialog } from "@/components/slides/slide-chart-data";
import type { EditorController } from "@/components/slides/slide-editor-host";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";

/// − 値 ＋ の段（キャンバスの選択を保つため mousedown を止める）。
function Stepper({
  label,
  value,
  display,
  min,
  max,
  onStep,
  testId,
  hint,
}: {
  label: string;
  /// 名前の下に淡く添える文字（工程表の目盛りなど）。
  hint?: string | null;
  value: number;
  display: string;
  min: number;
  max: number;
  onStep: (delta: 1 | -1) => void;
  testId: string;
}) {
  const keep = (e: React.MouseEvent) => e.preventDefault();
  return (
    <div className="flex items-center justify-between gap-3" data-testid={testId}>
      <span className="min-w-0">
        <span className="block text-[13px]">{label}</span>
        {hint ? (
          <span className="block truncate text-xs text-muted-foreground" data-testid={`${testId}-hint`}>
            {hint}
          </span>
        ) : null}
      </span>
      <div className="flex items-center gap-0.5">
        <Button
          type="button"
          variant="ghost"
          size="icon"
          className="size-7"
          aria-label={`${label}を減らす`}
          disabled={value <= min}
          onMouseDown={keep}
          onClick={() => onStep(-1)}
          data-testid={`${testId}-down`}
        >
          <Minus className="size-3.5" aria-hidden />
        </Button>
        <output className="w-12 text-center text-[13px] font-medium tabular-nums" data-testid={`${testId}-value`}>
          {display}
        </output>
        <Button
          type="button"
          variant="ghost"
          size="icon"
          className="size-7"
          aria-label={`${label}を増やす`}
          disabled={value >= max}
          onMouseDown={keep}
          onClick={() => onStep(1)}
          data-testid={`${testId}-up`}
        >
          <Plus className="size-3.5" aria-hidden />
        </Button>
      </div>
    </div>
  );
}

/// 図の部品（棒グラフ・折れ線・工程表）の値。選んだ棒の長さ（折れ線は点の高さ）、工程表の帯の開始・期間、
/// グラフ全体の棒（点）を数値の比に合わせる操作をまとめる。図の外を選んでいるときは押せない。
export function FigureControl({
  figure,
  controller,
}: {
  figure: FigureState | null;
  controller: React.RefObject<EditorController | null>;
}) {
  const [open, setOpen] = React.useState(false);
  const [sheetOpen, setSheetOpen] = React.useState(false);
  // データシートへ移るときは、閉じたポップオーバーがボタンへフォーカスを戻さないようにする
  // （戻すとシートの最初のセルからフォーカスを奪う）。
  const toSheet = React.useRef(false);
  const c = () => controller.current;
  const inFigure = figure !== null;
  // キャンバス（iframe）でのクリックは外側クリックとして届かないので、図の外を選んだら閉じておく
  // （開いたままだと、次に図を選んだときに勝手に開き直る）。
  React.useEffect(() => {
    if (!inFigure) setOpen(false);
  }, [inFigure]);
  const from = figure?.from ?? null;
  const span = figure?.span ?? null;
  // 折れ線は棒ではなく点の高さで、構成比は片の割合で値を描く。
  const kind = figure?.data?.kind;
  const line = kind === "line-chart";
  return (
    <>
      <Popover open={open && figure !== null} onOpenChange={setOpen}>
        <Tooltip>
          <TooltipTrigger asChild>
            <PopoverTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                disabled={figure === null}
                aria-label="図の値"
                onMouseDown={(e) => e.preventDefault()}
                className="size-8 shrink-0 text-foreground/75 hover:text-foreground"
                data-testid="slide-figure"
              >
                <ChartColumn className="size-[17px]" aria-hidden />
              </Button>
            </PopoverTrigger>
          </TooltipTrigger>
          <TooltipContent side="bottom">図の値</TooltipContent>
        </Tooltip>
        <PopoverContent
          align="start"
          className="w-60 space-y-2 p-3"
          onCloseAutoFocus={(e) => {
            if (toSheet.current) {
              toSheet.current = false;
              e.preventDefault();
            } else keepCanvasFocus(e);
          }}
          data-testid="slide-figure-panel"
        >
          {figure?.data ? (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="w-full justify-start gap-2"
              onClick={() => {
                toSheet.current = true;
                setOpen(false);
                setSheetOpen(true);
              }}
              data-testid="slide-figure-data"
            >
              <Table2 className="size-3.5" aria-hidden />
              データを編集
            </Button>
          ) : null}
          {figure?.bar != null ? (
            <Stepper
              label={line ? "点の高さ" : "棒の長さ"}
              value={figure.bar}
              display={`${figure.bar}%`}
              min={5}
              max={100}
              onStep={(d) => c()?.figure({ bar: d })}
              testId="slide-figure-bar"
            />
          ) : null}
          {from !== null && span !== null ? (
            <>
              <Stepper
                label="開始"
                value={from}
                display={`${from} 列目`}
                min={1}
                max={12}
                onStep={(d) => c()?.figure({ from: d })}
                testId="slide-figure-from"
                hint={figure?.fromLabel}
              />
              <Stepper
                label="期間"
                value={span}
                display={`${span} 列`}
                min={1}
                max={13 - from}
                onStep={(d) => c()?.figure({ span: d })}
                testId="slide-figure-span"
                hint={figure?.endLabel ? `${figure.endLabel} まで` : null}
              />
            </>
          ) : null}
          {figure?.fit ? (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="mt-1 w-full justify-start gap-2"
              disabled={!figure.fittable}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => c()?.fitFigure()}
              data-testid="slide-figure-fit"
            >
              <Ruler className="size-3.5" aria-hidden />
              {line ? "点の高さを数値の比に合わせる" : kind === "donut" ? "割合を数値に合わせる" : "棒を数値の比に合わせる"}
            </Button>
          ) : null}
          {figure?.fit && !figure.fittable ? (
            <p className="text-xs text-pretty text-muted-foreground" data-testid="slide-figure-fit-hint">
              {kind === "donut"
                ? "値が読めない行、負の値、単位の違う行があるか、合計が 0 だと合わせられません"
                : `値が読めない${kind === "hbars" ? "行" : "列"}、負の値、単位の違う${kind === "hbars" ? "行" : "列"}があると合わせられません`}
            </p>
          ) : null}
        </PopoverContent>
      </Popover>
      <ChartDataDialog
        data={figure?.data ?? null}
        open={sheetOpen}
        onOpenChange={setSheetOpen}
        onApply={(rows, base) => c()?.chartData(rows, base)}
      />
    </>
  );
}
