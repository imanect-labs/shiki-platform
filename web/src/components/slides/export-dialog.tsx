"use client";

/// pptx エクスポートのダイアログ（Task 11.4・PIT-42 の変換レポート可視化）。
///
/// 実行 → 変換レポート（何要素をネイティブ変換・何要素を画像化したか）を表示し、
/// ダウンロード or ドライブ保存（既存アップロード API → Collabora で再編集可能）を選ぶ。

import { CircleCheck, Download, FileUp, Loader2, TriangleAlert } from "lucide-react";
import * as React from "react";
import type * as Y from "yjs";

import type { ExportReport } from "@/components/slides/editor-bridge";
import {
  downloadBlob,
  exportDeckToPptx,
  readSlidesForExport,
} from "@/components/slides/slide-export";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { toast } from "@/components/ui/use-toast";
import { deckChrome } from "@/lib/slides/design";
import { uploadNewFile } from "@/lib/storage";

type Phase =
  | { kind: "running" }
  | { kind: "done"; blob: Blob; report: ExportReport }
  | { kind: "error"; message: string };

export function ExportDialog({
  doc,
  name,
  themeId,
  open,
  onClose,
}: {
  doc: Y.Doc;
  /// デッキのテーマ（pptx の配色・書体）。
  themeId: string;
  /// ファイル名（拡張子なし・pptx 名の既定に使う）。
  name: string;
  open: boolean;
  onClose: () => void;
}) {
  const [phase, setPhase] = React.useState<Phase>({ kind: "running" });
  const [saving, setSaving] = React.useState(false);

  React.useEffect(() => {
    if (!open) return;
    let cancelled = false;
    setPhase({ kind: "running" });
    const slides = readSlidesForExport(doc);
    const meta = doc.getMap("meta");
    const chrome = deckChrome({ footer: meta.get("footer"), page_numbers: meta.get("page_numbers") });
    exportDeckToPptx(slides, name, themeId, { footer: chrome.footer ?? null, pageNumbers: chrome.pageNumbers })
      .then(({ blob, report }) => {
        if (!cancelled) setPhase({ kind: "done", blob, report });
      })
      .catch((e: unknown) => {
        if (!cancelled)
          setPhase({ kind: "error", message: e instanceof Error ? e.message : String(e) });
      });
    return () => {
      cancelled = true;
    };
  }, [open, doc, name, themeId]);

  const fileName = `${name}.pptx`;

  const saveToDrive = async (blob: Blob) => {
    setSaving(true);
    try {
      const file = new File([blob], fileName, {
        type: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
      });
      // 同じ名前があれば連番名で保存する（書き出し直すたびに失敗していた・#880）。
      const node = await uploadNewFile({ file });
      toast({ title: "ドライブに保存しました", description: node.name });
      onClose();
    } catch (e) {
      toast({
        variant: "destructive",
        title: "ドライブ保存に失敗しました",
        description: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setSaving(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={(v) => !v && onClose()}>
      <DialogContent className="sm:max-w-md" data-testid="slide-export-dialog">
        <DialogHeader>
          <DialogTitle>PowerPoint へエクスポート</DialogTitle>
          <DialogDescription className="sr-only">
            テキスト・表・図形は編集可能なネイティブ要素として変換されます。
          </DialogDescription>
        </DialogHeader>

        {phase.kind === "running" ? (
          <div className="flex items-center gap-2 py-6 text-sm text-muted-foreground">
            <Loader2 className="size-4 animate-spin" aria-hidden />
            変換しています…（スライドの計測と組み立て）
          </div>
        ) : null}

        {phase.kind === "error" ? (
          <p className="py-4 text-sm text-destructive">{phase.message}</p>
        ) : null}

        {phase.kind === "done" ? (
          <div className="space-y-3 py-1 text-sm" data-testid="slide-export-report">
            <div className="grid grid-cols-5 overflow-hidden rounded-lg border bg-muted/40 text-center">
              {(
                [
                  ["スライド", phase.report.slides],
                  ["テキスト", phase.report.texts],
                  ["表", phase.report.tables],
                  ["図形", phase.report.shapes],
                  ["画像", phase.report.images],
                ] as const
              ).map(([label, n]) => (
                <div key={label} className="border-l px-1 py-2.5 first:border-l-0">
                  <div className="text-lg font-semibold tabular-nums leading-tight">{n}</div>
                  <div className="text-[11px] text-muted-foreground">{label}</div>
                </div>
              ))}
            </div>
            {phase.report.rasterized > 0 ? (
              <p className="flex items-start gap-2 text-amber-700 dark:text-amber-400">
                <TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden />
                {phase.report.rasterized}{" "}
                個の要素はネイティブ変換できず画像として埋め込みました（パワポでの再編集不可）。
              </p>
            ) : (
              <p className="flex items-center gap-2 text-muted-foreground">
                <CircleCheck className="size-4 shrink-0 text-emerald-600" aria-hidden />
                すべての要素が編集可能な形式で変換されました。
              </p>
            )}
          </div>
        ) : null}

        <DialogFooter className="gap-2 sm:gap-2">
          {phase.kind === "done" ? (
            <>
              <Button
                type="button"
                variant="outline"
                disabled={saving}
                onClick={() => void saveToDrive(phase.blob)}
                data-testid="slide-export-save-drive"
              >
                {saving ? (
                  <Loader2 className="mr-1.5 size-4 animate-spin" aria-hidden />
                ) : (
                  <FileUp className="mr-1.5 size-4" aria-hidden />
                )}
                ドライブに保存
              </Button>
              <Button
                type="button"
                onClick={() => downloadBlob(phase.blob, fileName)}
                data-testid="slide-export-download"
              >
                <Download className="mr-1.5 size-4" aria-hidden />
                ダウンロード
              </Button>
            </>
          ) : (
            <Button type="button" variant="outline" onClick={onClose}>
              閉じる
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
