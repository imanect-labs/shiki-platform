"use client";

/// ドライブのファイルを組織のテンプレートにするダイアログ（#1482）。
///
/// 出すのはその時点の写しで、後で元のファイルを直してもテンプレートは変わらない（直したら出し直す）。
/// 出したテンプレートは組織の全員がストアで見られ、そこから自分のドライブに作れる。

import * as React from "react";
import Link from "next/link";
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
import { Textarea } from "@/components/ui/textarea";
import { toast } from "@/components/ui/use-toast";
import type { NodeResponse } from "@/lib/storage";
import {
  ORG_TEMPLATE_DESCRIPTION_MAX,
  ORG_TEMPLATE_TITLE_MAX,
  publishOrgTemplate,
} from "@/lib/store-api";

/// 拡張子を除いた名前（題の初期値）。
export function titleFromFileName(name: string): string {
  const dot = name.lastIndexOf(".");
  return (dot > 0 ? name.slice(0, dot) : name).trim();
}

export function PublishTemplateDialog({
  open,
  onOpenChange,
  node,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  node: NodeResponse | null;
}) {
  const [title, setTitle] = React.useState("");
  const [description, setDescription] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (open && node) {
      setTitle(titleFromFileName(node.name));
      setDescription("");
      setError(null);
      setBusy(false);
    }
  }, [open, node]);

  const titleLen = [...title.trim()].length;
  const descLen = [...description.trim()].length;
  const invalid =
    titleLen === 0
      ? "題を入力してください"
      : titleLen > ORG_TEMPLATE_TITLE_MAX
        ? `題は ${ORG_TEMPLATE_TITLE_MAX} 文字以内にしてください`
        : descLen > ORG_TEMPLATE_DESCRIPTION_MAX
          ? `説明は ${ORG_TEMPLATE_DESCRIPTION_MAX} 文字以内にしてください`
          : null;

  const submit = async () => {
    if (!node || invalid) return;
    setBusy(true);
    setError(null);
    try {
      const t = await publishOrgTemplate({ fileId: node.id, title: title.trim(), description: description.trim() });
      onOpenChange(false);
      toast({
        title: `「${t.title}」をテンプレートにしました`,
        description: (
          <>
            組織のメンバーがストアから使えます。{" "}
            <Link href={`/store/org-templates/${t.id}`} className="font-medium underline underline-offset-4">
              ストアで見る
            </Link>
          </>
        ),
      });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  // 入力の手前の理由（空の題）は、打ち始める前から赤くしない。長すぎるときだけその場で出す。
  const shownInvalid = invalid && titleLen > 0 ? invalid : null;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-md" data-testid="publish-template-dialog">
        <DialogHeader>
          <DialogTitle>テンプレートにする</DialogTitle>
          <DialogDescription>
            {node ? `「${node.name}」の今の内容を、組織のメンバーがストアから使えるようにします。` : null}
            元のファイルを後で直しても、テンプレートは変わりません。
          </DialogDescription>
        </DialogHeader>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
          className="flex flex-col gap-4"
        >
          <label className="flex flex-col gap-1.5 text-sm">
            <span className="font-medium">題</span>
            <Input
              autoFocus
              value={title}
              onChange={(e) => {
                setTitle(e.target.value);
                if (error) setError(null);
              }}
              aria-invalid={shownInvalid && titleLen > ORG_TEMPLATE_TITLE_MAX ? true : undefined}
            />
          </label>
          <label className="flex flex-col gap-1.5 text-sm">
            <span className="font-medium">
              説明<span className="ml-1.5 font-normal text-muted-foreground">任意</span>
            </span>
            <Textarea
              value={description}
              onChange={(e) => {
                setDescription(e.target.value);
                if (error) setError(null);
              }}
              rows={3}
              placeholder="どんなときに使うか"
              aria-invalid={descLen > ORG_TEMPLATE_DESCRIPTION_MAX ? true : undefined}
            />
          </label>
          {shownInvalid || error ? (
            <p role="alert" className="text-sm text-destructive">
              {shownInvalid ?? error}
            </p>
          ) : null}
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={() => onOpenChange(false)} disabled={busy}>
              キャンセル
            </Button>
            <Button type="submit" disabled={busy || Boolean(invalid)} data-testid="publish-template-submit">
              {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
              テンプレートにする
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
