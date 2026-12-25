"use client";

/// 👎「見つからなかった」のあとで、出てほしかった文書をドライブから選んでもらい、その場で
/// 検索のどこで落ちたかを調べて一言で返す。選べるのは本人がドライブで開ける文書だけ
/// （サーバも本人の権限で確かめ直す）。質問や本文は送らない（サーバがスレッドから読む）。

import * as React from "react";
import { Loader2, Plus, Send, X } from "lucide-react";

import {
  diagnoseExpectedDocs,
  MAX_EXPECTED_DOCS,
  DIAGNOSIS_SCOPE_NOTE,
  MISS_STAGE_MESSAGES,
  type FileDiagnosis,
} from "@/lib/insights-api";
import type { NodeResponse } from "@/lib/storage";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { NodeIcon } from "@/components/drive/primitives";
import { DrivePicker } from "./drive-picker";

type Picked = Pick<NodeResponse, "id" | "name" | "content_type">;

type Phase =
  | { kind: "select" }
  | { kind: "sending" }
  | { kind: "done"; items: FileDiagnosis[] }
  | { kind: "error"; message: string };

export function ExpectedDocsDialog({
  open,
  onOpenChange,
  threadId,
  messageId,
  onDiagnosed,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  threadId: string;
  messageId: string;
  onDiagnosed?: (items: FileDiagnosis[]) => void;
}) {
  const [picked, setPicked] = React.useState<Picked[]>([]);
  const [pickerOpen, setPickerOpenState] = React.useState(false);
  /// ピッカーは別のダイアログなので、開くとこちらには「外側へのフォーカス移動」が届く。state の
  /// 反映より先に届くので、閉じる要求を退けるかは同期で読める ref で判定する。
  const pickerActive = React.useRef(false);
  const setPickerOpen = React.useCallback((v: boolean) => {
    if (v) pickerActive.current = true;
    // 閉じた直後に届くフォーカスの戻りでもこちらを閉じない。
    else window.setTimeout(() => (pickerActive.current = false), 0);
    setPickerOpenState(v);
  }, []);
  const [phase, setPhase] = React.useState<Phase>({ kind: "select" });

  // 開くたびに選び直しから始める。
  React.useEffect(() => {
    if (open) {
      setPicked([]);
      setPhase({ kind: "select" });
    }
  }, [open]);

  const full = picked.length >= MAX_EXPECTED_DOCS;
  const sending = phase.kind === "sending";

  const add = (n: NodeResponse) =>
    setPicked((cur) =>
      cur.some((p) => p.id === n.id) || cur.length >= MAX_EXPECTED_DOCS
        ? cur
        : [...cur, { id: n.id, name: n.name, content_type: n.content_type }],
    );
  const remove = (id: string) =>
    setPicked((cur) => cur.filter((p) => p.id !== id));

  const send = async () => {
    if (picked.length === 0 || sending) return;
    setPhase({ kind: "sending" });
    try {
      const items = await diagnoseExpectedDocs(
        threadId,
        messageId,
        picked.map((p) => p.id),
      );
      setPhase({ kind: "done", items });
      onDiagnosed?.(items);
    } catch (e) {
      setPhase({
        kind: "error",
        message: e instanceof Error ? e.message : "送れませんでした",
      });
    }
  };

  const nameOf = (id: string) =>
    picked.find((p) => p.id === id)?.name ?? "文書";

  return (
    <>
      <Dialog
        open={open}
        onOpenChange={(v) => {
          if (!v && (sending || pickerActive.current)) return;
          onOpenChange(v);
        }}
      >
        <DialogContent
          className="max-w-lg"
          aria-busy={sending}
          // ドライブのピッカーは別のダイアログなので、その中の操作を「外側」とみなして閉じない。
          onInteractOutside={(e) => {
            if (pickerActive.current) e.preventDefault();
          }}
        >
          <DialogHeader>
            <DialogTitle>出てほしかった文書を教えてください</DialogTitle>
            <DialogDescription>
              選んだ文書を送ると、同じ質問で今もう一度検索し、その文書がどこまで届いたかをお知らせします。記録するのは文書と検索のどこで漏れたかだけで、
              質問や文書の本文は記録しません。
            </DialogDescription>
          </DialogHeader>

          {phase.kind === "done" ? (
            <Results items={phase.items} nameOf={nameOf} />
          ) : (
            <div className="flex flex-col gap-2">
              {picked.length > 0 ? (
                <ul
                  className="divide-y divide-border/60 rounded-lg border"
                  aria-label="選んだ文書"
                >
                  {picked.map((p) => (
                    <li
                      key={p.id}
                      className="flex items-center gap-3 px-3 py-2"
                    >
                      <NodeIcon
                        kind="file"
                        name={p.name}
                        contentType={p.content_type}
                        className="size-6 shrink-0"
                      />
                      <span className="min-w-0 flex-1 truncate text-sm">
                        {p.name}
                      </span>
                      <button
                        type="button"
                        onClick={() => remove(p.id)}
                        disabled={sending}
                        aria-label={`${p.name} を外す`}
                        className="rounded-md p-1 text-muted-foreground hover:bg-secondary hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
                      >
                        <X className="size-4" />
                      </button>
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="rounded-lg border border-dashed px-3 py-6 text-center text-sm text-muted-foreground">
                  まだ選んでいません
                </p>
              )}
              <div className="flex items-center justify-between gap-2">
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  onClick={() => setPickerOpen(true)}
                  disabled={full || sending}
                >
                  <Plus className="size-4" />
                  ドライブから選ぶ
                </Button>
                <span className="text-xs tabular-nums text-muted-foreground">
                  {picked.length} / {MAX_EXPECTED_DOCS} 件
                </span>
              </div>
              {phase.kind === "error" ? (
                <p role="alert" className="text-sm text-destructive">
                  {phase.message}
                </p>
              ) : null}
            </div>
          )}

          <DialogFooter>
            {phase.kind === "done" ? (
              <Button type="button" onClick={() => onOpenChange(false)}>
                閉じる
              </Button>
            ) : (
              <>
                <Button
                  type="button"
                  variant="ghost"
                  onClick={() => onOpenChange(false)}
                  disabled={sending}
                >
                  やめる
                </Button>
                <Button
                  type="button"
                  onClick={() => void send()}
                  disabled={picked.length === 0 || sending}
                >
                  {sending ? (
                    <Loader2 className="size-4 animate-spin" aria-hidden />
                  ) : (
                    <Send className="size-4" aria-hidden />
                  )}
                  {sending
                    ? "送信中…"
                    : phase.kind === "error"
                      ? "もう一度送る"
                      : "送信"}
                </Button>
              </>
            )}
          </DialogFooter>
        </DialogContent>
      </Dialog>
      <DrivePicker
        open={pickerOpen}
        onOpenChange={setPickerOpen}
        onSelect={add}
        title="出てほしかった文書を選ぶ"
        description="あなたが開ける文書から選べます。"
      />
    </>
  );
}

function Results({
  items,
  nameOf,
}: {
  items: FileDiagnosis[];
  nameOf: (id: string) => string;
}) {
  const shown = items.filter((d) => MISS_STAGE_MESSAGES[d.stage]);
  return (
    <div className="flex flex-col gap-2" role="status">
      {shown.length > 0 ? (
        <>
          <p className="text-xs text-muted-foreground">
            {DIAGNOSIS_SCOPE_NOTE}
          </p>
          <ul className="flex flex-col gap-2" aria-label="再検索の結果">
            {shown.map((d) => (
              <li key={d.file_id} className="rounded-lg border px-3 py-2.5">
                <p className="truncate text-sm font-medium">
                  {nameOf(d.file_id)}
                </p>
                <p className="mt-0.5 text-sm text-muted-foreground">
                  {MISS_STAGE_MESSAGES[d.stage]}
                </p>
              </li>
            ))}
          </ul>
        </>
      ) : null}
      <p className="text-sm">ありがとうございます。検索の改善に使います。</p>
    </div>
  );
}
