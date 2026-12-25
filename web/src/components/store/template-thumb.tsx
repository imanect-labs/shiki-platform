"use client";

/// テンプレートの見た目（#1482）。一覧のカードと詳細の大きなプレビューで共用する。
///
/// - スライド: 配色を当てた 1 枚目を、スライドの編集画面と同じ枠（{@link SlideFrame}・サニタイズ済みの iframe）で縮めて描く。
/// - ノート: 冒頭の Markdown を紙の上に描く（見出し・箇条書き・表の頭だけ）。
/// - テーブル: 列の見出しと見本の行を、小さな表として描く。

import * as React from "react";

import { cn } from "@/lib/utils";
import { SlideFrame } from "@/components/slides/slide-frame";
import type { SlideData } from "@/lib/slides-api";
import type { TemplatePreview } from "@/lib/store-api";

/// 一覧のプレビューの 1 枚目をスライドの枠に渡す形へ。
export function previewSlide(id: string, html: string, bg: string): SlideData {
  return { id: `${id}-preview`, html, notes: "", bg: { color: bg }, hidden: false };
}

export function TemplateThumb({
  id,
  title,
  preview,
  className,
  large = false,
}: {
  id: string;
  title: string;
  preview: TemplatePreview;
  className?: string;
  /// 詳細の大きなプレビュー（文字を大きく・行を多く）。
  large?: boolean;
}) {
  switch (preview.kind) {
    case "slide":
      return (
        <SlideFrame
          slide={previewSlide(id, preview.html, preview.bg)}
          title={`${title} の 1 枚目`}
          className={cn("pointer-events-none", className)}
        />
      );
    case "note":
      return <NoteThumb markdown={preview.markdown} large={large} className={className} />;
    case "table":
      return (
        <TableThumb columns={preview.columns} rows={preview.rows} large={large} className={className} />
      );
  }
}

/// ノートの冒頭の見た目。Markdown の全部は描かない（見出し・段落・箇条書き・表の行を、紙の上に詰めて並べる）。
export function NoteThumb({
  markdown,
  large,
  className,
}: {
  markdown: string;
  large?: boolean;
  className?: string;
}) {
  const lines = React.useMemo(() => noteLines(markdown, large ? 40 : 14), [markdown, large]);
  return (
    <div
      aria-hidden
      className={cn(
        // 行は縮めない（高さ固定の縦並びで truncate の行が潰れて消えるのを防ぎ、はみ出した下の行を切る）。
        "flex aspect-video flex-col gap-1 overflow-hidden px-[7%] py-[6%] text-foreground/85 [&>*]:shrink-0",
        large ? "text-[13px]" : "text-[9.5px]",
        className,
      )}
    >
      {lines.map((l, i) => (
        <NoteLine key={i} line={l} large={large} />
      ))}
    </div>
  );
}

type NoteLineKind =
  | { kind: "h1" | "h2" | "h3" | "p"; text: string }
  | { kind: "li"; text: string; check: boolean | null }
  | { kind: "row"; cells: string[]; head: boolean };

/// Markdown を、見た目の行に分ける（インラインの記法は外す）。
export function noteLines(markdown: string, limit: number): NoteLineKind[] {
  const out: NoteLineKind[] = [];
  let headRow = true;
  for (const raw of markdown.split("\n")) {
    if (out.length >= limit) break;
    const line = raw.trim();
    if (!line || line === "---") {
      headRow = true;
      continue;
    }
    if (/^\|?\s*:?-{2,}/.test(line)) continue;
    if (line.startsWith("|")) {
      const cells = line
        .replace(/^\||\|$/g, "")
        .split("|")
        .map((c) => plain(c.trim()));
      out.push({ kind: "row", cells, head: headRow });
      headRow = false;
      continue;
    }
    headRow = true;
    const h = /^(#{1,3})\s+(.*)$/.exec(line);
    if (h) {
      out.push({ kind: (["h1", "h2", "h3"] as const)[h[1].length - 1], text: plain(h[2]) });
      continue;
    }
    const li = /^(?:[-*+]|\d+\.)\s+(\[( |x)\]\s+)?(.*)$/.exec(line);
    if (li) {
      out.push({ kind: "li", text: plain(li[3]), check: li[1] ? li[2] === "x" : null });
      continue;
    }
    if (line.startsWith(">")) {
      out.push({ kind: "p", text: plain(line.replace(/^>\s*/, "")) });
      continue;
    }
    out.push({ kind: "p", text: plain(line) });
  }
  return out;
}

/// インラインの記法（強調・コード・リンク）を外す。
function plain(s: string): string {
  return s
    .replace(/\*\*(.+?)\*\*/g, "$1")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/<!--.*?-->/g, "")
    .trim();
}

function NoteLine({ line, large }: { line: NoteLineKind; large?: boolean }) {
  switch (line.kind) {
    case "h1":
      return (
        <p className={cn("truncate font-bold text-foreground", large ? "text-[20px]" : "text-[13px]")}>
          {line.text}
        </p>
      );
    case "h2":
      return (
        <p
          className={cn(
            "mt-[0.4em] truncate border-b border-foreground/10 pb-[0.15em] font-semibold text-[var(--season-summer)]",
            large ? "text-[15px]" : "text-[10.5px]",
          )}
        >
          {line.text}
        </p>
      );
    case "h3":
      return <p className="truncate font-semibold text-foreground/80">{line.text}</p>;
    case "li":
      return (
        <p className="flex min-w-0 items-baseline gap-[0.5em]">
          <span className="shrink-0 text-muted-foreground/70">{line.check === null ? "・" : line.check ? "☑" : "☐"}</span>
          <span className="truncate">{line.text}</span>
        </p>
      );
    case "row":
      return (
        <div
          className={cn(
            "grid gap-[0.5em] border-b border-foreground/[0.06] py-[0.1em]",
            line.head && "font-semibold text-muted-foreground",
          )}
          style={{ gridTemplateColumns: `repeat(${Math.max(1, line.cells.length)}, minmax(0, 1fr))` }}
        >
          {line.cells.map((c, i) => (
            <span key={i} className="truncate">
              {c}
            </span>
          ))}
        </div>
      );
    default:
      return <p className="truncate text-muted-foreground">{line.text}</p>;
  }
}

/// テーブルの見た目（列の見出しと見本の行）。
export function TableThumb({
  columns,
  rows,
  large,
  className,
}: {
  columns: string[];
  rows: string[][];
  large?: boolean;
  className?: string;
}) {
  const cols = large ? columns : columns.slice(0, 5);
  const shown = large ? rows : rows.slice(0, 6);
  return (
    <div
      aria-hidden={!large}
      className={cn(
        "flex flex-col overflow-hidden text-foreground/80",
        !large && "aspect-video p-[5%] text-[9.5px]",
        large && "text-[13px]",
        className,
      )}
    >
      {/* 大きく見せるときは列を詰めずに全部読めるようにし、はみ出す分は横にスクロールする。 */}
      <div className={cn(large ? "overflow-x-auto" : "overflow-hidden")}>
        <table className={cn("w-full border-collapse", large ? "whitespace-nowrap" : "table-fixed")}>
          <thead>
            <tr className="border-b border-foreground/15 text-left text-muted-foreground">
              {cols.map((c) => (
                <th key={c} className={cn("font-semibold", !large && "truncate", large ? "px-3 py-2" : "px-[0.6em] py-[0.45em]")}>
                  {c}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {shown.map((r, i) => (
              <tr key={i} className="border-t border-foreground/[0.06]">
                {cols.map((c, j) => (
                  <td key={c} className={cn(!large && "truncate", large ? "px-3 py-2" : "px-[0.6em] py-[0.45em]")}>
                    <Cell value={r[j] ?? ""} />
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

/// 値の見た目（選択肢らしい短い語はピル、それ以外は文字のまま）。
function Cell({ value }: { value: string }) {
  if (!value) return <span className="text-zinc-300">—</span>;
  return <span className="truncate">{value}</span>;
}
