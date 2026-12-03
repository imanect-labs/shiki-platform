"use client";

/// ホームの作成モードで、作るものの種類の下に出すテンプレートの列（#1482）。
///
/// 「白紙」（いままでどおり AI が一から作る）と、その種類のテンプレートの見た目を並べる。選ぶと、送ったときに
/// テンプレートから自分のドライブに作り、それを添付して「この内容で書き換えて」と頼む。ストアへの口も添える。

import * as React from "react";
import Link from "next/link";
import { ArrowRight, Check, FilePlus2 } from "lucide-react";

import { cn } from "@/lib/utils";
import type { TemplateSummary } from "@/lib/store-api";
import { TemplateThumb } from "@/components/store/template-thumb";

export function TemplateStrip({
  templates,
  selected,
  onSelect,
}: {
  /// この種類のテンプレート（無ければ列を出さない）。
  templates: TemplateSummary[];
  selected: TemplateSummary | null;
  onSelect: (t: TemplateSummary | null) => void;
}) {
  if (templates.length === 0) return null;
  return (
    <div className="w-full max-w-2xl" data-testid="home-template-strip">
      <div className="mb-1.5 flex items-center justify-between px-1">
        <span id="home-template-label" className="text-xs text-muted-foreground">
          テンプレートから始める
        </span>
        <Link
          href="/store?kind=templates"
          className="inline-flex items-center gap-0.5 rounded text-xs text-foreground/70 outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
        >
          ストアで探す
          <ArrowRight className="size-3" aria-hidden />
        </Link>
      </div>
      <div
        role="radiogroup"
        aria-labelledby="home-template-label"
        className="flex gap-2 overflow-x-auto px-1 pb-1 [scrollbar-width:none]"
      >
        <Choice selected={selected === null} onClick={() => onSelect(null)} label="白紙" testId="home-template-blank">
          <div className="flex aspect-video w-full items-center justify-center rounded-md border border-dashed bg-card text-muted-foreground">
            <FilePlus2 className="size-5" aria-hidden />
          </div>
        </Choice>
        {templates.map((t) => (
          <Choice
            key={t.id}
            selected={selected?.id === t.id}
            onClick={() => onSelect(t)}
            label={t.title}
            testId={`home-template-${t.id}`}
          >
            <div className="overflow-hidden rounded-md ring-1 ring-black/10">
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
        "group relative w-[120px] shrink-0 rounded-lg p-1 text-left outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring",
        selected ? "bg-[var(--season-autumn)]/[0.1] ring-1 ring-[var(--season-autumn)]/60" : "hover:bg-accent/60",
      )}
    >
      {children}
      <span className="mt-1 flex items-center gap-1 px-0.5 text-[11.5px]">
        {selected ? <Check className="size-3 shrink-0 text-[var(--season-autumn)]" aria-hidden /> : null}
        <span className={cn("truncate", selected ? "font-medium text-foreground" : "text-foreground/75")}>{label}</span>
      </span>
    </button>
  );
}
