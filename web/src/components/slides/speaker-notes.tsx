"use client";

/// スピーカーノート（作業面の下端）。
///
/// 入力はデバウンスして Yjs へ書き、スライド切替・アンマウント時は未保存分を必ず確定する
/// （blur だけに頼ると、入力直後にサムネイルを押した時の確定が切替と競合して消える）。
/// 入力中でなければ、他の参加者・AI の変更をそのまま映す。

import { ChevronDown, ChevronUp, StickyNote } from "lucide-react";
import * as React from "react";
import type * as Y from "yjs";

import { updateSlideNotes } from "@/lib/slides-doc";
import { cn } from "@/lib/utils";

const SAVE_DEBOUNCE_MS = 400;
const COLLAPSE_KEY = "shiki.slides.notesCollapsed";

export function SpeakerNotes({
  doc,
  slideId,
  notes,
  editable,
}: {
  doc: Y.Doc;
  slideId: string;
  notes: string;
  editable: boolean;
}) {
  const [value, setValue] = React.useState(notes);
  const [collapsed, setCollapsed] = React.useState(false);
  const focused = React.useRef(false);
  const pending = React.useRef<{ id: string; text: string } | null>(null);
  const timer = React.useRef<number | null>(null);

  React.useEffect(() => {
    try {
      setCollapsed(window.localStorage.getItem(COLLAPSE_KEY) === "1");
    } catch {
      // ストレージ不可（プライベートモード等）は既定の開いた状態。
    }
  }, []);

  const flush = React.useCallback(() => {
    if (timer.current !== null) {
      window.clearTimeout(timer.current);
      timer.current = null;
    }
    const p = pending.current;
    pending.current = null;
    if (p) updateSlideNotes(doc, p.id, p.text);
  }, [doc]);

  // スライド切替: 前のスライドの未保存分を確定してから表示を差し替える。
  React.useEffect(() => {
    setValue(notes);
    return flush;
    // notes は切替時の初期値として使う（入力中の上書きは下の effect が扱う）。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [slideId, flush]);

  // 入力中でなければ外部の変更（他の参加者・AI）を映す。
  React.useEffect(() => {
    if (!focused.current && pending.current === null) setValue(notes);
  }, [notes]);

  const onChange = (text: string) => {
    setValue(text);
    pending.current = { id: slideId, text };
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = window.setTimeout(flush, SAVE_DEBOUNCE_MS);
  };

  const toggle = () => {
    setCollapsed((v) => {
      try {
        window.localStorage.setItem(COLLAPSE_KEY, v ? "0" : "1");
      } catch {
        // 保存できなくても表示の切替はする。
      }
      return !v;
    });
  };

  return (
    <div
      // 書いている間は欄全体の地を薄く変え、どこにいるかを示す（リングは出さない。下の textarea を参照）。
      className="shrink-0 border-t border-border/60 bg-background transition-colors has-[textarea:focus]:bg-muted/50"
      data-testid="slide-notes"
    >
      <button
        type="button"
        onClick={toggle}
        aria-expanded={!collapsed}
        className="flex h-8 w-full items-center gap-1.5 px-4 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground max-md:px-3"
      >
        <StickyNote className="size-3.5" aria-hidden />
        スピーカーノート
        {collapsed && value.trim() ? (
          <span className="ml-1 min-w-0 truncate font-normal text-muted-foreground/80">— {value.trim()}</span>
        ) : null}
        {collapsed ? (
          <ChevronUp className="ml-auto size-3.5 shrink-0" aria-hidden />
        ) : (
          <ChevronDown className="ml-auto size-3.5 shrink-0" aria-hidden />
        )}
      </button>
      {!collapsed ? (
        editable ? (
          <textarea
            value={value}
            onChange={(e) => onChange(e.target.value)}
            onFocus={() => (focused.current = true)}
            onBlur={() => {
              focused.current = false;
              flush();
            }}
            placeholder="発表で話すことをメモ"
            rows={3}
            className={cn(
              "block max-h-48 min-h-[4.5rem] w-full resize-y border-0 bg-transparent px-4 pb-3 text-base leading-relaxed outline-none placeholder:text-muted-foreground/70 md:text-sm max-md:px-3",
              // 書いている位置はキャレットで分かるので、共通のフォーカスリング（欄の外周を端まで囲み、
              // 画面の端で切れる）は出さない（ノートの本文と同じ扱い）。代わりに欄全体の地を変える
              // （Tab で空の欄に入ったときも、どこにいるかが分かる）。
              "focus-visible:ring-0 focus-visible:ring-offset-0",
            )}
            data-testid="slide-notes-input"
          />
        ) : (
          <p className="max-h-40 overflow-y-auto whitespace-pre-wrap px-4 pb-3 text-sm leading-relaxed text-foreground max-md:px-3">
            {value}
          </p>
        )
      ) : null}
    </div>
  );
}
