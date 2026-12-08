"use client";

/// 社内のテンプレートの詳細（#1482）。ドライブの Word・Excel・PowerPoint のファイルから、組織のメンバーが出したもの。
///
/// - 見せるのは出した時点の本文の冒頭（社内文書の検索の索引から抜き出したもの・書式は作ったファイルで確かめる）。
/// - 「作成」= 写しを自分のマイドライブに作って、Office の編集画面で開く。
/// - 出した人と組織の管理者は取り下げられる（取り下げると一覧から消え、だれも作れなくなる。作ったファイルは残る）。

import * as React from "react";
import Link from "next/link";
import { useParams, useRouter } from "next/navigation";
import { ChevronLeft, Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Markdown } from "@/components/prompt-kit/markdown";
import { ConfirmDialog } from "@/components/drive/dialogs";
import { userLabel, useRefNames } from "@/components/approvals/approval-values";
import { OrgTemplateThumb } from "@/components/store/store-templates";
import { DetailLoading, DetailMissing, SURFACE, SURFACE_ROW } from "@/components/store/store-shared";
import { cn } from "@/lib/utils";
import { toast } from "@/components/ui/use-toast";
import { formatBytes } from "@/lib/format";
import { resourcePath } from "@/lib/resource-link";
import {
  getOrgTemplate,
  ORG_TEMPLATE_KIND_LABEL,
  createFromOrgTemplate,
  withdrawOrgTemplate,
  type OrgTemplate,
} from "@/lib/store-api";

export default function OrgTemplateDetailPage() {
  const params = useParams<{ id: string }>();
  const router = useRouter();
  const id = decodeURIComponent(params.id);
  const [detail, setDetail] = React.useState<OrgTemplate | null | "error">(null);
  const [creating, setCreating] = React.useState(false);
  const [confirming, setConfirming] = React.useState(false);

  React.useEffect(() => {
    let alive = true;
    getOrgTemplate(id)
      .then((d) => alive && setDetail(d))
      .catch(() => alive && setDetail("error"));
    return () => {
      alive = false;
    };
  }, [id]);
  useRefNames(detail && detail !== "error" ? [detail.publisher] : [], []);

  if (detail === "error") return <DetailMissing what="テンプレート" backHref="/store?kind=templates" />;
  if (detail === null) return <DetailLoading />;

  const create = async () => {
    setCreating(true);
    try {
      const made = await createFromOrgTemplate(detail.id);
      toast({ title: `「${made.name}」を作成しました`, description: "マイドライブに入れました。" });
      router.push(resourcePath({ id: made.file_id, name: made.name, kind: "file" }));
    } catch (e) {
      toast({
        variant: "destructive",
        title: "作成できませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
      setCreating(false);
    }
  };

  const facts = [
    ORG_TEMPLATE_KIND_LABEL[detail.kind],
    detail.mine ? "自分が出したもの" : `${userLabel(detail.publisher)} が出したもの`,
    new Date(detail.published_at).toLocaleDateString("ja-JP"),
  ].join(" · ");

  return (
    <div className="mx-auto w-full max-w-6xl px-4 pb-12 pt-1 md:px-8 md:py-8">
      <Link
        href="/store?kind=templates"
        className="-ml-1.5 mb-4 inline-flex items-center gap-0.5 rounded-md px-1.5 py-1 text-[13px] text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
      >
        <ChevronLeft className="size-4" aria-hidden />
        ストア
      </Link>
      <div className="grid gap-8 lg:grid-cols-[minmax(0,1fr)_300px]">
        <div className="min-w-0">
          {detail.preview_text.trim() ? (
            <>
              <div
                className="max-h-[70vh] overflow-y-auto rounded-md border bg-white px-6 py-6 text-zinc-800 md:px-10 md:py-8 dark:bg-card dark:text-foreground"
                data-testid="org-template-preview"
              >
                <Markdown>{detail.preview_text}</Markdown>
              </div>
              <p className="mt-2 text-[13px] text-muted-foreground">
                冒頭の本文だけを表示しています。書式やレイアウトは、作成したファイルで確かめてください。
              </p>
            </>
          ) : (
            <>
              <div className="overflow-hidden rounded-md border">
                <OrgTemplateThumb t={detail} large />
              </div>
              <p className="mt-2 text-[13px] text-muted-foreground">
                本文の表示はまだありません。作成したファイルで中身を確かめてください。
              </p>
            </>
          )}
        </div>

        <aside className="flex flex-col gap-6 lg:sticky lg:top-6 lg:self-start">
          <div>
            <h1 className="text-[26px] font-bold leading-tight tracking-tight md:text-xl md:font-semibold">
              {detail.title}
            </h1>
            <p className="mt-1 text-[13px] text-muted-foreground">{facts}</p>
            {detail.description ? (
              <p className="mt-3 whitespace-pre-wrap text-sm leading-relaxed">{detail.description}</p>
            ) : null}
          </div>

          <div className="flex flex-col gap-2">
            <Button onClick={() => void create()} disabled={creating} data-testid="org-template-create">
              {creating ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
              作成
            </Button>
          </div>

          <dl className={cn(SURFACE, "text-[13px]")}>
            <div className={cn(SURFACE_ROW, "flex justify-between gap-4 px-4 py-2.5")}>
              <dt className="text-muted-foreground">作成先</dt>
              <dd>マイドライブ</dd>
            </div>
            <div className={cn(SURFACE_ROW, "flex justify-between gap-4 px-4 py-2.5")}>
              <dt className="shrink-0 text-muted-foreground">ファイル名</dt>
              <dd className="truncate">{detail.file_name}</dd>
            </div>
            <div className={cn(SURFACE_ROW, "flex justify-between gap-4 px-4 py-2.5")}>
              <dt className="text-muted-foreground">大きさ</dt>
              <dd className="tabular-nums">{formatBytes(detail.size_bytes)}</dd>
            </div>
          </dl>

          {detail.can_withdraw ? (
            <div className="text-[13px]">
              <button
                type="button"
                onClick={() => setConfirming(true)}
                className="rounded-sm text-muted-foreground underline-offset-4 outline-none hover:text-destructive hover:underline focus-visible:ring-2 focus-visible:ring-ring"
                data-testid="org-template-withdraw"
              >
                テンプレートを取り下げる
              </button>
              {detail.mine ? (
                <p className="mt-1.5 text-muted-foreground">
                  中身を直したいときは、元のファイルを直してから、もう一度「テンプレートにする」を選ぶと置き換わります。
                </p>
              ) : null}
            </div>
          ) : null}
        </aside>
      </div>

      <ConfirmDialog
        open={confirming}
        onOpenChange={setConfirming}
        title="テンプレートを取り下げますか？"
        description={`「${detail.title}」はストアから消え、だれも作成できなくなります。これまでに作成されたファイルは残ります。`}
        confirmLabel="取り下げる"
        destructive
        onConfirm={async () => {
          await withdrawOrgTemplate(detail.id);
          toast({ title: `「${detail.title}」を取り下げました` });
          router.push("/store?kind=templates");
        }}
      />
    </div>
  );
}
