"use client";

import {
  BetweenHorizontalEnd,
  BetweenHorizontalStart,
  BetweenVerticalEnd,
  BetweenVerticalStart,
  Columns3,
  Rows3,
  Table2,
  type LucideIcon,
} from "lucide-react";
import * as React from "react";

import { keepCanvasFocus, type TableOp, type TableState } from "@/components/slides/editor-bridge";
import type { EditorController } from "@/components/slides/slide-editor-host";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";

const INSERTS: { op: TableOp; label: string; icon: LucideIcon; can: keyof TableState }[] = [
  { op: "row-above", label: "上に行を挿入", icon: BetweenHorizontalStart, can: "rowAbove" },
  { op: "row-below", label: "下に行を挿入", icon: BetweenHorizontalEnd, can: "rowBelow" },
  { op: "col-left", label: "左に列を挿入", icon: BetweenVerticalStart, can: "colInsert" },
  { op: "col-right", label: "右に列を挿入", icon: BetweenVerticalEnd, can: "colInsert" },
];

const REMOVES: { op: TableOp; label: string; icon: LucideIcon; can: keyof TableState }[] = [
  { op: "row-delete", label: "行を削除", icon: Rows3, can: "rowDelete" },
  { op: "col-delete", label: "列を削除", icon: Columns3, can: "colDelete" },
];

/// 表の行・列の追加と削除。選んでいるセル（文字を編集中のセルを含む）の位置で行う。
/// 表の外を選んでいるときは押せない。
export function TableControl({
  table,
  controller,
}: {
  table: TableState | null;
  controller: React.RefObject<EditorController | null>;
}) {
  const [open, setOpen] = React.useState(false);
  const inTable = table !== null;
  // キャンバス（iframe）でのクリックは外側クリックとして届かないので、表の外を選んだら閉じておく。
  React.useEffect(() => {
    if (!inTable) setOpen(false);
  }, [inTable]);
  const item = (it: (typeof INSERTS)[number]) => (
    <DropdownMenuItem
      key={it.op}
      disabled={!table?.[it.can]}
      onSelect={() => controller.current?.table(it.op)}
      data-testid={`slide-table-${it.op}`}
    >
      <it.icon aria-hidden />
      {it.label}
    </DropdownMenuItem>
  );
  return (
    <DropdownMenu open={open && inTable} onOpenChange={setOpen}>
      <Tooltip>
        <TooltipTrigger asChild>
          <DropdownMenuTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size="icon"
              disabled={!inTable}
              aria-label="表の行と列"
              onMouseDown={(e) => e.preventDefault()}
              className="size-8 shrink-0 text-foreground/75 hover:text-foreground"
              data-testid="slide-table"
            >
              <Table2 className="size-[17px]" aria-hidden />
            </Button>
          </DropdownMenuTrigger>
        </TooltipTrigger>
        <TooltipContent side="bottom">表の行と列</TooltipContent>
      </Tooltip>
      <DropdownMenuContent align="start" className="w-48" onCloseAutoFocus={keepCanvasFocus}>
        {INSERTS.map(item)}
        <DropdownMenuSeparator />
        {REMOVES.map(item)}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
