"use client";

import * as React from "react";
import { ChevronLeft } from "lucide-react";

import { listChildrenUpTo, type NodeResponse } from "@/lib/storage";
import { useInfiniteList, useInfiniteSentinel } from "@/hooks/use-infinite-list";
import { useRestoreFocus } from "@/hooks/use-restore-focus";
import { MoreRows, sentinelEnabled } from "@/components/drive/more-rows";
import { NodeIcon, LoadingRow } from "@/components/drive/primitives";
import { cn } from "@/lib/utils";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
} from "@/components/ui/dialog";

/// ドライブからファイルを選ぶダイアログ（既定は添付）。フォルダは辿れ、ファイルを選ぶと閉じる。
/// 一覧は next_cursor を消費する無限スクロール（100 件超のフォルダでも辿り着ける）。見えないものが多いドライブのトップ
/// では、続きを数回たどっても見つからなければ「さらに読み込む」を出す（BUG-187）。
/// `accept` を渡すと、それに合うファイルだけを並べる（フォルダは常に並べる）。
/// `renderPreview` を渡すと、ファイルを中身の見える格子（タイル）で並べる（画像を選ぶとき。名前だけでは選べない）。
///
/// 閉じたら、開いたときにフォーカスがあった要素（開いたボタンなど）へフォーカスを戻す（開くボタンは Radix の Trigger
/// ではないので、Radix に任せるとページの先頭に落ちる・`useRestoreFocus`・BUG-261）。
export function DrivePicker({
  open,
  onOpenChange,
  onSelect,
  title = "ドライブから選択",
  description = "添付するファイルを選んでください。",
  accept,
  renderPreview,
  onCloseAutoFocus,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onSelect: (node: NodeResponse) => void;
  title?: string;
  description?: string;
  accept?: (node: NodeResponse) => boolean;
  /// ファイルのタイルに出す中身（画像のサムネイルなど）。渡すと格子で並べる。
  renderPreview?: (node: NodeResponse) => React.ReactNode;
  /// 閉じたときのフォーカスの戻し方（既定は開いたときの要素へ戻す。`preventDefault` して別の要素へ移せる）。
  onCloseAutoFocus?: (event: Event) => void;
}) {
  const focus = useRestoreFocus(onCloseAutoFocus);
  const [stack, setStack] = React.useState<(string | undefined)[]>([undefined]);
  const parentId = stack[stack.length - 1];

  const fetchPage = React.useCallback(
    (cursor?: string) => {
      if (!open) return Promise.resolve({ items: [] as NodeResponse[], next_cursor: null });
      return listChildrenUpTo({ parentId, cursor, want: 50 });
    },
    [open, parentId],
  );
  const list = useInfiniteList<NodeResponse>(fetchPage, [open, parentId]);
  const sentinelRef = useInfiniteSentinel(list.loadMore, open && sentinelEnabled(list), list.items.length);
  const items = accept ? list.items.filter((n) => n.kind === "folder" || accept(n)) : list.items;

  const open_ = (n: NodeResponse) => {
    if (n.kind === "folder") setStack((s) => [...s, n.id]);
    else {
      onSelect(n);
      onOpenChange(false);
    }
  };

  // 開くたびにルートへ戻す。
  React.useEffect(() => {
    if (open) setStack([undefined]);
  }, [open]);

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className={renderPreview ? "max-w-3xl" : "max-w-2xl"} {...focus}>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>

        {stack.length > 1 ? (
          <button
            type="button"
            onClick={() => setStack((s) => s.slice(0, -1))}
            className="mb-1 flex items-center gap-1 text-sm text-muted-foreground hover:text-foreground"
          >
            <ChevronLeft className="size-4" /> 戻る
          </button>
        ) : null}

        {/* 格子は読み込みにつれて高さが変わらないよう、初めから同じ高さにしておく。 */}
        <div
          className={cn(
            "max-h-[60vh] min-h-[320px] overflow-y-auto rounded-lg border border-border",
            renderPreview && "h-[60vh]",
          )}
          data-picker-scroll
        >
          {list.loading ? (
            <LoadingRow />
          ) : list.error ? (
            <div className="px-3 py-10 text-center text-sm">
              <p className="text-destructive">読み込みに失敗しました。</p>
              <button
                type="button"
                onClick={list.reload}
                className="mt-2 text-muted-foreground underline underline-offset-2 hover:text-foreground"
              >
                再試行
              </button>
            </div>
          ) : items.length === 0 && !list.hasMore ? (
            <p className="px-3 py-10 text-center text-sm text-muted-foreground">
              ここにはファイルがありません。
            </p>
          ) : renderPreview ? (
            <ul className="grid grid-cols-2 gap-x-3 gap-y-4 p-3 sm:grid-cols-4" data-testid="picker-grid">
              {items.map((n) => (
                <li key={n.id} className="min-w-0">
                  <button
                    type="button"
                    onClick={() => open_(n)}
                    className="group flex w-full flex-col gap-1.5 rounded-lg p-1 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <span className="relative flex aspect-[4/3] w-full items-center justify-center overflow-hidden rounded-md border border-border/70 bg-muted/60 transition-colors group-hover:border-foreground/30">
                      {n.kind === "folder" ? (
                        <NodeIcon kind={n.kind} name={n.name} className="size-10" />
                      ) : (
                        renderPreview(n)
                      )}
                    </span>
                    <span className="truncate px-0.5 text-[13px]" title={n.name}>
                      {n.name}
                    </span>
                  </button>
                </li>
              ))}
              {list.hasMore ? (
                <li className="col-span-full">
                  <MoreRows list={list} sentinelRef={sentinelRef} testId="picker-more" />
                </li>
              ) : null}
            </ul>
          ) : (
            <ul className="divide-y divide-border/60">
              {items.map((n) => {
                return (
                  <li key={n.id}>
                    <button
                      type="button"
                      onClick={() => open_(n)}
                      className="flex w-full items-center gap-3.5 px-4 py-3 text-left text-[15px] transition-colors hover:bg-secondary"
                    >
                      <NodeIcon
                        kind={n.kind}
                        name={n.name}
                        contentType={n.content_type}
                        className="size-7 shrink-0"
                      />
                      <span className="truncate">{n.name}</span>
                    </button>
                  </li>
                );
              })}
              {list.hasMore ? (
                <li>
                  <MoreRows list={list} sentinelRef={sentinelRef} testId="picker-more" />
                </li>
              ) : null}
            </ul>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
