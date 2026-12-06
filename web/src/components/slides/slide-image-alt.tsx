"use client";

/// 選んでいる画像（ドライブ参照）の代替テキストと差し替え（#1605）。
///
/// 代替テキストは保存する HTML に入り、デッキを見られる人には画像を読めなくても見える。そのため挿入時に
/// ファイル名から作らず空で入れ、説明は利用者がここで書く（書いたものだけが共有される）。

import { Captions, HardDrive, ImageUp, Upload } from "lucide-react";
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
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";

export function ImageAltControl({
  image,
  controller,
}: {
  image: { alt: string } | null;
  controller: React.RefObject<EditorController | null>;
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
      <Tooltip>
        <TooltipTrigger asChild>
          <PopoverTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size="icon"
              disabled={!selected}
              aria-label="代替テキスト"
              onMouseDown={(e) => e.preventDefault()}
              className="size-8 shrink-0 text-foreground/75 hover:text-foreground"
              data-testid="slide-image-alt"
            >
              <Captions className="size-[17px]" aria-hidden />
            </Button>
          </PopoverTrigger>
        </TooltipTrigger>
        <TooltipContent side="bottom">代替テキスト</TooltipContent>
      </Tooltip>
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
}: {
  fromDrive: () => void;
  fromComputer: () => void;
  busy: boolean;
}) {
  return (
    <DropdownMenu>
      <Tooltip>
        <TooltipTrigger asChild>
          <DropdownMenuTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size="icon"
              aria-label="画像を差し替え"
              onMouseDown={(e) => e.preventDefault()}
              className="size-8 shrink-0 text-foreground/75 hover:text-foreground"
              data-testid="slide-image-replace"
            >
              <ImageUp className="size-[17px]" aria-hidden />
            </Button>
          </DropdownMenuTrigger>
        </TooltipTrigger>
        <TooltipContent side="bottom">画像を差し替え</TooltipContent>
      </Tooltip>
      <DropdownMenuContent align="start" className="w-52" onCloseAutoFocus={keepCanvasFocus}>
        <DropdownMenuItem onSelect={fromDrive} data-testid="slide-image-replace-drive">
          <HardDrive aria-hidden />
          ドライブから選ぶ…
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={fromComputer} disabled={busy} data-testid="slide-image-replace-upload">
          <Upload aria-hidden />
          コンピュータから…
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
