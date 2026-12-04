"use client";

/// 会話の図で実行先を解決できなかったワークフローのボタンに、実行先を選んで結び付けるダイアログ（shiki-test#110）。
///
/// 一覧は自分が使えるワークフロー（自分のもの＋共有されたもの・更新の新しい順）。選んだワークフローはサーバーが選んだ人の
/// 権限で読み直し、最新の版に固定する（`POST /threads/{id}/messages/{id}/ui-bindings`）。結び付けられるのは会話の
/// 編集者だけ。

import * as React from "react";
import { Loader2 } from "lucide-react";

import { ListLoadFailed, ListMore } from "@/components/artifacts/shared-more";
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
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { useOwnedSharedList } from "@/hooks/use-owned-shared-list";
import type { PageRequest } from "@/lib/owned-shared-list";
import { listWorkflows, type WorkflowSummary } from "@/lib/workflow-api";

/// 選ぶボタン（図のボタンの文言と、図に書かれていた実行先の名前）。
export type WorkflowPickTarget = {
  actionId: string;
  label: string;
  name: string;
};

const pages = (req: PageRequest) => listWorkflows({ ...req, limit: 100 });

/// 一覧の 1 行の名前（表示名。同じ表示名が 2 つあるときだけ内部の名前を添えて見分ける）。
function optionLabel(w: WorkflowSummary, items: WorkflowSummary[]): string {
  const shown = w.displayName?.trim() || w.name;
  const twins = items.filter(
    (x) => (x.displayName?.trim() || x.name) === shown,
  ).length;
  return twins > 1 ? `${shown}（${w.name}）` : shown;
}

export function WorkflowPickDialog({
  target,
  onOpenChange,
  onPick,
}: {
  /// 選ぶボタン（null なら閉じている）。
  target: WorkflowPickTarget | null;
  onOpenChange: (open: boolean) => void;
  /// 選んだワークフローを結び付ける（失敗は理由の文で投げる）。
  onPick: (actionId: string, workflowId: string) => Promise<void>;
}) {
  const open = target != null;
  const list = useOwnedSharedList(pages, { enabled: open });
  const [picked, setPicked] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (open) {
      setPicked("");
      setError(null);
    }
  }, [open, target?.actionId]);

  const items = list.items ?? [];
  const loading = list.items === null && !list.error;

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!target || !picked || busy) return;
    setBusy(true);
    setError(null);
    try {
      await onPick(target.actionId, picked);
      onOpenChange(false);
    } catch (err) {
      setError(
        err instanceof Error && err.message
          ? err.message
          : "実行先を結び付けられませんでした",
      );
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-md">
        <DialogHeader>
          <DialogTitle>実行先のワークフローを選ぶ</DialogTitle>
          <DialogDescription>
            {target
              ? `ボタン「${target.label}」の実行先「${target.name}」が見つかりませんでした。代わりに動かすワークフローを選んでください。選んだ後は、ボタンを押したり、アプリとして保存したりできます。`
              : null}
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={submit} className="space-y-4">
          <div className="space-y-1.5">
            <label
              htmlFor="yui-workflow-pick"
              className="block text-xs font-medium text-foreground/70"
            >
              ワークフロー
            </label>
            <Select
              value={picked}
              onValueChange={setPicked}
              disabled={loading || busy}
            >
              <SelectTrigger
                id="yui-workflow-pick"
                aria-label="ワークフロー"
                data-testid="yui-workflow-pick"
              >
                <SelectValue
                  placeholder={
                    loading ? "読み込み中…" : "ワークフローを選んでください"
                  }
                />
              </SelectTrigger>
              <SelectContent>
                {items.map((w) => (
                  <SelectItem key={w.id} value={w.id}>
                    {optionLabel(w, items)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {list.error ? (
              <ListLoadFailed
                what="ワークフローの一覧"
                compact
                onRetry={list.reload}
              />
            ) : null}
            {!loading && !list.error ? (
              // 1 ページ（100 件）より後ろのワークフローも選べるよう、続きを選択肢に足す（ワークフローの編集の
              // 「別のワークフローを実行」と同じ）。
              <ListMore noun="ワークフロー" found={items.length > 0} list={list} compact />
            ) : null}
            {!loading && !list.error && items.length === 0 && !list.hasMore ? (
              <p className="text-xs text-muted-foreground">
                使えるワークフローがありません。先にワークフローを作ってください。
              </p>
            ) : null}
          </div>
          {error ? (
            <p
              className="whitespace-pre-line rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-sm text-destructive"
              role="alert"
            >
              {error}
            </p>
          ) : null}
          <DialogFooter>
            <Button
              type="button"
              variant="ghost"
              onClick={() => onOpenChange(false)}
              disabled={busy}
            >
              キャンセル
            </Button>
            <Button type="submit" disabled={busy || !picked}>
              {busy ? (
                <Loader2 className="size-4 animate-spin" aria-hidden />
              ) : null}
              結び付ける
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
