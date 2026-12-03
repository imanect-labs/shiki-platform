"use client";

/// テンプレートの詳細（#1482）。全ページの見た目と配色を確かめて、そのまま作るか、AI に下書きしてもらう。
///
/// - スライド: 大きな 1 枚と、全ページの縮小の列（押すと大きな 1 枚が替わる）。配色（紺・桜・新緑・白）を選ぶと
///   サーバが当て直した中身を読み直す（作るのも、その配色のまま）。
/// - ノート: 本文を Markdown のまま描く。テーブル: 列と見本の行。
/// - 「この配色で作成」= 既存の作成の口（スライド・ノート・テーブル）で自分のドライブ／データに作って開く。
/// - 「AI に下書き」= ホームの作成モードでこのテンプレートを選んだ状態にする（中身は AI が書く）。

import * as React from "react";
import Link from "next/link";
import { useParams, useRouter } from "next/navigation";
import { ArrowLeft, Check, Loader2, Sparkles, Wand2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/ui/empty-state";
import { Markdown } from "@/components/prompt-kit/markdown";
import { SlideFrame } from "@/components/slides/slide-frame";
import { TableThumb } from "@/components/store/template-thumb";
import { FORMAT_LABEL, templateMeta } from "@/components/store/store-templates";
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

  if (detail === "error") {
    return (
      <div className="mx-auto max-w-3xl px-4 py-16">
        <EmptyState
          title="テンプレートを開けませんでした"
          description="見つからないか、読み込みに失敗しました。"
          action={
            <Button variant="outline" asChild>
              <Link href="/store?kind=templates">ストアに戻る</Link>
            </Button>
          }
        />
      </div>
    );
  }
  if (detail === null) {
    return (
      <div className="flex items-center justify-center gap-2 py-24 text-sm text-muted-foreground">
        <Loader2 className="size-4 animate-spin" aria-hidden />
        読み込み中…
      </div>
    );
  }

  const slides: SlideData[] = detail.body.kind === "slide" ? (detail.body.slides as SlideData[]) : [];
  const current = slides[Math.min(page, Math.max(0, slides.length - 1))];
  const activeTheme = detail.theme ?? detail.themes[0]?.id ?? null;

  const create = async () => {
    setCreating(true);
    try {
      const created = await createFromTemplateDetail(detail);
      toast({ title: `「${created.name}」を作りました` });
      router.push(created.href);
    } catch (e) {
      toast({
        variant: "destructive",
        title: "作れませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
      setCreating(false);
    }
  };

  const draftHref = `/?template=${encodeURIComponent(detail.id)}${activeTheme ? `&theme=${encodeURIComponent(activeTheme)}` : ""}`;

  return (
    <div className="mx-auto w-full max-w-6xl px-4 pb-10 pt-1 md:px-8 md:py-8">
      <Link
        href="/store?kind=templates"
        className="mb-4 inline-flex items-center gap-1 rounded-md text-[13px] text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
      >
        <ArrowLeft className="size-4" aria-hidden />
        ストア
      </Link>
      <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_320px] lg:gap-8">
        <div className="min-w-0">
          {detail.body.kind === "slide" && current ? (
            <>
              <SlideFrame slide={current} title={`${detail.title} の ${page + 1} 枚目`} />
              {current.notes ? (
                <p className="mt-2 text-[12.5px] text-muted-foreground">
                  <span className="font-medium text-foreground/80">話す内容: </span>
                  {current.notes}
                </p>
              ) : null}
              <ol className="mt-4 grid grid-cols-3 gap-2 sm:grid-cols-6" aria-label="ページ">
                {slides.map((s, i) => (
                  <li key={s.id}>
                    <button
                      type="button"
                      onClick={() => setPage(i)}
                      aria-label={`${i + 1} 枚目を見る`}
                      aria-current={i === page ? "true" : undefined}
                      className={cn(
                        "block w-full rounded-md outline-none ring-offset-2 ring-offset-background focus-visible:ring-2 focus-visible:ring-ring",
                        i === page ? "ring-2 ring-primary" : "opacity-80 hover:opacity-100",
                      )}
                    >
                      <SlideFrame slide={s} title={`${i + 1} 枚目`} className="rounded-md" />
                    </button>
                  </li>
                ))}
              </ol>
            </>
          ) : detail.body.kind === "note" ? (
            <div className="rounded-xl border bg-white px-6 py-6 text-zinc-800 shadow-sm md:px-10 md:py-8 dark:bg-card dark:text-foreground">
              <Markdown>{detail.body.markdown}</Markdown>
            </div>
          ) : detail.preview.kind === "table" ? (
            <div className="overflow-x-auto">
              <TableThumb columns={detail.preview.columns} rows={detail.preview.rows} large />
              <p className="mt-2 text-[12.5px] text-muted-foreground">
                見本の行です。作ると、列と選択肢だけが入った空のテーブルができます。
              </p>
            </div>
          ) : null}
        </div>

        <aside className="flex flex-col gap-5">
          <div>
            <p className="text-[12px] font-medium text-muted-foreground">
              {FORMAT_LABEL[detail.format]}・{detail.category}
            </p>
            <h1 className="mt-1 text-[22px] font-bold leading-tight tracking-tight">{detail.title}</h1>
            <p className="mt-1 text-[12.5px] text-muted-foreground">
              {detail.format === "slide" ? templateMeta(detail) : detail.publisher === "imanect" ? "imanect 公式" : detail.publisher}
            </p>
            <p className="mt-3 text-[13.5px] leading-relaxed text-foreground/85">{detail.description}</p>
          </div>

          {detail.themes.length > 0 ? (
            <div>
              <h2 className="mb-2 text-[12px] font-semibold text-muted-foreground">配色</h2>
              <div role="radiogroup" aria-label="配色" className="flex flex-wrap gap-2">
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
                        "flex items-center gap-2 rounded-full border py-1 pl-1 pr-3 text-[12.5px] outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring",
                        selected ? "border-primary bg-primary/5 font-semibold" : "hover:bg-accent",
                      )}
                    >
                      <span
                        className="relative flex size-6 items-center justify-center overflow-hidden rounded-full ring-1 ring-black/10"
                        style={{ background: `linear-gradient(135deg, ${t.primary} 0 50%, ${t.accent} 50% 100%)` }}
                        aria-hidden
                      >
                        {selected ? <Check className="size-3.5" style={{ color: t.on_primary }} /> : null}
                      </span>
                      {t.name}
                    </button>
                  );
                })}
              </div>
            </div>
          ) : null}

          <div className="flex flex-col gap-2">
            <Button size="lg" onClick={() => void create()} disabled={creating} data-testid="store-template-create">
              {creating ? <Loader2 className="size-4 animate-spin" aria-hidden /> : <Wand2 className="size-4" aria-hidden />}
              {detail.themes.length > 0 ? "この配色で作成" : "このテンプレートで作成"}
            </Button>
            {detail.format !== "table" ? (
              <Button size="lg" variant="outline" asChild>
                <Link href={draftHref}>
                  <Sparkles className="size-4" aria-hidden />
                  AI に下書きしてもらう
                </Link>
              </Button>
            ) : null}
            <p className="text-[12px] leading-relaxed text-muted-foreground">
              {detail.format === "table"
                ? "あなたのデータに、あなたが持ち主のテーブルとして作ります。"
                : "あなたのドライブに、あなたが持ち主のファイルとして作ります。"}
            </p>
          </div>

          {detail.prompts.length > 0 ? (
            <div>
              <h2 className="mb-2 text-[12px] font-semibold text-muted-foreground">作った後、こう頼めます</h2>
              <ul className="flex flex-col gap-1.5">
                {detail.prompts.map((p) => (
                  <li key={p} className="rounded-lg bg-muted/60 px-3 py-2 text-[12.5px] leading-snug">
                    「{p}」
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
        </aside>
      </div>
    </div>
  );
}
