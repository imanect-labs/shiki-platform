"use client";

/// 見本から PowerPoint を作るツール（`pptx.create`）の承認カードの中身: 見本・保存先・枠ごとの文・表・値を見せる。
///
/// 出すのは検査に通って確定した中身で、承認するとこのとおりのファイルができる。会話から写した値（AI の書き写し）と、
/// 出どころの無い数字は、確かめてもらえるように分けて見せる（知らせるだけで、承認は止めない）。

import { FileText, Folder, Info, Loader2, Presentation, TriangleAlert } from "lucide-react";
import * as React from "react";

import type { PptxApproval } from "@/lib/pptx-approval";
import { breadcrumb } from "@/lib/storage";

const ROOT_LABEL = "マイドライブ（ルート）";

/// 保存先の表示名（承認する人の権限で引く。引いている間は undefined、読めなければ null）。
function useFolderPath(folderId: string | null): string | null | undefined {
  const [found, setFound] = React.useState<{ id: string; path: string | null } | null>(null);
  React.useEffect(() => {
    if (!folderId) return;
    let active = true;
    void breadcrumb(folderId)
      .then((crumbs) => crumbs.map((c) => c.name).join(" / "))
      .catch(() => null)
      .then((path) => {
        if (active) setFound({ id: folderId, path });
      });
    return () => {
      active = false;
    };
  }, [folderId]);
  if (!folderId) return ROOT_LABEL;
  return found?.id === folderId ? found.path : undefined;
}

export function PptxCreateSummary({ content }: { content: PptxApproval }) {
  const folder = useFolderPath(content.parentId);
  const unsourced = content.texts.some((t) => t.unsourced.length > 0);
  return (
    <div className="mb-2 space-y-3 text-[13px]" data-testid="pptx-approval-summary">
      <div className="space-y-1">
        <p className="flex items-start gap-1.5 font-medium text-foreground">
          <Presentation className="mt-0.5 size-4 shrink-0 text-primary" aria-hidden />
          <span className="min-w-0 [overflow-wrap:anywhere]" data-testid="approval-headline">
            「{content.name}」を PowerPoint で作成します
          </span>
        </p>
        <Meta icon={FileText}>
          見本: <b className="font-medium text-foreground">{content.templateName}</b> の {content.page} ページ目
        </Meta>
        <Meta icon={Folder} testId="approval-folder">
          保存先:{" "}
          {folder === undefined ? (
            <Loader2 className="inline size-3 animate-spin align-[-2px]" aria-label="確かめています" />
          ) : (
            <b className="font-medium text-foreground">{folder ?? "（名前を表示できないフォルダ）"}</b>
          )}
        </Meta>
      </div>

      {content.texts.length > 0 ? (
        <Section title="AI が書いた文" testId="pptx-texts">
          <dl className="divide-y divide-border/60 rounded-lg border border-border/60 bg-card/40">
            {content.texts.map((t) => (
              <div key={t.slot} className="px-2.5 py-1.5">
                <dt className="text-[11px] text-muted-foreground [overflow-wrap:anywhere]">{t.slot}</dt>
                <dd className="whitespace-pre-wrap text-foreground [overflow-wrap:anywhere]">{t.text}</dd>
                {t.unsourced.length > 0 ? (
                  <dd
                    className="mt-0.5 flex items-start gap-1 text-[12px] text-amber-700 dark:text-amber-300"
                    data-testid="pptx-unsourced"
                  >
                    <TriangleAlert className="mt-0.5 size-3.5 shrink-0" aria-hidden />
                    <span className="min-w-0 [overflow-wrap:anywhere]">
                      この紙に入れる値と表に無い数字: {t.unsourced.join("、")}
                    </span>
                  </dd>
                ) : null}
              </div>
            ))}
          </dl>
        </Section>
      ) : null}

      {content.spokenValues.length > 0 ? (
        <Section title="会話から写した値（合っているか確かめてください）" testId="pptx-spoken-values">
          <Values items={content.spokenValues} />
        </Section>
      ) : null}
      {content.dataValues.length > 0 ? (
        <Section title={`資料から入る値${from(content.dataName)}`} testId="pptx-data-values">
          <Values items={content.dataValues} />
        </Section>
      ) : null}

      {content.tables.map((t) => (
        <Section key={t.slot} title={`表「${t.slot}」${from(content.dataName)}・${t.rows.length} 行`} testId="pptx-table">
          <div
            role="group"
            aria-label={`表「${t.slot}」の中身`}
            tabIndex={0}
            className="max-h-56 overflow-auto overscroll-contain rounded-lg border border-border/60 bg-card/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <table className="w-full text-left text-[12px]">
              <thead className="sticky top-0 bg-secondary text-muted-foreground">
                <tr>
                  {t.columns.map((c, i) => (
                    <th key={i} scope="col" className="whitespace-nowrap px-2.5 py-1 font-medium">
                      {c}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody className="divide-y divide-border/60">
                {t.rows.map((row, r) => (
                  <tr key={r}>
                    {row.map((cell, c) => (
                      <td key={c} className="min-w-16 px-2.5 py-1 align-top text-foreground [overflow-wrap:anywhere]">
                        {cell}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Section>
      ))}

      {content.pictures.length > 0 ? (
        <Section title="差し替える絵" testId="pptx-pictures">
          <Values items={content.pictures.map((p) => ({ name: p.slot, value: p.alt ? `${p.name}（${p.alt}）` : p.name }))} />
        </Section>
      ) : null}

      <ul className="space-y-0.5 text-[12px] text-muted-foreground" data-testid="approval-effects">
        {content.notes.map((n) => (
          <Effect key={n}>{n}</Effect>
        ))}
        {unsourced ? <Effect>印の付いた数字は、AI が文に書いたものです。元の資料で確かめてください</Effect> : null}
        <Effect>ドライブに新しいファイルを作ります。見本は変わりません</Effect>
      </ul>
    </div>
  );
}

function from(dataName: string | null): string {
  return dataName ? `（${dataName}）` : "";
}

function Meta({
  icon: Icon,
  testId,
  children,
}: {
  icon: typeof Folder;
  testId?: string;
  children: React.ReactNode;
}) {
  return (
    <p className="flex items-start gap-1.5 pl-5.5 text-[12px] text-muted-foreground" data-testid={testId}>
      <Icon className="mt-0.5 size-3.5 shrink-0" aria-hidden />
      <span className="min-w-0 [overflow-wrap:anywhere]">{children}</span>
    </p>
  );
}

function Section({ title, testId, children }: { title: string; testId: string; children: React.ReactNode }) {
  return (
    <section aria-label={title} data-testid={testId} className="space-y-1">
      <h4 className="text-[11px] font-semibold text-muted-foreground [overflow-wrap:anywhere]">{title}</h4>
      {children}
    </section>
  );
}

function Values({ items }: { items: { name: string; value: string; shown?: string[] }[] }) {
  return (
    <dl className="divide-y divide-border/60 rounded-lg border border-border/60 bg-card/40 text-[12px]">
      {items.map((v, i) => (
        <div key={`${v.name}-${i}`} className="flex items-start gap-2 px-2.5 py-1.5">
          <dt className="w-24 shrink-0 text-muted-foreground [overflow-wrap:anywhere]">{v.name}</dt>
          <dd className="min-w-0 flex-1 text-foreground [overflow-wrap:anywhere]">
            {v.value}
            {/* 値だけでは、見本の文とつながりがおかしい（単位が二重など）ことに気づけない。 */}
            {(v.shown ?? []).filter((s) => s !== v.value).map((s) => (
              <span key={s} className="block text-[11px] text-muted-foreground">
                紙では「{s}」
              </span>
            ))}
          </dd>
        </div>
      ))}
    </dl>
  );
}

function Effect({ children }: { children: React.ReactNode }) {
  return (
    <li className="flex items-start gap-1.5">
      <Info className="mt-0.5 size-3.5 shrink-0" aria-hidden />
      <span className="min-w-0 [overflow-wrap:anywhere]">{children}</span>
    </li>
  );
}
