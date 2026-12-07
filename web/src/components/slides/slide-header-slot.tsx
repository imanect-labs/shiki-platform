"use client";

/// スライド詳細のクローム（ノートの useNoteChrome と同型・Task 11.1）。
///
/// - 左: 戻る。右: AI に依頼（✦）→ ⋯（エクスポート（PowerPoint・PDF）・プレゼン）。
/// - PC のバー: 名前＋状態（閲覧のみ・同期中/オフライン）、補助にプレゼンスとエクスポート/プレゼン。
/// - スマホ: 名前と状態は本文先頭（ページ側の EditorMobileHeading）に出す。
///
/// 読み込み中・notfound でも戻るを出すため、ページ最上位（早期 return より前）で呼ぶ。

import { ChevronDown, Eye, FileDown, FileText, Play, Presentation } from "lucide-react";
import * as React from "react";

import { PresenceAvatars } from "@/components/notes/presence";
import { SyncPill } from "@/components/notes/note-status";
import { EditorStatusBadge, useEditorBack } from "@/components/shell/editor-loading";
import {
  ChromePrimaryButton,
  usePageChrome,
  type ChromeMenuItem,
} from "@/components/shell/page-header-context";
import { SlideTitle } from "@/components/slides/slide-title";
import { Button } from "@/components/ui/button";
import { useMediaQuery } from "@/hooks/use-media-query";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import type { CollabProvider, CollabStatus } from "@/lib/collab";

/// エクスポート・プレゼンの開始（ワークスペースの状態を親が持つ）。
export type SlideActions = {
  onExport: () => void;
  /// PDF の書き出し（ブラウザの印刷ダイアログを開く）。
  onPrint: () => void;
  onPresent: () => void;
  /// スライドが 1 枚も無い（プレゼン・エクスポートするものが無いので押せなくする）。
  empty?: boolean;
};

/// ⋯ メニューのエクスポート・プレゼン項目（詳細・下書きで共用）。
export function slideMenuItems({ onExport, onPrint, onPresent, empty = false }: SlideActions): ChromeMenuItem[] {
  return [
    {
      key: "present",
      label: "プレゼンする",
      icon: Presentation,
      onSelect: onPresent,
      disabled: empty,
      testId: "slide-menu-present",
    },
    {
      key: "export",
      label: "PowerPoint へエクスポート",
      icon: FileDown,
      onSelect: onExport,
      disabled: empty,
      testId: "slide-menu-export",
    },
    // PDF はブラウザの印刷で出す。タッチ端末のブラウザは iframe ではなくページ全体を印刷することがある
    // （エディタの画面がそのまま PDF になる）ので、マウスで操作する画面だけに出す。
    ...(canPrint()
      ? [
          {
            key: "pdf",
            label: "PDF へエクスポート",
            icon: FileText,
            onSelect: onPrint,
            disabled: empty,
            testId: "slide-menu-pdf",
          },
        ]
      : []),
  ];
}

/// 印刷で PDF を出せる画面（マウスで操作する端末）。
const PRINT_QUERY = "(hover: hover) and (pointer: fine)";

function canPrint(): boolean {
  return typeof window !== "undefined" && window.matchMedia(PRINT_QUERY).matches;
}

/// PC のバーに出すエクスポート・プレゼン（文字ボタン・幅に余裕があるため外に出す）。
/// `primary` はプレゼンをこの画面の主操作として塗りのボタンにする（保存ボタンが主の下書きでは付けない）。
export function SlideDesktopActions({
  onExport,
  onPrint,
  onPresent,
  empty = false,
  primary = false,
}: SlideActions & { primary?: boolean }) {
  const printable = useMediaQuery(PRINT_QUERY);
  return (
    <>
      {printable ? (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={empty}
              data-testid="slide-export"
              className="gap-1.5 text-sm text-foreground/70 hover:text-foreground data-[state=open]:bg-accent data-[state=open]:text-foreground"
            >
              <FileDown className="size-4" aria-hidden />
              エクスポート
              <ChevronDown className="-ml-0.5 size-3.5 opacity-60" aria-hidden />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="min-w-44">
            <DropdownMenuItem onSelect={onExport} data-testid="slide-export-pptx">
              <Presentation aria-hidden />
              PowerPoint
            </DropdownMenuItem>
            <DropdownMenuItem onSelect={onPrint} data-testid="slide-export-pdf">
              <FileText aria-hidden />
              PDF
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      ) : (
        // PDF を出さない端末ではメニューにせず、PowerPoint へのエクスポートを直接開く。
        <Button
          type="button"
          variant="ghost"
          size="sm"
          onClick={onExport}
          disabled={empty}
          data-testid="slide-export"
          className="gap-1.5 text-sm text-foreground/70 hover:text-foreground"
        >
          <FileDown className="size-4" aria-hidden />
          エクスポート
        </Button>
      )}
      {primary ? (
        <ChromePrimaryButton onClick={onPresent} disabled={empty} data-testid="slide-present" className="ml-1">
          <Play className="fill-current" aria-hidden />
          プレゼン
        </ChromePrimaryButton>
      ) : (
        <Button
          type="button"
          variant="ghost"
          size="sm"
          onClick={onPresent}
          disabled={empty}
          data-testid="slide-present"
          className="gap-1.5 text-sm text-foreground/70 hover:text-foreground"
        >
          <Presentation className="size-4" aria-hidden />
          プレゼン
        </Button>
      )}
    </>
  );
}

export type SlideChromeState = SlideActions & {
  name: string;
  editable: boolean;
  status: CollabStatus;
  synced: boolean;
  provider: CollabProvider | null;
  chatOpen: boolean;
  onToggleChat: () => void;
  /// 名前を変える（拡張子なしの新しい名前）。無ければ名前は押せない。
  onRename?: (name: string) => Promise<void>;
};

/// クロームを登録する。`state` が null の間（読み込み中・開けない）は戻るだけを出す。
export function useSlideChrome(state: SlideChromeState | null): void {
  const back = useEditorBack();
  const name = state?.name;
  const editable = state?.editable ?? false;
  const status = state?.status;
  const synced = state?.synced ?? false;
  const provider = state?.provider ?? null;
  const chatOpen = state?.chatOpen ?? false;
  const onToggleChat = state?.onToggleChat;
  const onExport = state?.onExport;
  const onPrint = state?.onPrint;
  const onPresent = state?.onPresent;
  const empty = state?.empty ?? false;
  const onRename = state?.onRename;

  usePageChrome(() => {
    if (!status || !onToggleChat || !onExport || !onPrint || !onPresent) return { back };
    return {
      title: name === undefined ? undefined : <SlideTitle name={name} editable={editable} onRename={onRename} />,
      menuTitle: name,
      back,
      subtitle: (
        <span className="inline-flex items-center gap-1.5">
          {!editable ? (
            <EditorStatusBadge icon={Eye} data-testid="slide-readonly-badge">
              閲覧のみ
            </EditorStatusBadge>
          ) : null}
          <SyncPill status={status} synced={synced} />
        </span>
      ),
      desktopExtra: (
        <>
          {provider ? (
            <span className="mr-1">
              <PresenceAvatars provider={provider} />
            </span>
          ) : null}
          <SlideDesktopActions onExport={onExport} onPrint={onPrint} onPresent={onPresent} empty={empty} primary />
        </>
      ),
      assistant: { active: chatOpen, onToggle: onToggleChat, testId: "slide-ask-ai" },
      menu: slideMenuItems({ onExport, onPrint, onPresent, empty }),
    };
  }, [
    back,
    name,
    editable,
    status,
    synced,
    provider,
    chatOpen,
    onToggleChat,
    onExport,
    onPrint,
    onPresent,
    empty,
    onRename,
  ]);
}
