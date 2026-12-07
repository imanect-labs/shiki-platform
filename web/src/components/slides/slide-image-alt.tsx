"use client";

/// 選んでいる画像（ドライブ参照）の代替テキストと差し替え（#1605）。
///
/// 代替テキストは保存する HTML に入り、デッキを見られる人には画像を読めなくても見える。そのため挿入時に
/// ファイル名から作らず空で入れ、説明は利用者がここで書く（書いたものだけが共有される）。

import { Captions, ChevronDown, HardDrive, ImageUp, Upload } from "lucide-react";
import * as React from "react";

import { IMAGE_ALT_MAX, keepCanvasFocus } from "@/components/slides/editor-bridge";
import type { EditorController } from "@/components/slides/slide-editor-host";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Textarea } from "@/components/ui/textarea";

export function ImageAltControl({
  image,
  controller,
  compact = false,
}: {
  image: { alt: string; node: string } | null;
  controller: React.RefObject<EditorController | null>;
  /// 狭い幅では文字を隠してアイコンだけにする。
  compact?: boolean;
}) {
  const [open, setOpen] = React.useState(false);
  const [draft, setDraft] = React.useState("");
  const selected = image !== null;
  // キャンバス（iframe）でのクリックは外側クリックとして届かないので、画像の外を選んだら閉じておく。
  React.useEffect(() => {
    if (!selected) setOpen(false);
  }, [selected]);
  const save = () => {
    controller.current?.imageAlt(draft.trim());
    setOpen(false);
  };
  return (
    <Popover
      open={open && selected}
      onOpenChange={(next) => {
        if (next) setDraft(image?.alt ?? "");
        setOpen(next);
      }}
    >
      <PopoverTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          disabled={!selected}
          onMouseDown={(e) => e.preventDefault()}
          title={compact ? "代替テキスト" : undefined}
          className="h-8 shrink-0 gap-1.5 px-2.5 text-[13px] font-medium"
          data-testid="slide-image-alt"
        >
          <Captions className="size-4" aria-hidden />
          <span className={compact ? "sr-only" : undefined}>代替テキスト</span>
          {image?.alt ? null : (
            <>
              <span className="size-1.5 rounded-full bg-amber-500" aria-hidden />
              <span className="sr-only">（未設定）</span>
            </>
          )}
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="start"
        className="w-80 space-y-2.5 p-3"
        onCloseAutoFocus={keepCanvasFocus}
        data-testid="slide-image-alt-panel"
      >
        <form
          className="space-y-2.5"
          onSubmit={(e) => {
            e.preventDefault();
            save();
          }}
        >
          <label htmlFor="slide-image-alt-input" className="block text-[13px] font-medium">
            代替テキスト
          </label>
          <Textarea
            id="slide-image-alt-input"
            value={draft}
            maxLength={IMAGE_ALT_MAX}
            rows={3}
            placeholder="例: 2026 年の売上は前年の 1.4 倍"
            onChange={(e) => setDraft(e.target.value)}
            onKeyDown={(e) => {
              // Enter で保存し、改行は Shift+Enter（代替テキストは 1 行で読み上げられる）。
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                save();
              }
            }}
            className="min-h-0 resize-none text-sm"
            data-testid="slide-image-alt-input"
          />
          <p className="text-xs leading-relaxed text-muted-foreground">
            読み上げと、画像を表示できない人に伝わります。デッキを見られる人には誰にでも見えます。
          </p>
          <div className="flex justify-end">
            <Button type="submit" size="sm" data-testid="slide-image-alt-save">
              保存
            </Button>
          </div>
        </form>
      </PopoverContent>
    </Popover>
  );
}

/// 選んでいる画像を別の画像に差し替える（大きさ・位置はそのまま。代替テキストは外れる）。
export function ImageReplaceControl({
  fromDrive,
  fromComputer,
  busy,
  compact = false,
  label = "差し替え",
  hint = "画像を差し替え",
  testId = "slide-image-replace",
}: {
  fromDrive: () => void;
  fromComputer: () => void;
  busy: boolean;
  compact?: boolean;
  /// ボタンの文言（空の画像の枠では「画像を入れる」）。
  label?: string;
  /// 文言を隠したとき（狭い幅）のツールチップ。
  hint?: string;
  testId?: string;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          onMouseDown={(e) => e.preventDefault()}
          title={compact ? hint : undefined}
          className="h-8 shrink-0 gap-1.5 px-2.5 text-[13px] font-medium"
          data-testid={testId}
        >
          <ImageUp className="size-4" aria-hidden />
          <span className={compact ? "sr-only" : undefined}>{label}</span>
          <ChevronDown className="size-3.5 opacity-60" aria-hidden />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="w-52" onCloseAutoFocus={keepCanvasFocus}>
        {/* アップロードの間は差し替えを重ねない（後から届いた方が、先に選んだものを上書きする）。 */}
        <DropdownMenuItem onSelect={fromDrive} disabled={busy} data-testid={`${testId}-drive`}>
          <HardDrive aria-hidden />
          ドライブから選ぶ…
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={fromComputer} disabled={busy} data-testid={`${testId}-upload`}>
          <Upload aria-hidden />
          コンピュータから…
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
