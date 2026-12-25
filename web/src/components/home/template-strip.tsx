"use client";

/// ホームの作成モードで、作るものの種類の下に出すテンプレートの列（#1482）。
///
/// 「白紙」（いままでどおり AI が一から作る）と、その種類のテンプレートの見た目を並べる。選ぶと、送ったときに
/// テンプレートから自分のドライブに作り、それを添付して「この内容で書き換えて」と頼む。ストアへの口も添える。
/// 社内のテンプレート（ドライブの Word・Excel から出したもの）は、ドキュメント・表の種類で公式のものより先に並べる。

import * as React from "react";
import Link from "next/link";

import { cn } from "@/lib/utils";
import type { OrgTemplate, TemplateSummary } from "@/lib/store-api";
import { TemplateThumb } from "@/components/store/template-thumb";
import { OrgTemplateThumb } from "@/components/store/store-templates";

export function TemplateStrip({
  templates,
  selected,
  onSelect,
  orgTemplates = [],
  selectedOrg = null,
  onSelectOrg = () => undefined,
}: {
  /// この種類のテンプレート（社内のものとあわせて無ければ列を出さない）。
  templates: TemplateSummary[];
  selected: TemplateSummary | null;
  /// 選ぶと公式のものの選択を外す（`null` は白紙）。
  onSelect: (t: TemplateSummary | null) => void;
  /// この種類の社内のテンプレート。
  orgTemplates?: OrgTemplate[];
  selectedOrg?: OrgTemplate | null;
  onSelectOrg?: (t: OrgTemplate) => void;
}) {
  if (templates.length === 0 && orgTemplates.length === 0) return null;
  return (
    <div className="w-full max-w-2xl" data-testid="home-template-strip">
      <div className="mb-1.5 flex items-center justify-between px-1">
        <span id="home-template-label" className="text-xs text-muted-foreground">
          テンプレートから始める
        </span>
        <Link
          href="/store?kind=templates"
          className="rounded text-xs text-muted-foreground underline-offset-4 outline-none hover:text-foreground hover:underline focus-visible:ring-2 focus-visible:ring-ring"
        >
          ストアで探す
        </Link>
      </div>
      <div
        role="radiogroup"
        aria-labelledby="home-template-label"
        className="flex gap-2 overflow-x-auto px-1 pb-1 [scrollbar-width:none]"
      >
        <Choice
          selected={selected === null && selectedOrg === null}
          onClick={() => onSelect(null)}
          label="白紙"
          testId="home-template-blank"
        >
          <div className="aspect-video w-full rounded-[3px] border border-dashed bg-background" aria-hidden />
        </Choice>
        {orgTemplates.map((t) => (
          <Choice
            key={`org-${t.id}`}
            selected={selectedOrg?.id === t.id}
            onClick={() => onSelectOrg(t)}
            label={t.title}
            testId={`home-org-template-${t.id}`}
          >
            <div className="overflow-hidden rounded-[3px] border">
              <OrgTemplateThumb t={t} className="rounded-none border-0 shadow-none" />
            </div>
          </Choice>
        ))}
        {templates.map((t) => (
          <Choice
            key={t.id}
            selected={selected?.id === t.id}
            onClick={() => onSelect(t)}
            label={t.title}
            testId={`home-template-${t.id}`}
          >
            <div className="overflow-hidden rounded-[3px] border">
              <TemplateThumb id={t.id} title={t.title} preview={t.preview} className="rounded-none border-0 shadow-none" />
            </div>
          </Choice>
        ))}
      </div>
    </div>
  );
}

function Choice({
  selected,
  onClick,
  label,
  testId,
  children,
}: {
  selected: boolean;
  onClick: () => void;
  label: string;
  testId: string;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={selected}
      aria-label={label}
      onClick={onClick}
      data-testid={testId}
      className={cn(
        "group relative w-[116px] shrink-0 rounded-md p-1 text-left outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring",
        "[&>div]:transition-colors",
        selected ? "[&>div]:border-foreground [&>div]:ring-1 [&>div]:ring-foreground" : "hover:[&>div]:border-foreground/40",
      )}
    >
      {children}
      <span className="mt-1 flex items-center gap-1 px-0.5 text-[11.5px]">
        <span className={cn("truncate", selected ? "font-medium text-foreground" : "text-muted-foreground")}>{label}</span>
      </span>
    </button>
  );
}
