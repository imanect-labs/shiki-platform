"use client";

/// ブロック追加の下からのシート（スマホ）。中身はキャンバスの＋と同じ AddNodeMenu。

import * as React from "react";

import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { AddNodeMenu } from "./add-node-menu";

export function AddNodeSheet({
  open,
  onOpenChange,
  contextLabel,
  onPick,
  refused,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  contextLabel: string;
  onPick: (nodeType: string) => void;
  /// ここには置けないブロックの種類と理由（繰り返しの中など）。
  refused?: Readonly<Record<string, string>>;
}) {
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent
        side="bottom"
        className="h-[80dvh]"
        // 開いた瞬間に検索欄へフォーカスしてキーボードを出さない（一覧から選ぶのが主）。
        onOpenAutoFocus={(e) => e.preventDefault()}
      >
        <SheetHeader className="pr-14">
          <SheetTitle>ブロックを追加</SheetTitle>
          <SheetDescription>{contextLabel}</SheetDescription>
        </SheetHeader>
        <div className="flex min-h-0 flex-1 flex-col px-4 pb-3 pt-3">
          <AddNodeMenu
            // 縦の flex の子は既定で中身より縮まないので min-h-0 が要る（無いと外枠が中身の高さまで伸びて
            // シートに切られ、内側の一覧がスクロール要素にならない）。
            className="max-h-none min-h-0 w-full flex-1"
            refused={refused}
            onPick={(nodeType) => {
              onOpenChange(false);
              onPick(nodeType);
            }}
          />
        </div>
      </SheetContent>
    </Sheet>
  );
}
