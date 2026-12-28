"use client";

import * as React from "react";
import {
  ArrowUp,
  Bot,
  HardDrive,
  Loader2,
  Minimize2,
  Paperclip,
  Sparkles,
  Square,
  TextSelect,
  X,
} from "lucide-react";

import { cn } from "@/lib/utils";
import { usePdfAttachments, usePdfAttachmentTarget, takePdfAttachments } from "@/lib/pdf-attachment-handoff";
import { uploadNewFile, type NodeResponse } from "@/lib/storage";
import type { Attachment, AutonomousMode, WorkspaceChoice } from "@/lib/chat-api";
import { useComposerDraftEdits } from "@/lib/composer-insert";
import { HOME_SCOPE, useModelChoice } from "@/lib/model-choice";
import { selectableTool, useToolChoice } from "@/lib/tool-choice";
import { previewKind } from "@/lib/file-preview";
import {
  readScoped,
  removeScoped,
  storageScopeGeneration,
  subscribeStorageScope,
  useStorageScopeReady,
  writeScoped,
} from "@/lib/user-storage";
import { useMediaQuery } from "@/hooks/use-media-query";
import { ApprovalModeSelect, approvalModeDef } from "./approval-mode-select";
import { AttachmentThumb, isImageAttachment } from "./attachment-thumb";
import { ComposerModeButton } from "./composer-mode";
import { PlusMenu } from "./composer-plus-menu";
import { ComposerTokens, TOKEN_GAP, type ComposerToken } from "./composer-tokens";
import { ModelButton } from "./model-picker";
import {
  clearPendingSelection,
  selectionKindLabel,
  takePendingSelection,
  usePendingSelection,
  type SelectionContext,
} from "@/lib/selection-context";
import { FolderPicker } from "@/components/artifacts/folder-picker";
import { PromptInput, PromptInputTextarea } from "@/components/prompt-kit/prompt-input";
import dynamic from "next/dynamic";
import {
  SlashCommandMenu,
  slashOptionId,
  SLASH_LISTBOX_ID,
} from "./slash-command-menu";
import {
  commandLabel,
  composeText,
  fetchSkillCatalog,
  matchSuggestions,
  resolveTypedCommand,
  toSuggestions,
  type ActiveCommand,
  type SlashSuggestion,
} from "@/lib/slash-command";
import { toast } from "@/components/ui/use-toast";
import { usePreferences } from "@/lib/preferences";
import { useModKeyLabel } from "@/hooks/use-mod-key";
import { useInteractedOutside } from "@/hooks/use-interacted-outside";
import { DrivePicker } from "./drive-picker";

/// Markdown の入力欄（TipTap）は重いので、出すときに読み込む（テキストの設定では読み込まない）。
/// 読み込む間は入力欄と同じ高さの枠を置き、レイアウトを跳ねさせない。
const PromptInputEditor = dynamic(
  () => import("@/components/prompt-kit/prompt-input-editor").then((m) => m.PromptInputEditor),
  { ssr: false, loading: () => <div aria-hidden className="min-h-10 md:min-h-[44px]" /> },
);

/// 小さな × の押せる範囲を、見た目を変えずに周囲へ広げる（指で外せるように）。
const HIT_AREA = "relative after:absolute after:-inset-2";

/// アップロード中のファイル。画像なら端末のファイルから作った object URL を持つ。
type Uploading = { name: string; fraction: number; preview?: string };
/// 入力欄の添付。端末から選んだ画像は、アップロード後も object URL でサムネイルを出す（送信時に外す）。
type ComposerAttachment = Attachment & { preview?: string };

/// 「スキルを検索」の 1 行目（`/` と検索語）を外した残り＝書きかけの本文。
function dropSearchLine(v: string): string {
  const nl = v.indexOf("\n");
  return nl < 0 ? "" : v.slice(nl + 1).replace(/^\n+/, "");
}

/// 補完候補を確定済みコマンドへ写す。
function toActiveCommand(s: SlashSuggestion): ActiveCommand {
  return {
    token: s.token,
    command: s.command,
    args: s.args,
    skillName: s.skillName,
    skillId: s.skillId,
    skillVersion: s.skillVersion,
    hint: s.hint,
    ...(s.builtin ? { builtin: s.builtin } : {}),
  };
}

/// 書きかけの保存を待つ時間（打鍵が止まってから書く）。
const DRAFT_SAVE_DELAY_MS = 400;
/// 保存する書きかけの上限（文字数）。超える本文は保存しない（Web Storage の容量を食い潰さない）。
const DRAFT_MAX_CHARS = 100_000;

/// 書きかけを保存する。空・上限超過は保存値を消す（古い書きかけを後で戻さないため）。
/// `generation` は復元したときの世代。その後にログアウトがあれば書かない（次の人のキーへ移さない）。
function saveDraft(key: string, value: string, generation: number): void {
  if (generation !== storageScopeGeneration()) return;
  try {
    if (value && value.length <= DRAFT_MAX_CHARS) writeScoped(key, value);
    else removeScoped(key);
  } catch {
    /* 容量超過・プライベートモード等は保存しない（入力はそのまま続けられる） */
  }
}

/// チャット入力。ローカル/ドライブからの添付、送信を担う。
/// 添付ファイルはアップロード後に自動でベクトル化され、doc_search の対象になる。
///
/// レイアウトは 1 つの DOM をグリッドで組み替える（PC とスマホでメニューや状態を二重に持たない）:
/// - PC・スマホとも 2 段: 入力欄の下に操作の段（左に +〔PC はエージェントモード・ワークスペース・
///   承認モードも〕、右にモデル ／〔スマホは実行モード〕／ 送信）。ChatGPT の入力欄と同じ並び（#768）。
/// - 選んだツールとスキル（スラッシュコマンド）は、本文の先頭に入る語として見せる（composer-tokens）。
/// - モデルは送信の左に常に出す（既定は「Auto」）。
///
/// 会話のトークンごとに親が再描画されても描き直さないよう memo する（入力中の状態は自前で持つ）。
export const Composer = React.memo(function Composer(props: React.ComponentProps<typeof ScopedComposer>) {
  const generation = React.useSyncExternalStore(subscribeStorageScope, storageScopeGeneration, () => 0);
  return <ScopedComposer key={generation} {...props} />;
});

const ScopedComposer = React.memo(function ScopedComposer({
  onSubmit,
  onStop,
  placeholder,
  autoFocus = false,
  disabled = false,
  streaming = false,
  autonomous = false,
  onAutonomousChange,
  workspace = null,
  onWorkspaceChange,
  approvalMode = null,
  onApprovalModeChange,
  bypassAllowed = true,
  threadId,
  scope,
  draftKey,
  onHasInputChange,
  restoreOnError = false,
  onBuiltinCommand,
  className,
}: {
  onSubmit: (
    text: string,
    attachments: Attachment[],
    /// エディタの選択コンテキスト（選択→AI 指示・Task 11.10。無ければ undefined）。
    context?: SelectionContext,
    /// 確定中のスラッシュコマンド（#387）。呼び出し側が skill のピンとモードを整える。
    command?: ActiveCommand,
  ) => void | Promise<void>;
  /// 指定すると、`onSubmit` が返した Promise が reject したときに送った入力（本文・添付・コマンド）を
  /// 入力欄へ戻す（送れなかった発話を打ち直させない）。
  restoreOnError?: boolean;
  /// 組み込みのスラッシュコマンド（`/compact` など）を受ける。指定したときだけ候補に出す
  /// （スレッドの中の入力欄だけが渡す）。送信すると発話ではなくこれを呼ぶ。
  onBuiltinCommand?: (name: string) => void;
  /// 生成中に停止する（指定時は送信ボタンが停止ボタンに変わる）。
  onStop?: () => void;
  placeholder?: string;
  autoFocus?: boolean;
  /// 入力自体を不可にするハード無効化（生成中とは別。生成中も入力にフォーカス・タイプできる）。
  disabled?: boolean;
  /// 生成中フラグ。入力は可能なまま、送信はできず停止ボタンを出す。
  streaming?: boolean;
  /// エージェントモード（既定 OFF＝通常チャット。ON＝ワークスペース＋計画＋承認の長ホライズン）。
  /// 通常チャットでもモデルはツールを裁量発火する（issue #102）ため「自動」トグルは無い。
  autonomous?: boolean;
  /// エージェントモードのトグル（未指定ならトグル UI を出さない）。
  onAutonomousChange?: (v: boolean) => void;
  /// エージェントモードのワークスペース作成場所（未選択は Drive 直下）。
  workspace?: WorkspaceChoice | null;
  /// ワークスペース選択のハンドラ（未指定ならチップを出さない）。
  onWorkspaceChange?: (w: WorkspaceChoice | null) => void;
  /// 自律 run の承認モード（承認必須/オート/全自動・#350）。null は未ロード（セレクタ非表示）。
  approvalMode?: AutonomousMode | null;
  /// 承認モード変更のハンドラ（未指定ならセレクタを出さない）。生成中も切替可（実行中トグル）。
  onApprovalModeChange?: (m: AutonomousMode) => void;
  /// org 管理者ポリシで bypass（全自動）を選べるか（false なら選択肢を無効化・#350）。
  bypassAllowed?: boolean;
  /// スレッド内のコンポーザなら thread id。カタログにスレッドのピンを統合するのに使う
  /// （モデルが見ている集合と補完候補を一致させる・#387）。ホームでは未指定。
  threadId?: string;
  /// モデル・ツールの選択の保存先。未指定ならスレッド（無ければホーム）。まだスレッドの無い
  /// 入力欄（文書のアシスタントパネル等）がホームの選択を共有しないように分ける。
  scope?: string;
  /// 指定すると、書きかけの本文をユーザー単位で保存し、次にこの入力欄を開いたときに戻す
  /// （ホームの新規チャット: 入力 → 別画面 → 戻ると続きから書ける）。送信で消える。
  draftKey?: string;
  /// 送れる入力（本文・確定済みのコマンド・添付）があるかが変わったときに呼ぶ
  /// （入力途中かどうかを親が知る必要があるとき）。
  onHasInputChange?: (hasInput: boolean) => void;
  className?: string;
}) {
  const [value, setValue] = React.useState("");
  const [attachments, setAttachments] = React.useState<ComposerAttachment[]>([]);
  const attachmentTarget = usePdfAttachmentTarget(scope ?? threadId ?? HOME_SCOPE);
  const pdfFiles = usePdfAttachments(attachmentTarget);
  React.useEffect(() => {
    if (!pdfFiles) return;
    const files = takePdfAttachments(pdfFiles.target);
    setAttachments((prev) => [...prev, ...files.filter((f) => !prev.some((p) => p.node_id === f.node_id))]);
  }, [pdfFiles]);
  const [uploading, setUploading] = React.useState<Uploading | null>(null);
  const attachmentsRef = React.useRef(attachments);
  attachmentsRef.current = attachments;
  // 作った object URL。画面を離れたら、アップロード中のものも含めて手放す。
  const previewUrls = React.useRef(new Set<string>());
  React.useEffect(() => {
    const urls = previewUrls.current;
    return () => {
      urls.forEach((u) => URL.revokeObjectURL(u));
      urls.clear();
    };
  }, []);
  const revokePreview = (url?: string) => {
    if (!url) return;
    URL.revokeObjectURL(url);
    previewUrls.current.delete(url);
  };
  const [menuOpen, setMenuOpen] = React.useState(false);
  const desktop = useMediaQuery("(min-width: 768px)");
  const modelScope = scope ?? threadId ?? HOME_SCOPE;
  // スマホでモデルを選んでいない（Auto・組織の既定の）ときは、入力欄にモデルを出さずに 1 行の
  // バーにする（「＋」のシートから選ぶ）。PC は常に 2 段。初回描画とずれないよう切替は max-md: で行う。
  const [modelChoice] = useModelChoice(modelScope);
  const oneLine = modelChoice === null;
  const [modelOpen, setModelOpen] = React.useState(false);
  // この発話に使うツール（#734）。送信時に会話側が読み出して空に戻す。
  const toolChoice = useToolChoice(modelScope);
  // 送信キー（ユーザー設定・#952）。Ctrl/⌘+Enter にしていれば Enter は改行。
  const preferences = usePreferences();
  const { submit_key: submitKey } = preferences.prefs;
  // 入力欄の書き方（ユーザー設定）。設定を読む前は既定（Markdown）で出し、打てない時間を作らない。
  // 読めた設定と違えば、本文が空のときだけ切り替える（書きかけを Markdown のエスケープ付きのまま
  // textarea へ移さない。空になったとき＝送信後に切り替わる）。
  const desiredFormat = preferences.loaded ? preferences.prefs.input_format : "markdown";
  const [inputFormat, setInputFormat] = React.useState(desiredFormat);
  const modKey = useModKeyLabel();
  const [pickerOpen, setPickerOpen] = React.useState(false);
  const [wsPickerOpen, setWsPickerOpen] = React.useState(false);
  const fileInputRef = React.useRef<HTMLInputElement | null>(null);

  // 書きかけの保存と復元（draftKey 指定時）。保存先はユーザー単位（ログアウトで消える・#817）
  // なので、ユーザーが確定してから読む。保存は復元の後から（復元前の空で保存値を消さない）。
  const scopeReady = useStorageScopeReady();
  const [draftRestored, setDraftRestored] = React.useState(false);
  // 復元したときの世代。ログアウト（他タブを含む）で世代が進んだら、前の人の書きかけを
  // 入力欄から捨て、次の人のキーへ書かない（#817）。
  const draftGeneration = React.useRef(0);
  React.useEffect(() => {
    if (!draftKey) return;
    return subscribeStorageScope(() => {
      if (storageScopeGeneration() === draftGeneration.current) return;
      setValue("");
      setDraftRestored(false);
    });
  }, [draftKey]);
  React.useEffect(() => {
    if (!draftKey || !scopeReady || draftRestored) return;
    draftGeneration.current = storageScopeGeneration();
    const saved = readScoped(draftKey);
    // 確定を待つ間に打ち始めていたら、そちらを優先する（復元の完了で保存される）。
    if (saved) setValue((v) => v || saved);
    setDraftRestored(true);
  }, [draftKey, scopeReady, draftRestored]);
  // 保存は打鍵ごとではなく、手が止まってからまとめて書く（長文の貼り付け後も入力を重くしない）。
  // 画面を離れる（アンマウント・リロードやタブを閉じる）ときは待たずに書く（直後に離れても取りこぼさない）。
  React.useEffect(() => {
    if (desiredFormat !== inputFormat && value === "") setInputFormat(desiredFormat);
  }, [desiredFormat, inputFormat, value]);
  // "inserted" は `/` 行をこちらで入れた（やめる・選ばずに送るときは外す）、"typed" は既に `/` で
  // 始まっていた本文をそのまま検索語にした（外さない）。
  const [searchingSkill, setSearchingSkill] = React.useState<false | "inserted" | "typed">(false);
  // 書きかけとして保存するのは本文だけ（「スキルを検索」で入れた `/` 行は保存しない。復元後は
  // 検索中の状態が無いので、残すと `/` 行が本文として送られる）。
  const draftValue = searchingSkill === "inserted" ? dropSearchLine(value) : value;
  const latestValue = React.useRef(draftValue);
  // コミットした値だけを持つ（破棄されたレンダーの値を保存しない）。保存の effect より先に置く。
  React.useEffect(() => {
    latestValue.current = draftValue;
  }, [draftValue]);
  React.useEffect(() => {
    if (!draftKey || !draftRestored) return;
    const generation = draftGeneration.current;
    const t = window.setTimeout(() => saveDraft(draftKey, draftValue, generation), DRAFT_SAVE_DELAY_MS);
    return () => window.clearTimeout(t);
  }, [draftKey, draftRestored, draftValue]);
  React.useEffect(() => {
    if (!draftKey || !draftRestored) return;
    const generation = draftGeneration.current;
    const flush = () => saveDraft(draftKey, latestValue.current, generation);
    window.addEventListener("pagehide", flush);
    return () => {
      window.removeEventListener("pagehide", flush);
      flush();
    };
  }, [draftKey, draftRestored]);

  // スラッシュコマンド（#387）。候補はカタログ（モデルが見ているものと同一）由来。
  const [suggestions, setSuggestions] = React.useState<SlashSuggestion[]>([]);
  // カタログの取り直しを受け手の有無の変化で起こさない（受け手は毎レンダー作り直されうる）。
  const onBuiltinCommandRef = React.useRef(onBuiltinCommand);
  onBuiltinCommandRef.current = onBuiltinCommand;
  const [command, setCommand] = React.useState<ActiveCommand | null>(null);
  const [slashIndex, setSlashIndex] = React.useState(0);
  const [slashDismissed, setSlashDismissed] = React.useState(false);

  // コマンドを確定すると本文は空になるので、本文だけでなくコマンド・添付（アップロード中を含む）も
  // 入力として数える。
  const hasInput =
    uploading !== null || value.trim().length > 0 || command !== null || attachments.length > 0;
  React.useEffect(() => {
    onHasInputChange?.(hasInput);
  }, [onHasInputChange, hasInput]);

  React.useEffect(() => {
    let active = true;
    // カタログが引けない環境（chat 無効等）でもコンポーザは壊さない＝候補ゼロで動く。
    fetchSkillCatalog(threadId)
      // 組み込みコマンドは受け手（`onBuiltinCommand`）があるときだけ候補に出す（呼べない候補を出さない）。
      .then(
        ({ skills, builtins }) =>
          active && setSuggestions(toSuggestions(skills, onBuiltinCommandRef.current ? builtins : [])),
      )
      .catch(() => active && setSuggestions([]));
    return () => {
      active = false;
    };
  }, [threadId]);

  // 「スキルを検索」で開いた補完の最中か。確定済みのピルがあっても補完を出し、選べば差し替え、
  // やめればピルはそのまま残る（検索を始めただけで選んでいたスキルを失わない）。
  React.useEffect(() => {
    if (searchingSkill && !value.startsWith("/")) setSearchingSkill(false);
  }, [searchingSkill, value]);
  // 確定済みコマンドがある間は補完を出さない（ピルが既に状態を示している）。
  const slashHits =
    (command && !searchingSkill) || slashDismissed
      ? null
      : matchSuggestions(value, suggestions, searchingSkill !== false);
  const slashOpen = (slashHits?.length ?? 0) > 0;
  const activeSlash = slashOpen ? slashHits![Math.min(slashIndex, slashHits!.length - 1)] : null;

  // エディタの選択コンテキスト（選択→AI 指示・Task 11.10）。チップ表示し送信時に消費する。
  const selection = usePendingSelection(attachmentTarget);

  // コマンド確定後は本文が空でも送れる（コマンド自体が指示になる）。
  // 生成中でも送信できる（サーバが 1 スレッド 1 本ずつ直列化し、順番待ちとして受け付ける）。
  // 「返答を待たないと次を書けない」体験を作らないための土台。
  const canSend = (value.trim().length > 0 || command !== null) && !disabled && !uploading;

  const inputWrapRef = React.useRef<HTMLDivElement | null>(null);
  const [focusFirstLineKey, setFocusFirstLineKey] = React.useState(0);

  // 画面の部品（地図の「この範囲で聞く」）が書きかけを書き換える。続きを打てるよう、本文の末尾へカーソルを置く。
  useComposerDraftEdits(modelScope, (edit) => {
    setValue(edit);
    requestAnimationFrame(() => {
      const el = inputWrapRef.current?.querySelector<HTMLElement>('[aria-label="メッセージを入力"]');
      if (!el) return;
      el.focus();
      if (el instanceof HTMLTextAreaElement) el.setSelectionRange(el.value.length, el.value.length);
      else {
        window.getSelection()?.selectAllChildren(el);
        window.getSelection()?.collapseToEnd();
      }
    });
  });

  const pickSuggestion = (s: SlashSuggestion) => {
    setCommand(toActiveCommand(s));
    // コマンド部分（1 行目）は入力欄から取り除き、以降はピルが持つ。2 行目以降は
    // 「スキルを検索」の前に書いていた本文なので残す。
    const nl = value.indexOf("\n");
    setValue(value.startsWith("/") && nl >= 0 ? value.slice(nl + 1).replace(/^\n+/, "") : "");
    setSlashIndex(0);
    setSearchingSkill(false);
  };

  /// 「スキルを検索」: 入力欄の先頭に `/` を入れて補完を開き、続けて打てば絞り込める状態にする
  /// （探す手段を `/` の補完 1 つに揃える）。書きかけの本文は 2 行目以降に**見えたまま**残す
  /// （別に退避すると、選ばずに送る・画面を離れる経路で本文を失う）。補完は 1 行目だけで絞る。
  const startSkillSearch = () => {
    const body = value.trim() ? value : "";
    // 検索中に押し直したら状態を保つ（入れた `/` 行を本文扱いにしない）。
    setSearchingSkill((cur) => cur || (body.startsWith("/") ? "typed" : "inserted"));
    setSlashDismissed(false);
    setSlashIndex(0);
    // 既に `/` で始まっている（検索中・打ちかけのコマンド）なら行を足さず、その 1 行目で探す
    // （足すと、選んだあとに古い `/…` 行が本文の先頭に上がってコマンドとして送られる）。
    // 空行で区切る（Markdown 入力では単独の改行が同じ段落内の改行になり、`/` と本文が 1 行目に混ざる）。
    if (!searchingSkill && !body.startsWith("/")) setValue(body ? `/\n\n${body}` : "/");
    // キャレットを `/` の行の末尾へ置く。Markdown 入力はエディタが本文の置き換えの後に行う
    // （`focusFirstLineKey`）。textarea は値がコミットされてから選択範囲を直す。
    setFocusFirstLineKey((k) => k + 1);
    if (inputFormat !== "markdown") {
      requestAnimationFrame(() => {
        const el = inputWrapRef.current?.querySelector<HTMLElement>('[aria-label="メッセージを入力"]');
        if (!(el instanceof HTMLTextAreaElement)) return;
        el.focus({ preventScroll: true });
        const end = el.value.indexOf("\n");
        const pos = end < 0 ? el.value.length : end;
        el.setSelectionRange(pos, pos);
      });
    }
  };

  const submit = () => {
    if (disabled || uploading) return;
    // 組み込みコマンド（`/compact` など）は発話として送らず、アプリの操作を呼ぶ。
    const typedBuiltin = command ? null : resolveTypedCommand(value, suggestions);
    const builtin = command?.builtin ?? typedBuiltin?.suggestion.builtin;
    if (builtin && onBuiltinCommand) {
      onBuiltinCommand(builtin);
      setValue("");
      setCommand(null);
      setSlashDismissed(false);
      return;
    }
    // 補完で確定していなくても、既知のコマンドが直接打たれていれば拾う（#387・Codex P2）。
    // 拾わないと skill のピン処理を通らず、コマンドがただのテキストとして流れる。
    // 「スキルを検索」の途中で（選ばずに）送るときは、入れた `/` 行を本文に含めない。
    const current = searchingSkill === "inserted" ? dropSearchLine(value) : value;
    const typed = command || searchingSkill === "inserted" ? null : resolveTypedCommand(current, suggestions);
    const active = command ?? (typed ? toActiveCommand(typed.suggestion) : null);
    const body = typed ? typed.rest : current;
    const text = composeText(active, body);
    if (!text) return;
    // 送るのは node と名前だけ（サムネイルの object URL は入力欄の中だけで使い、送ったら手放す）。
    const sentAttachments = attachments.map(({ node_id, name }) => ({ node_id, name }));
    const result = onSubmit(text, sentAttachments, takePendingSelection(attachmentTarget) ?? undefined, active ?? undefined);
    setValue("");
    attachments.forEach((a) => revokePreview(a.preview));
    setAttachments([]);
    setCommand(null);
    setSlashDismissed(false);
    if (restoreOnError && result) {
      result.catch(() => {
        // 失敗を待つ間に打ち直していたら、そちらを優先する。
        setValue((v) => v || body);
        setAttachments((a) => (a.length > 0 ? a : sentAttachments));
        setCommand((c) => c ?? active);
      });
    }
  };

  /// 入力欄のキー（textarea と Markdown 入力で共通）。`atStart` はカーソルが本文の先頭で選択が無いか。
  const onKeyDown = (e: KeyboardEvent, atStart: boolean) => {
    // 本文の先頭での Backspace は、見えている最後の語を外す（ChatGPT と同じ操作感）。
    const last = tokens[tokens.length - 1];
    if (last && e.key === "Backspace" && !e.isComposing && e.keyCode !== 229 && atStart) {
      e.preventDefault();
      last.onRemove();
      return;
    }
    if (!slashOpen) {
      // 「スキルを検索」で一致が無いまま Esc: 入れた `/` 行を外して本文に戻す。
      if (e.key === "Escape" && searchingSkill === "inserted") {
        e.preventDefault();
        setValue(dropSearchLine(value));
        setSearchingSkill(false);
        return;
      }
      // `/` を打ち直したら再び候補を出す。
      if (e.key !== "Escape") setSlashDismissed(false);
      return;
    }
    const len = slashHits!.length;
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setSlashIndex((i) => (i + 1) % len);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSlashIndex((i) => (i - 1 + len) % len);
    } else if (
      (e.key === "Enter" && !e.isComposing && e.keyCode !== 229) ||
      e.key === "Tab"
    ) {
      e.preventDefault();
      if (activeSlash) pickSuggestion(activeSlash);
    } else if (e.key === "Escape") {
      e.preventDefault();
      if (searchingSkill) {
        // 検索をやめる: 入れた `/` 行を外して本文だけに戻す（ピルはそのまま）。
        if (searchingSkill === "inserted") setValue(dropSearchLine(value));
        // 自分で打った `/…` を検索語にしていたときは本文を残し、補完だけを閉じる。
        else setSlashDismissed(true);
        setSearchingSkill(false);
        return;
      }
      setSlashDismissed(true);
    }
  };

  const addAttachment = (node: NodeResponse, preview?: string) => {
    if (attachmentsRef.current.some((a) => a.node_id === node.id)) {
      revokePreview(preview);
      return;
    }
    setAttachments((prev) => [...prev, { node_id: node.id, name: node.name, preview }]);
  };

  const removeAttachment = (a: ComposerAttachment) => {
    revokePreview(a.preview);
    setAttachments((prev) => prev.filter((x) => x.node_id !== a.node_id));
  };

  const onPickLocal = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file) return;
    const startedAt = storageScopeGeneration();
    // スマホの「+」のシートはファイルを選ぶまで開いておき、選んだら閉じる。
    setMenuOpen(false);
    // 画像はアップロードを待たずに、端末のファイルからサムネイルを出す。
    let preview: string | undefined;
    if (previewKind({ name: file.name }) === "image") {
      preview = URL.createObjectURL(file);
      previewUrls.current.add(preview);
    }
    setUploading({ name: file.name, fraction: 0, preview });
    try {
      // 同じ名前があれば連番名で置く（同じ写真をもう一度添付すると 409 で失敗していた・#880）。
      const node = await uploadNewFile({
        file,
        onProgress: (fraction) => setUploading({ name: file.name, fraction, preview }),
      });
      if (startedAt !== storageScopeGeneration()) { revokePreview(preview); return; }
      addAttachment(node, preview);
      toast({ description: `${node.name} をアップロードしました（自動でベクトル化されます）` });
    } catch {
      revokePreview(preview);
      if (startedAt === storageScopeGeneration()) toast({ description: `${file.name} のアップロードに失敗しました` });
    } finally {
      setUploading(null);
    }
  };


  // プレースホルダで「いま何に頼むか」を伝える（スマホは状態を出すボタンが小さいので特に）。
  // 1 行のバーに収まる長さにする（折り返すと入力欄が 2 行に伸びる）。
  const approvalLabel =
    autonomous && approvalMode ? approvalModeDef(approvalMode).label : null;
  const effectivePlaceholder = command
    ? command.builtin
      ? // 組み込みコマンドは本文を使わない（送ると操作を呼ぶだけ）。
        `送信すると${command.skillName}します`
      : (command.hint ?? `${commandLabel(command)} に依頼`)
    : onAutonomousChange && autonomous
      ? desktop
        ? `エージェントに依頼${approvalLabel ? `（${approvalLabel}）` : ""}`
        : `エージェント${approvalLabel ? `・${approvalLabel}` : "に依頼"}`
      : (placeholder ?? (desktop ? "何でも尋ねて、社内文書も検索" : "Shiki に質問・依頼"));

  // 本文の先頭に入る語（選んだスキル・ツール）。押すか、本文の先頭で Backspace を押すと外れる。
  const tokens: ComposerToken[] = [];
  if (command) {
    tokens.push({
      key: "command",
      label: commandLabel(command),
      icon: command.builtin ? Minimize2 : Sparkles,
      removeLabel: "コマンドを外す",
      onRemove: () => setCommand(null),
      testId: "slash-command-pill",
    });
  }
  for (const name of toolChoice.tools) {
    const tool = selectableTool(name);
    if (!tool) continue;
    tokens.push({
      key: name,
      label: tool.label,
      icon: tool.icon,
      removeLabel: `${tool.label}を外す`,
      onRemove: () => toolChoice.clear(name),
      testId: "composer-tool-chip",
    });
  }
  const [tokensWidth, setTokensWidth] = React.useState(0);
  const [textScroll, setTextScroll] = React.useState(0);
  // 入力欄（Tiptap）は別チャンクで後から出る。それを待つ間に利用者が入力欄の外で操作を始めたら
  // （会話を開いてすぐ 👎 を押した等）、出てきた入力欄の自動フォーカスでその操作から奪わない。
  const rootRef = React.useRef<HTMLDivElement | null>(null);
  const interactedOutside = useInteractedOutside(rootRef, autoFocus);
  const focusOnMount = autoFocus && !interactedOutside;

  return (
    // @container: 操作の段の並べ方はビューポートではなく**コンポーザ自身の幅**で決める。
    // 文書のアシスタントパネル（PC でも幅 28rem）ではビューポート基準の md: だと PC 用の
    // 横並びになり、エージェントモードとモデル選択が重なる。
    <div ref={rootRef} className={cn("@container flex flex-col gap-2", className)}>
      {/* 選択コンテキストチップ（選択→AI 指示・Task 11.10） */}
      {selection ? (
        <div
          className={cn("flex items-center gap-2 rounded-lg border border-border/60 bg-card/40 px-3 py-1.5 text-xs", selection.kind === "pdf_selection" && "flex-wrap")}
          data-testid="selection-chip"
        >
          <TextSelect className="size-3.5 shrink-0 text-primary" aria-hidden />
          <span className="font-medium">{selectionKindLabel(selection.kind)}</span>
          <span className="min-w-0 flex-1 truncate text-muted-foreground">
            {/* 編集中のスキルは本文が JSON なので、名前だけを見せる（#919）。 */}
            {selection.kind === "skill_draft"
              ? selection.draft_name || "名前未設定"
              : selection.kind === "pdf_selection" ? "" : selection.excerpt.slice(0, 120)}
          </span>
          <button
            type="button"
            onClick={clearPendingSelection}
            aria-label="選択コンテキストを外す"
            className={cn(
              "flex size-5 shrink-0 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground",
              HIT_AREA,
            )}
          >
            <X className="size-3.5" aria-hidden />
          </button>
          {selection.kind === "pdf_selection" && (
            <pre aria-label="添付する PDF の抜粋" tabIndex={0} className="max-h-28 w-full overflow-y-auto whitespace-pre-wrap break-words rounded-md bg-muted/40 p-2 font-sans text-xs leading-relaxed text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
              {selection.excerpt}
            </pre>
          )}
        </div>
      ) : null}
      {/* 添付チップ */}
      {(attachments.length > 0 || uploading) && (
        <div className="flex flex-wrap items-center gap-2.5 px-1 pt-1">
          {attachments.map((a) =>
            isImageAttachment(a) ? (
              <AttachmentThumb
                key={a.node_id}
                nodeId={a.node_id}
                name={a.name}
                src={a.preview}
              >
                <button
                  type="button"
                  onClick={() => removeAttachment(a)}
                  aria-label={`${a.name} の添付を外す`}
                  // 押せる範囲は隣の添付に食い込まない広さにとどめる（並びの間隔 10px）。
                  className="absolute -right-1.5 -top-1.5 flex size-5 items-center justify-center rounded-full border-2 border-background bg-foreground text-background shadow-sm transition-colors after:absolute after:-inset-1 hover:bg-foreground/80"
                >
                  <X className="size-3" strokeWidth={2.5} />
                </button>
              </AttachmentThumb>
            ) : (
              <span
                key={a.node_id}
                className="inline-flex min-w-0 max-w-full items-center gap-1.5 rounded-full border border-border bg-card py-1 pl-2.5 pr-1.5 text-[13px] text-foreground/85"
              >
                <Paperclip className="size-3.5 shrink-0 text-muted-foreground" />
                <span className="min-w-0 max-w-[160px] truncate">{a.name}</span>
                <button
                  type="button"
                  onClick={() => removeAttachment(a)}
                  aria-label={`${a.name} の添付を外す`}
                  className={cn(
                    "flex size-5 shrink-0 items-center justify-center rounded-full text-muted-foreground hover:bg-accent hover:text-foreground",
                    HIT_AREA,
                  )}
                >
                  <X className="size-3.5" />
                </button>
              </span>
            ),
          )}
          {uploading?.preview ? (
            <AttachmentThumb name={uploading.name} src={uploading.preview}>
              <span
                role="status"
                aria-busy="true"
                aria-label={`${uploading.name} をアップロード中`}
                className="absolute inset-0 flex flex-col items-center justify-center gap-0.5 rounded-[inherit] bg-background/45 text-[10px] font-medium tabular-nums text-foreground"
              >
                <Loader2 className="size-4 animate-spin" aria-hidden />
                {/* 進み具合は見た目だけ（変わるたびに読み上げない） */}
                <span aria-hidden>{Math.round(uploading.fraction * 100)}%</span>
              </span>
            </AttachmentThumb>
          ) : uploading ? (
            <span className="inline-flex items-center gap-1.5 rounded-full border border-border bg-card px-2.5 py-1 text-[13px] text-muted-foreground">
              <Loader2 className="size-3.5 animate-spin" />
              <span className="max-w-[160px] truncate">{uploading.name}</span>
              <span>{Math.round(uploading.fraction * 100)}%</span>
            </span>
          ) : null}
        </div>
      )}

      <PromptInput
        value={value}
        onValueChange={setValue}
        onSubmit={submit}
        disabled={disabled}
        isLoading={streaming}
        // スマホは 5 行（16px × 行高 24px ＋ 上下の余白）まで、PC は 200px まで伸ばす。
        maxHeight={desktop ? 200 : 136}
        data-testid="composer"
        className={cn(
          // 本文の上に重ねるので面を少し透かし、背後はぼかす。
          "relative rounded-[26px] border-border bg-card/85 shadow-sm backdrop-blur-xl transition-shadow",
          "focus-within:border-ring/25 focus-within:shadow-md focus-within:ring-4 focus-within:ring-ring/10",
          // 入力欄 → 操作の段 の 2 段（左に +、右にモデルと送信）。左（+・モード）を優先し、
          // 入らないときは右のモデル名を省略して縮める（右の列は最小 0・モデルボタンは min-w-0）。
          "grid grid-cols-[auto_minmax(0,1fr)] items-end gap-x-2 gap-y-1 p-2",
          // スマホで既定のモデルのときは 1 行の丸いバー（+・入力欄・送信）。伸びてもボタンは下端に揃える。
          oneLine && "max-md:grid-cols-[auto_minmax(0,1fr)_auto] max-md:gap-x-1 max-md:p-1.5",
        )}
      >
        {slashOpen ? (
          <SlashCommandMenu
            suggestions={slashHits!}
            activeIndex={Math.min(slashIndex, slashHits!.length - 1)}
            onPick={pickSuggestion}
            onHover={setSlashIndex}
          />
        ) : null}

        {/* 入力欄（DOM では先に置き、Tab の順を見た目の上→下に揃える）。 */}
        <div
          ref={inputWrapRef}
          className={cn(
            "relative col-span-2 col-start-1 row-start-1 min-w-0 overflow-hidden px-1.5 pt-1 md:px-2",
            oneLine && "max-md:col-span-1 max-md:col-start-2 max-md:px-1 max-md:pt-0",
          )}
        >
          {tokens.length > 0 ? (
            // 1 行目の先頭に重ねる（textarea の上の余白・行高と揃える）。
            <ComposerTokens
              tokens={tokens}
              onWidthChange={setTokensWidth}
              scrollTop={textScroll}
              className={cn(
                "left-1.5 top-[calc(0.25rem+0.5rem)] h-6 text-base md:left-2 md:top-1 md:h-[1.625em] md:text-[15px]",
                oneLine && "max-md:left-1 max-md:top-2",
              )}
            />
          ) : null}
          {/* 補完中は combobox として関連付ける（Codex P2）。フォーカスは入力欄に
              残るため、aria-activedescendant が無いとスクリーンリーダーへ選択が伝わらない。
              書き方はユーザー設定（既定は Markdown の WYSIWYG・テキストは従来の textarea）。 */}
          {inputFormat === "markdown" ? (
            <PromptInputEditor
              placeholder={effectivePlaceholder}
              autoFocus={focusOnMount}
              focusFirstLineKey={focusFirstLineKey}
              attributes={{
                "aria-label": "メッセージを入力",
                role: slashOpen ? "combobox" : undefined,
                "aria-expanded": slashOpen ? "true" : undefined,
                "aria-controls": slashOpen ? SLASH_LISTBOX_ID : undefined,
                "aria-autocomplete": slashOpen ? "list" : undefined,
                "aria-activedescendant": slashOpen
                  ? slashOptionId(Math.min(slashIndex, slashHits!.length - 1))
                  : undefined,
              }}
              onKeyDown={(e, { atStart }) => onKeyDown(e, atStart)}
              submitKey={submitKey}
              onScroll={setTextScroll}
              // 先頭の語の幅だけ 1 行目を下げる（続けて打った文字は語の右から、2 行目以降は左端から）。
              firstLineIndent={tokens.length > 0 ? tokensWidth + TOKEN_GAP : undefined}
              className={cn(
                "min-h-10 min-w-0 py-2 text-base leading-6",
                "md:min-h-[44px] md:pb-1 md:pt-0 md:text-[15px] md:leading-relaxed",
              )}
            />
          ) : (
            <PromptInputTextarea
              placeholder={effectivePlaceholder}
              autoFocus={focusOnMount}
              aria-label="メッセージを入力"
              role={slashOpen ? "combobox" : undefined}
              aria-expanded={slashOpen || undefined}
              aria-controls={slashOpen ? SLASH_LISTBOX_ID : undefined}
              aria-autocomplete={slashOpen ? "list" : undefined}
              aria-activedescendant={
                slashOpen ? slashOptionId(Math.min(slashIndex, slashHits!.length - 1)) : undefined
              }
              onKeyDown={(e) => {
                const el = e.currentTarget;
                onKeyDown(e.nativeEvent, el.selectionStart === 0 && el.selectionEnd === 0);
                if (e.nativeEvent.defaultPrevented) e.preventDefault();
              }}
              submitKey={submitKey}
              onScroll={(e) => setTextScroll(e.currentTarget.scrollTop)}
              // 先頭の語の幅だけ 1 行目を下げる（続けて打った文字は語の右から、2 行目以降は左端から）。
              style={tokens.length > 0 ? { textIndent: tokensWidth + TOKEN_GAP } : undefined}
              className={cn(
                "min-h-10 min-w-0 px-0 py-2 text-base leading-6 placeholder:text-muted-foreground/70",
                // 長いプレースホルダは折り返さずに切る（入力欄を 2 行に押し広げない）。
                "placeholder-shown:overflow-hidden placeholder-shown:text-ellipsis placeholder-shown:whitespace-nowrap",
                "md:min-h-[44px] md:pb-1 md:pt-0 md:text-[15px] md:leading-relaxed",
              )}
            />
          )}
        </div>

        {/* 左: 「+」（PC で幅に余裕があればエージェントモード等も同じ段に並べる。狭い
            アシスタントパネルではスマホと同じく右の実行モードボタン 1 つにまとめる）。 */}
        <div
          className={cn(
            "col-start-1 row-start-2 flex min-w-0 items-center gap-1.5 pb-0.5 pl-0.5",
            oneLine && "max-md:row-start-1 max-md:p-0",
          )}
        >
          <PlusMenu
            open={menuOpen}
            onOpenChange={setMenuOpen}
            onUploadLocal={() => fileInputRef.current?.click()}
            onOpenDrive={() => setPickerOpen(true)}
            skills={suggestions}
            onPickSkill={pickSuggestion}
            onSearchSkills={startSkillSearch}
            // ワークスペース（作業フォルダ）はエージェントモード ON のときだけ意味を持つ。
            // OFF のときは残存する workspace 選択を無視し、既定（マイドライブ直下）へ作成する。
            createParentId={autonomous ? (workspace?.folderId ?? null) : null}
            modelScope={modelScope}
            onOpenModel={oneLine ? () => setModelOpen(true) : undefined}
          />
          {onAutonomousChange ? (
            <div className="hidden min-w-0 items-center gap-1.5 md:@xl:flex">
              <button
                type="button"
                role="switch"
                aria-checked={autonomous}
                aria-label="エージェントモード"
                title={
                  autonomous
                    ? "エージェントモード: ON（ワークスペースで計画・実行・承認つきに目標を達成）"
                    : "エージェントモード: OFF（通常チャット・必要に応じてツールは自動で使われます）"
                }
                onClick={() => onAutonomousChange(!autonomous)}
                className={cn(
                  "inline-flex h-9 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full border px-3 text-[13px] font-medium transition-colors",
                  "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-card",
                  autonomous
                    ? "border-primary/40 bg-primary/10 text-primary"
                    : "border-border text-foreground/70 hover:bg-secondary hover:text-foreground",
                )}
              >
                <Bot className="size-[15px]" aria-hidden />
                エージェントモード
              </button>
              {/* エージェントモード ON 時のみ: ワークスペースの作成場所を選べる */}
              {autonomous && onWorkspaceChange ? (
                <button
                  type="button"
                  onClick={() => setWsPickerOpen(true)}
                  title="エージェントが作業するワークスペースの場所を選ぶ"
                  className="inline-flex h-9 min-w-0 items-center gap-1.5 whitespace-nowrap rounded-full border border-border px-3 text-[13px] text-foreground/70 transition-colors hover:bg-secondary hover:text-foreground"
                >
                  <HardDrive className="size-[15px] shrink-0" aria-hidden />
                  <span className="max-w-[160px] truncate">
                    {workspace ? workspace.folderName : "マイドライブ"}
                  </span>
                </button>
              ) : null}
              {/* エージェントモード ON 時のみ: 承認モード（承認必須/オート/全自動・#350）。
                  生成中も切替可（承認待ちカードはモード緩和で自動解決される）。 */}
              {autonomous && approvalMode && onApprovalModeChange ? (
                <ApprovalModeSelect
                  mode={approvalMode}
                  onChange={onApprovalModeChange}
                  bypassAllowed={bypassAllowed}
                />
              ) : null}
            </div>
          ) : null}
        </div>

        {/* 右: スマホは実行モード → 送信。生成中は停止を出し、書きかけがあれば送信（＝順番待ちへ
            積む）も並べる。書きかけが無いのに無効な送信ボタンを置くと、押せないボタンが常駐して邪魔。 */}
        <div
          className={cn(
            "col-start-2 row-start-2 flex min-w-0 items-center justify-end gap-1 pb-0.5 pr-0.5 md:gap-1.5",
            oneLine && "max-md:col-start-3 max-md:row-start-1 max-md:p-0",
          )}
        >
          <ModelButton
            scope={modelScope}
            className={cn("max-w-[11rem] md:max-w-[16rem]", oneLine && "max-md:hidden")}
            open={modelOpen}
            onOpenChange={setModelOpen}
            sheetOnly={oneLine && !desktop}
          />
          {onAutonomousChange ? (
            <ComposerModeButton
              className="md:size-9 md:@xl:hidden"
              autonomous={autonomous}
              onAutonomousChange={onAutonomousChange}
              approvalMode={approvalMode}
              onApprovalModeChange={onApprovalModeChange}
              bypassAllowed={bypassAllowed}
              workspace={workspace}
              onPickWorkspace={onWorkspaceChange ? () => setWsPickerOpen(true) : undefined}
            />
          ) : null}
          {streaming ? (
            <button
              type="button"
              onClick={onStop}
              aria-label="生成を停止"
              title="生成を停止"
              className={cn(
                "flex size-10 shrink-0 items-center justify-center rounded-full bg-foreground text-background transition-colors hover:bg-foreground/85 md:size-9",
                "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-card",
              )}
            >
              <Square className="size-3.5 fill-current" aria-hidden />
            </button>
          ) : null}
          {!streaming || canSend ? (
            <button
              type="button"
              onClick={submit}
              disabled={!canSend}
              aria-label={streaming ? "順番待ちに追加" : "送信"}
              title={
                streaming
                  ? "生成が終わったら自動で送信します"
                  : submitKey === "mod_enter"
                    ? `送信（${modKey}+Enter）`
                    : undefined
              }
              className={cn(
                "flex size-10 shrink-0 items-center justify-center rounded-full transition-colors md:size-9",
                "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-card",
                canSend
                  ? "bg-primary text-primary-foreground hover:bg-primary/90"
                  : "bg-muted text-muted-foreground",
              )}
            >
              <ArrowUp className="size-5 md:size-[18px]" aria-hidden />
            </button>
          ) : null}
        </div>
      </PromptInput>

      <input
        ref={fileInputRef}
        type="file"
        className="hidden"
        onChange={onPickLocal}
        aria-hidden
      />
      <DrivePicker open={pickerOpen} onOpenChange={setPickerOpen} onSelect={(node) => addAttachment(node)} />
      {onWorkspaceChange ? (
        <FolderPicker
          open={wsPickerOpen}
          onOpenChange={setWsPickerOpen}
          purpose="workspace"
          onSelect={(f) =>
            onWorkspaceChange({ mode: f.mode, folderId: f.id, folderName: f.name })
          }
        />
      ) : null}
    </div>
  );
});
