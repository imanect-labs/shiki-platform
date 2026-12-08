"use client";

/// テンプレートの詳細（#1482）。全ページと配色を確かめて、そのまま作るか、AI と下書きする。
///
/// - スライド: 大きな 1 枚と、全ページの縮小の列（押すと大きな 1 枚が替わる・左右の矢印キーでも送れる）。配色を
///   選ぶとサーバが当て直した中身を読み直す（作るのも、その配色のまま）。
/// - ノート: 本文を Markdown のまま描く。テーブル: 列と見本の行。
/// - 「作成」= 既存の作成の口（スライド・ノート・テーブル）で自分のドライブ／データに作って開く。
/// - 「AI と下書き」= ホームの作成モードでこのテンプレートを選んだ状態にする（中身は AI が書く）。

import * as React from "react";
import Link from "next/link";
import { useParams, useRouter } from "next/navigation";
import { ChevronLeft, Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Markdown } from "@/components/prompt-kit/markdown";
import { SlideFrame } from "@/components/slides/slide-frame";
import { TableThumb } from "@/components/store/template-thumb";
import { FORMAT_LABEL } from "@/components/store/store-templates";
import { DetailLoading, DetailMissing, SURFACE, SURFACE_ROW, publisherLabel } from "@/components/store/store-shared";
import { toast } from "@/components/ui/use-toast";
import { cn } from "@/lib/utils";
import { getStoreTemplate, type TemplateDetail } from "@/lib/store-api";
import { createFromTemplateDetail } from "@/lib/store-create";
import type { SlideData } from "@/lib/slides-api";

export default function TemplateDetailPage() {
  const params = useParams<{ id: string }>();
  const router = useRouter();
  const id = decodeURIComponent(params.id);
  const [theme, setTheme] = React.useState<string | null>(null);
  const [detail, setDetail] = React.useState<TemplateDetail | null | "error">(null);
  const [page, setPage] = React.useState(0);
  const [creating, setCreating] = React.useState(false);

  React.useEffect(() => {
    let alive = true;
    getStoreTemplate(id, theme)
      .then((d) => alive && setDetail(d))
      .catch(() => alive && setDetail("error"));
    return () => {
      alive = false;
    };
  }, [id, theme]);

  if (detail === "error") return <DetailMissing what="テンプレート" backHref="/store?kind=templates" />;
  if (detail === null) return <DetailLoading />;

  const slides: SlideData[] = detail.body.kind === "slide" ? detail.body.slides.map((s) => ({ ...s, hidden: false }) as SlideData) : [];
  const current = slides[Math.min(page, Math.max(0, slides.length - 1))];
  const activeTheme = detail.theme ?? detail.themes[0]?.id ?? null;

  const create = async () => {
    setCreating(true);
    try {
      const created = await createFromTemplateDetail(detail);
      toast({ title: `「${created.name}」を作成しました` });
      router.push(created.href);
    } catch (e) {
      toast({
        variant: "destructive",
        title: "作成できませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
      setCreating(false);
    }
  };

  const draftHref = `/?template=${encodeURIComponent(detail.id)}${activeTheme ? `&theme=${encodeURIComponent(activeTheme)}` : ""}`;
  const facts = [
    FORMAT_LABEL[detail.format],
    detail.format === "slide" ? `${detail.page_count} 枚` : null,
    publisherLabel(detail.publisher),
    detail.category,
  ]
    .filter(Boolean)
    .join(" · ");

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
          {detail.body.kind === "slide" && current ? (
            <div
              onKeyDown={(e) => {
                if (e.key === "ArrowRight") setPage((p) => Math.min(slides.length - 1, p + 1));
                if (e.key === "ArrowLeft") setPage((p) => Math.max(0, p - 1));
              }}
            >
              <div className="overflow-hidden rounded-md border">
                <SlideFrame slide={current} title={`${detail.title} の ${page + 1} 枚目`} className="rounded-none" />
              </div>
              {current.notes ? (
                <p className="mt-2 text-[13px] text-muted-foreground">ノート: {current.notes}</p>
              ) : null}
              <ol className="mt-5 grid grid-cols-3 gap-3 sm:grid-cols-6" aria-label="ページ">
                {slides.map((s, i) => (
                  <li key={s.id}>
                    <button
                      type="button"
                      onClick={() => setPage(i)}
                      aria-label={`${i + 1} 枚目を表示`}
                      aria-current={i === page ? "true" : undefined}
                      className="group block w-full text-left outline-none"
                    >
                      <span
                        className={cn(
                          "block overflow-hidden rounded border transition-colors group-focus-visible:ring-2 group-focus-visible:ring-ring",
                          i === page ? "border-foreground" : "group-hover:border-foreground/30",
                        )}
                      >
                        <SlideFrame slide={s} title={`${i + 1} 枚目`} className="rounded-none" />
                      </span>
                      <span
                        className={cn(
                          "mt-1 block text-center text-[11.5px] tabular-nums",
                          i === page ? "text-foreground" : "text-muted-foreground",
                        )}
                      >
                        {i + 1}
                      </span>
                    </button>
                  </li>
                ))}
              </ol>
            </div>
          ) : detail.body.kind === "note" ? (
            <div className="rounded-md border bg-white px-6 py-6 text-zinc-800 md:px-10 md:py-8 dark:bg-card dark:text-foreground">
              <Markdown>{detail.body.markdown}</Markdown>
            </div>
          ) : detail.preview.kind === "table" ? (
            <div>
              <TableThumb columns={detail.preview.columns} rows={detail.preview.rows} large />
              <p className="mt-2 text-[13px] text-muted-foreground">
                見本の行です。作成されるのは列と選択肢だけの空のテーブルです。
              </p>
            </div>
          ) : null}
        </div>

        <aside className="flex flex-col gap-6 lg:sticky lg:top-6 lg:self-start">
          <div>
            <h1 className="text-[26px] font-bold leading-tight tracking-tight md:text-xl md:font-semibold">
              {detail.title}
            </h1>
            <p className="mt-1 text-[13px] text-muted-foreground">{facts}</p>
            <p className="mt-3 text-sm leading-relaxed">{detail.description}</p>
          </div>

          {detail.themes.length > 0 ? (
            <div>
              <h2 className="mb-2 text-[13px] font-semibold text-muted-foreground">配色</h2>
              <div role="radiogroup" aria-label="配色" className="flex flex-wrap gap-1.5">
                {detail.themes.map((t) => {
                  const selected = t.id === activeTheme;
                  return (
                    <button
                      key={t.id}
                      type="button"
                      role="radio"
                      aria-checked={selected}
                      onClick={() => setTheme(t.id)}
                      data-testid={`store-theme-${t.id}`}
                      className={cn(
                        "flex h-8 items-center gap-2 rounded-md border px-2.5 text-[13px] outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring",
                        selected ? "border-foreground" : "hover:border-foreground/30",
                      )}
                    >
                      <span
                        className="size-3.5 rounded-sm ring-1 ring-black/10"
                        style={{ background: `linear-gradient(135deg, ${t.primary} 0 50%, ${t.accent} 50% 100%)` }}
                        aria-hidden
                      />
                      {t.name}
                    </button>
                  );
                })}
              </div>
            </div>
          ) : null}

          <div className="flex flex-col gap-2">
            <Button onClick={() => void create()} disabled={creating} data-testid="store-template-create">
              {creating ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
              作成
            </Button>
            {detail.format !== "table" ? (
              <Button variant="outline" asChild>
                <Link href={draftHref}>AI と下書き</Link>
              </Button>
            ) : null}
          </div>

          <dl className={cn(SURFACE, "text-[13px]")}>
            <div className={cn(SURFACE_ROW, "flex justify-between gap-4 px-4 py-2.5")}>
              <dt className="text-muted-foreground">作成先</dt>
              <dd>{detail.format === "table" ? "データ" : "マイドライブ"}</dd>
            </div>
            <div className={cn(SURFACE_ROW, "flex justify-between gap-4 px-4 py-2.5")}>
              <dt className="text-muted-foreground">ファイル名</dt>
              <dd className="truncate">{detail.file_name}</dd>
            </div>
          </dl>
        </aside>
      </div>
    </div>
  );
}
