"use client";

/// ノート本文エディタ（Task 11P.3・TipTap + y-prosemirror）。
///
/// - 真実は Yjs（Collaboration が field "default" に束縛・undo も Yjs 側）。
/// - リモートカーソル/プレゼンスは CollaborationCaret（awareness）。
/// - viewer は editable=false（強制はサーバ側: update 不受理・定期再チェック）。

import Collaboration from "@tiptap/extension-collaboration";
import CollaborationCaret from "@tiptap/extension-collaboration-caret";
import Link from "@tiptap/extension-link";
import Placeholder from "@tiptap/extension-placeholder";
import { Table } from "@tiptap/extension-table";
import { TableCell } from "@tiptap/extension-table-cell";
import { TableHeader } from "@tiptap/extension-table-header";
import { TableRow } from "@tiptap/extension-table-row";
import { TaskItem } from "@tiptap/extension-task-item";
import { TaskList } from "@tiptap/extension-task-list";
import { EditorContent, useEditor, type Editor } from "@tiptap/react";
import StarterKit from "@tiptap/starter-kit";
import { Check, Sparkles, X } from "lucide-react";
import * as React from "react";

import { Button } from "@/components/ui/button";
import type { CollabProvider } from "@/lib/collab";
import { cn } from "@/lib/utils";
import { AiDeletionMark, AiSuggestionMark, countSuggestions } from "./ai-suggestion-mark";
import { ShikiEmbed } from "./embed/shiki-embed-node";
import { LivePreview } from "./live-preview";
import { MarkdownClipboard } from "./markdown-clipboard";
import { NoteHeading } from "./note-heading";
import { createSlashCommand, type SlashItem } from "./slash-command";
import {
  NOTE_BODY_A11Y_ATTRIBUTES,
  NOTE_PROSE_CLASS,
  NoteBubbleMenu,
  NoteToolbar,
  readNoteSelection,
} from "./note-toolbar";
import { YuiCodeBlock } from "./yui-code-block";

/// 参加者カーソルの配色（design token に寄せた識別しやすい 8 色）。
export const PRESENCE_COLORS = [
  "#2563eb",
  "#db2777",
  "#16a34a",
  "#ea580c",
  "#7c3aed",
  "#0891b2",
  "#ca8a04",
  "#dc2626",
];

/// ユーザー id から安定した色を選ぶ（同一ユーザーは常に同色）。
export function presenceColor(userId: string): string {
  let hash = 0;
  for (const ch of userId) hash = (hash * 31 + ch.charCodeAt(0)) >>> 0;
  return PRESENCE_COLORS[hash % PRESENCE_COLORS.length];
}

export interface NoteEditorProps {
  provider: CollabProvider;
  editable: boolean;
  user: { id: string; name: string };
  /// スラッシュメニューへ追加する項目（11P.5 の AI アクション・11P.6 の埋め込み）。
  extraSlashItems?: () => SlashItem[];
  /// 選択の変化（Task 11.10）。選択が空なら null。アシスタントパネルが選択を自動挿入する。
  onSelectionChange?: (selection: { text: string; headingPath: string[] } | null) => void;
  /// エディタ生成/破棄の通知（#334・エクスポートで md 直列化に使う）。
  onEditorReady?: (editor: Editor | null) => void;
}

export function NoteEditor({
  provider,
  editable,
  user,
  extraSlashItems,
  onSelectionChange,
  onEditorReady,
}: NoteEditorProps) {
  const extensions = React.useMemo(
    () => [
      StarterKit.configure({
        // 履歴は Yjs（Collaboration）が持つ（ローカル履歴と二重管理しない）。
        undoRedo: false,
        link: false,
        // コードブロックは ```ui（Yui）を図として描く版に差し替える（保存形式は同じ codeBlock）。
        codeBlock: false,
        heading: false,
      }),
      YuiCodeBlock,
      NoteHeading,
      Link.configure({
        openOnClick: false,
        autolink: true,
        // javascript: 等のスキームを拒否（安全側の既定を明示）。
        protocols: ["http", "https", "mailto"],
      }),
      // 表は横スクロールの箱（tableWrapper）で包む（スマホで本文幅からはみ出さない）。
      Table.configure({ resizable: false, renderWrapper: true }),
      TableRow,
      TableHeader,
      TableCell,
      TaskList,
      TaskItem.configure({ nested: true }),
      Placeholder.configure({
        placeholder: "入力するか、「/」でコマンドを呼び出す…",
      }),
      // AI 提案マーク（document.edit suggest モード・Task 11P.4・消す側は #886）。
      AiSuggestionMark,
      AiDeletionMark,
      // 埋め込みブロック（Task 11P.6・3 種のみ・生 HTML 不可）。
      ShikiEmbed,
      // Markdown ネイティブ化（issue #297）: コピー→md／素 md ペースト→ブロック変換。
      MarkdownClipboard,
      // フォーカス行の記法可視化（issue #297・表示専用で collab セーフ）。
      LivePreview,
      Collaboration.configure({ document: provider.doc, field: "default" }),
      CollaborationCaret.configure({
        provider,
        user: { name: user.name, color: presenceColor(user.id) },
      }),
      createSlashCommand(extraSlashItems ?? (() => [])),
    ],
    // provider/user は同一ノートのライフサイクルで不変（ページが key で再マウントする）。
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [provider],
  );

  // 閲覧専用かどうかを本文の aria-readonly に写す。attributes は ProseMirror が状態の更新
  // （setEditable を含む）のたびに呼び直すので、最新の editable を ref で読む。
  const editableRef = React.useRef(editable);
  const editor = useEditor(
    {
      extensions,
      editable,
      // SSR ハイドレーション不整合を避ける（Yjs 内容はクライアントでのみ確定する）。
      immediatelyRender: false,
      editorProps: {
        attributes: () => ({
          class: NOTE_PROSE_CLASS,
          "data-testid": "note-editor",
          ...NOTE_BODY_A11Y_ATTRIBUTES,
          "aria-readonly": editableRef.current ? "false" : "true",
        }),
      },
    },
    [extensions],
  );

  React.useEffect(() => {
    editableRef.current = editable;
    editor?.setEditable(editable);
  }, [editor, editable]);

  // E2E 検証用にエディタインスタンスを公開する（本番動作には影響しない）。
  React.useEffect(() => {
    if (!editor) return;
    (window as unknown as { __shikiNoteEditor?: Editor }).__shikiNoteEditor = editor;
    return () => {
      delete (window as unknown as { __shikiNoteEditor?: Editor }).__shikiNoteEditor;
    };
  }, [editor]);

  // エクスポート（#334）用にエディタインスタンスを親へ渡す（生成/破棄で通知）。
  React.useEffect(() => {
    onEditorReady?.(editor ?? null);
    return () => onEditorReady?.(null);
  }, [editor, onEditorReady]);

  // 選択の変化を親へ通知する（アシスタントパネルが開いていれば選択を自動挿入する）。
  React.useEffect(() => {
    if (!editor || !onSelectionChange) return;
    const emit = () => onSelectionChange(readNoteSelection(editor));
    editor.on("selectionUpdate", emit);
    return () => {
      editor.off("selectionUpdate", emit);
    };
  }, [editor, onSelectionChange]);

  return (
    <div className="note-editor-root flex min-h-[50vh] flex-col">
      {editor && editable ? <NoteToolbar editor={editor} /> : null}
      {editor && editable ? <NoteBubbleMenu editor={editor} /> : null}
      {editor && editable && <SuggestionReviewBar editor={editor} />}
      <EditorContent editor={editor} />
    </div>
  );
}

/// AI 提案（suggest モード）が文書内にある間だけ表示する承認/棄却バー。
function SuggestionReviewBar({ editor }: { editor: Editor }) {
  const [count, setCount] = React.useState(0);

  React.useEffect(() => {
    const update = () => {
      const { aiSuggestion, aiDeletion } = editor.schema.marks;
      // 入れる提案・消す提案のどちらかがあればバーを出す。
      const types = [aiSuggestion, aiDeletion].filter((t) => t !== undefined);
      setCount(types.length === 0 ? 0 : countSuggestions(editor.state.doc, types));
    };
    update();
    editor.on("transaction", update);
    return () => {
      editor.off("transaction", update);
    };
  }, [editor]);

  if (count === 0) return null;
  return (
    <div
      className={cn(
        // PC: ツールバー（sticky top-0・約 45px）の直下に張り付く（裏に隠れない）。
        "sticky top-12 z-10 mb-3 flex items-center gap-3 rounded-lg border border-primary/30 bg-[color-mix(in_oklab,var(--primary)_5%,var(--card))] px-3 py-2 text-sm shadow-sm",
        // スマホ: 上はツールバーが張り付くので、本文の下端（シート・セーフエリアの上）に固定する。
        "max-md:bottom-[max(0.5rem,env(safe-area-inset-bottom))] max-md:top-auto max-md:order-last max-md:mb-0 max-md:mt-4 max-md:gap-2 max-md:shadow-lg",
      )}
      data-testid="note-suggestion-bar"
    >
      <Sparkles className="size-4 text-primary" aria-hidden />
      <span className="min-w-0 flex-1 font-medium max-md:text-[13px]">AI からの提案があります</span>
      <Button
        type="button"
        size="sm"
        variant="ghost"
        onClick={() => editor.chain().focus().rejectAllSuggestions().run()}
        data-testid="note-reject-suggestions"
      >
        <X className="mr-1 size-4" />
        棄却
      </Button>
      <Button
        type="button"
        size="sm"
        onClick={() => editor.chain().focus().acceptAllSuggestions().run()}
        data-testid="note-accept-suggestions"
      >
        <Check className="mr-1 size-4" />
        承認
      </Button>
    </div>
  );
}
