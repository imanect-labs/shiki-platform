"use client";

/// pptx エクスポートのダイアログ（Task 11.4・PIT-42 の変換レポート可視化）。
///
/// 実行 → 変換レポート（何要素をネイティブ変換・何要素を画像化したか）を表示し、
/// ダウンロード・ドライブ保存・「保存して Office で開く」（保存 → /office/{id} の Collabora で仕上げる）を選ぶ。
/// ドライブへはスライドと同じフォルダに置く（分からなければドライブの最上位）。

import { CircleCheck, Download, FileUp, Loader2, SquarePen, TriangleAlert } from "lucide-react";
import { useRouter } from "next/navigation";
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
import { StorageApiError, uploadNewFile } from "@/lib/storage";
import { storageScopeGeneration } from "@/lib/user-storage";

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
  prepare,
  folder,
}: {
  doc: Y.Doc;
  /// デッキのテーマ（pptx の配色・書体）。
  themeId: string;
  /// ファイル名（拡張子なし・pptx 名の既定に使う）。
  name: string;
  open: boolean;
  onClose: () => void;
  /// 読み出す前に済ませること（エディタで書きかけの文字を確定させる）。
  prepare?: () => Promise<void>;
  /// ドライブに置くフォルダ（スライドと同じフォルダ）。分からなければドライブの最上位に置く。
  folder?: () => Promise<string | undefined>;
}) {
  const router = useRouter();
  const [phase, setPhase] = React.useState<Phase>({ kind: "running" });
  /// 保存中の操作（どちらのボタンにスピナーを出すか）。保存中は両方とも押せない。
  const [saving, setSaving] = React.useState<"save" | "open" | null>(null);

  React.useEffect(() => {
    if (!open) return;
    let cancelled = false;
    setPhase({ kind: "running" });
    (prepare?.() ?? Promise.resolve())
      .then(() => {
        const slides = readSlidesForExport(doc);
        const meta = doc.getMap("meta");
        const chrome = deckChrome({ footer: meta.get("footer"), page_numbers: meta.get("page_numbers") });
        return exportDeckToPptx(slides, name, themeId, {
          footer: chrome.footer ?? null,
          pageNumbers: chrome.pageNumbers,
        });
      })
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
  }, [open, doc, name, themeId, prepare]);

  const fileName = `${name}.pptx`;

  /// ドライブに保存する。`open` なら保存した pptx を Office（Collabora）で開く。
  const saveToDrive = async (blob: Blob, open: boolean) => {
    // 押した時点のユーザー世代を最後まで持ち回る。置き場所を調べているあいだに別タブでログアウト・
    // 別の人がログインしても、その人のドライブへ上げない（画像の挿入と同じ扱い）。
    const scope = storageScopeGeneration();
    setSaving(open ? "open" : "save");
    let leaving = false;
    try {
      const file = new File([blob], fileName, {
        type: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
      });
      // 置き場所が分からない（読めない・消えた）ときは最上位に置く（保存そのものは止めない）。
      const parentId = folder ? await folder().catch(() => undefined) : undefined;
      // 同じ名前があれば連番名で保存する（書き出し直すたびに失敗していた・#880）。
      let node;
      try {
        node = await uploadNewFile({ file, parentId, expectedScopeGeneration: scope });
      } catch (e) {
        // スライドのフォルダへ置けない（閲覧だけの共有・ゴミ箱に入ったフォルダ）ときだけ最上位へ置き直す。
        // ログインし直しでの中断などは置き直さない（別の人のドライブへ上げてしまう）。
        const denied = e instanceof StorageApiError && (e.status === 403 || e.status === 404);
        if (parentId === undefined || !denied) throw e;
        node = await uploadNewFile({ file, expectedScopeGeneration: scope });
      }
      toast({ title: "ドライブに保存しました", description: node.name });
      if (open) {
        // 開けない構成（Office 未配備）は /office 側が理由とダウンロードを案内する。移り終わるまで
        // ボタンは押せないままにする（もう一度押すと連番名でもう一つ保存される）。
        leaving = true;
        router.push(`/office/${node.id}`);
        return;
      }
      onClose();
    } catch (e) {
      toast({
        variant: "destructive",
        title: "ドライブ保存に失敗しました",
        description: e instanceof Error ? e.message : String(e),
      });
    } finally {
      if (!leaving) setSaving(null);
    }
  };

  // 保存中は閉じさせない（閉じても保存は続き、終わった時点で /office へ移ってしまう）。
  return (
    <Dialog open={open} onOpenChange={(v) => !v && saving === null && onClose()}>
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
          // 変換レポートは「画像になった要素があるか」だけを伝える（PIT-42）。要素の内訳は利用者の
          // 判断に効かないので出さない。
          <div className="py-1 text-sm" data-testid="slide-export-report">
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

        {phase.kind === "done" ? (
          // 主の操作（保存して Office で開く）を 1 行目に全幅で置き、脇の操作を 2 行目に並べる
          // （3 つを横に並べるとダイアログの幅に収まらない）。
          <DialogFooter className="grid grid-cols-2">
            {/* 変換が終わったら主の操作へフォーカスを置く（変換中の「閉じる」が消えて、フォーカスが脇の
                ボタンへ落ちないように）。主の操作は、保存して PowerPoint の形のまま仕上げに進むこと。 */}
            <Button
              type="button"
              autoFocus
              className="col-span-2"
              disabled={saving !== null}
              onClick={() => void saveToDrive(phase.blob, true)}
              data-testid="slide-export-open-office"
            >
              {saving === "open" ? (
                <Loader2 className="mr-1.5 size-4 animate-spin" aria-hidden />
              ) : (
                <SquarePen className="mr-1.5 size-4" aria-hidden />
              )}
              保存して Office で開く
            </Button>
            <Button
              type="button"
              variant="outline"
              disabled={saving !== null}
              onClick={() => downloadBlob(phase.blob, fileName)}
              data-testid="slide-export-download"
            >
              <Download className="mr-1.5 size-4" aria-hidden />
              ダウンロード
            </Button>
            <Button
              type="button"
              variant="outline"
              disabled={saving !== null}
              onClick={() => void saveToDrive(phase.blob, false)}
              data-testid="slide-export-save-drive"
            >
              {saving === "save" ? (
                <Loader2 className="mr-1.5 size-4 animate-spin" aria-hidden />
              ) : (
                <FileUp className="mr-1.5 size-4" aria-hidden />
              )}
              ドライブに保存
            </Button>
          </DialogFooter>
        ) : (
          <DialogFooter className="gap-2 sm:gap-2">
            <Button type="button" variant="outline" onClick={onClose}>
              閉じる
            </Button>
          </DialogFooter>
        )}
      </DialogContent>
    </Dialog>
  );
}
