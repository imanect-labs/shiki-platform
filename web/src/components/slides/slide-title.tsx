"use client";

/// バーのデッキ名。編集できる人は押すとその場で名前を変えられる（Enter・フォーカスを外すと確定、
/// Escape で取り消し）。名前はファイル名（拡張子 .slide を除いた部分）。

import * as React from "react";

import { toast } from "@/components/ui/use-toast";
import { cn } from "@/lib/utils";

/// 打てる長さの上限（サーバの上限 255 文字から拡張子 .slide の分を引いた長さ）。
/// 既にそれより長い名前は切り詰めない（変えなければ保存しない・長すぎればサーバが断る）。
const NAME_MAX = 255 - ".slide".length;

export function SlideTitle({
  name,
  editable,
  onRename,
}: {
  name: string;
  editable: boolean;
  /// 新しい名前（拡張子なし）で保存する。失敗したら投げる（文言は通知に出す）。
  onRename?: (name: string) => Promise<void>;
}) {
  const [editing, setEditing] = React.useState(false);
  const [draft, setDraft] = React.useState(name);
  // 保存を待つ間は新しい名前を見せる（届いたら親の name に置き換わる）。
  const [saving, setSaving] = React.useState<string | null>(null);
  const inputRef = React.useRef<HTMLInputElement>(null);
  const buttonRef = React.useRef<HTMLButtonElement>(null);
  // Escape で閉じた直後の blur で確定しない。
  const cancelled = React.useRef(false);

  React.useLayoutEffect(() => {
    if (!editing) return;
    const input = inputRef.current;
    input?.focus();
    input?.select();
  }, [editing]);

  // 保存した名前が親から届いたら、保存中の表示をやめる（先にやめると古い名前が一瞬戻る）。
  // 名前がサーバで整えられて一致しなくても、届いた時点でやめる。
  const savedFrom = React.useRef<string | null>(null);
  React.useEffect(() => {
    if (saving !== null && savedFrom.current !== null && name !== savedFrom.current) {
      savedFrom.current = null;
      setSaving(null);
    }
  }, [name, saving]);

  if (!editable || !onRename) {
    return <span data-testid="slide-title">{name}</span>;
  }

  const start = () => {
    if (saving !== null) return;
    cancelled.current = false;
    setDraft(name);
    setEditing(true);
  };

  const finish = (refocus: boolean) => {
    setEditing(false);
    if (refocus) requestAnimationFrame(() => buttonRef.current?.focus());
  };

  const commit = async (refocus: boolean) => {
    if (cancelled.current) return;
    cancelled.current = true;
    const next = draft.trim();
    finish(refocus);
    if (!next || next === name) return;
    savedFrom.current = name;
    setSaving(next);
    try {
      await onRename(next);
      // 名前が届かないまま止まらないように、しばらくしたら保存中の表示をやめる。
      window.setTimeout(() => {
        if (savedFrom.current !== name) return;
        savedFrom.current = null;
        setSaving(null);
      }, 3000);
    } catch (e) {
      savedFrom.current = null;
      setSaving(null);
      toast({
        variant: "destructive",
        title: "名前を変えられませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
      // Enter で確定したときは、書いた名前を残したまま開き直す（打ち直さずに直せるように）。
      // 外を押して確定したときは開き直さない（移したフォーカスを奪い返さない）。
      if (refocus) {
        cancelled.current = false;
        setDraft(next);
        setEditing(true);
      }
    }
  };

  if (editing) {
    return (
      <input
        ref={inputRef}
        value={draft}
        maxLength={NAME_MAX}
        aria-label="スライドの名前"
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => void commit(false)}
        onKeyDown={(e) => {
          if (e.nativeEvent.isComposing || e.keyCode === 229) return;
          if (e.key === "Enter") {
            e.preventDefault();
            void commit(true);
          } else if (e.key === "Escape") {
            e.preventDefault();
            cancelled.current = true;
            finish(true);
          }
        }}
        // 文字数に合わせて広げる（バーの残りの幅まで）。
        style={{ width: `calc(${Math.max(draft.length, 4)}em + 1rem)` }}
        className="h-7 min-w-24 max-w-full rounded-md border border-input bg-background px-1.5 text-sm font-medium text-foreground outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        data-testid="slide-title-input"
      />
    );
  }

  return (
    <button
      ref={buttonRef}
      type="button"
      onClick={start}
      // 保存を待つ間は押せない（続けて変えると、先の応答が後から届いて名前が食い違う）。
      // disabled にするとフォーカスが外れるので aria-disabled にする。
      aria-disabled={saving !== null}
      title="名前を変更"
      aria-label={`名前を変更: ${saving ?? name}`}
      className={cn(
        "block max-w-full truncate rounded-md px-1.5 py-0.5 text-left text-sm font-medium text-foreground",
        "transition-colors hover:bg-accent aria-disabled:hover:bg-transparent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
        saving !== null && "text-muted-foreground",
      )}
      data-testid="slide-title"
    >
      {saving ?? name}
    </button>
  );
}
