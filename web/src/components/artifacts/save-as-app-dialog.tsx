"use client";

/// 回答の本文の ```ui app を「アプリとして保存」するダイアログ（#604）。
///
/// サーバーが保存済みの回答から図を読み、ボタンの実行先（回答の確定時に解決したワークフロー）ごと
/// ミニアプリにする（`POST /threads/{id}/messages/{id}/save-as-app`）。ピンは保存する人の権限で
/// 検証し直される。

import * as React from "react";
import { useRouter } from "next/navigation";
import { Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { useMediaQuery } from "@/hooks/use-media-query";
import { toast } from "@/components/ui/use-toast";
import { saveYuiBlockAsApp } from "@/lib/artifact-api";
import type { components } from "@/generated/api";

type GuiValidationError = components["schemas"]["GuiValidationError"];

/// 保存する図（回答のメッセージと図のブロックの識別子・見出し）。
export type SaveAsAppTarget = { threadId: string; messageId: string; block: string; title: string };

export function SaveAsAppDialog({
  open,
  onOpenChange,
  target,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /// 保存する図。
  target: SaveAsAppTarget | null;
}) {
  const router = useRouter();
  const [name, setName] = React.useState("");
  // タッチで開いた瞬間にキーボードを出さない（マウス操作のときだけ自動フォーカス）。
  const finePointer = useMediaQuery("(pointer: fine)");
  const [description, setDescription] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (open) {
      setName("");
      setDescription(target?.title ?? "");
      setError(null);
    }
  }, [open, target?.title]);

  const save = async (e: React.FormEvent) => {
    e.preventDefault();
    if (busy || !target) return;
    setBusy(true);
    setError(null);
    try {
      const app = await saveYuiBlockAsApp(
        target.threadId,
        target.messageId,
        target.block,
        name.trim(),
        description.trim() || undefined,
      );
      toast({ title: "アプリとして保存しました" });
      onOpenChange(false);
      // 保存したらエディターで開く（画面とボタンの実行先をそのまま直せる・ノートと同じ）。
      router.push(`/apps/${app.id}?edit=1`);
    } catch (err) {
      setError(saveFailureText(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-md">
        <DialogHeader>
          <DialogTitle>アプリとして保存</DialogTitle>
          <DialogDescription>
            この図をボタンの実行先ごと、再利用・共有できるアプリにします。あとで「アプリ」から開けます。
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={save} className="space-y-4">
          <div className="space-y-1.5">
            <label htmlFor="app-save-name" className="block text-xs font-medium text-foreground/70">
              名前<span className="ml-0.5 text-destructive">*</span>
            </label>
            <Input
              id="app-save-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="expense-app"
              required
              autoFocus={finePointer}
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
            />
          </div>
          <div className="space-y-1.5">
            <label htmlFor="app-save-desc" className="block text-xs font-medium text-foreground/70">
              画面の見出し
            </label>
            <Input
              id="app-save-desc"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder="経費の申請"
            />
          </div>
          {error ? (
            <p className="whitespace-pre-line rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-sm text-destructive" role="alert">
              {error}
            </p>
          ) : null}
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={() => onOpenChange(false)} disabled={busy}>
              キャンセル
            </Button>
            <Button type="submit" disabled={busy || !name.trim()}>
              {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
              保存
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

/// 実行先のワークフローを束ねられなかった誤りの code（ボタンの実行先が解決できていない）。
const WORKFLOW_NOT_BUNDLED = "miniapp.workflow_not_bundled";

/// 保存に失敗した理由を、利用者の言葉で 1 件 1 行にする（文言の無い誤りも「保存に失敗しました」と言う）。
///
/// 実行先のワークフローが見つからない誤り（`miniapp.workflow_not_bundled`）は、作る人向けの「束ねたワークフロー」の
/// 言い方をやめ、どのボタンのどのワークフローかと、どうすればよいかを言う（shiki-test#110）。
export function saveFailureText(err: unknown): string {
  const errors = (err as { errors?: GuiValidationError[] } | null)?.errors ?? [];
  if (errors.length > 0) {
    const lines = errors.map((e) =>
      e.code === WORKFLOW_NOT_BUNDLED ? workflowNotFoundText(e.message) : e.message,
    );
    return [...new Set(lines)].join("\n");
  }
  // 1 件だけの誤り（{code, message}）も同じ言い方にする。
  const code = (err as { code?: unknown } | null)?.code;
  if (err instanceof Error && err.message) {
    return code === WORKFLOW_NOT_BUNDLED ? workflowNotFoundText(err.message) : err.message;
  }
  return "保存に失敗しました。時間をおいてもう一度お試しください。";
}

function workflowNotFoundText(message: string): string {
  // 文言は「ボタン「…」の実行先「…」が、束ねたワークフローにありません」（crates/gui/src/miniapp.rs）。
  const m = /^ボタン「(.+?)」の実行先「(.+)」が、/.exec(message);
  const what = m ? `ボタン「${m[1]}」で動かすワークフロー「${m[2]}」` : "ボタンで動かすワークフロー";
  return `${what}が見つからないか、使う権限がないため、アプリとして保存できません。ワークフローの名前を確かめて、図を作り直してください。`;
}
