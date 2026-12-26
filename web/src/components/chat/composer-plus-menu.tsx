"use client";

/// コンポーザ左の「+」メニュー。並びは PC・スマホとも 添付 → 作成 → ツール → スキル。
/// モデルは送信ボタンの左のボタンで選ぶ（#768）。
///
/// - PC（md 以上）: Radix DropdownMenu（ポータル描画＋衝突回避。画面中央のホームでも上端に
///   食い込まず、収まらない高さは内部スクロール）。作成はサブメニュー。
/// - スマホ: 下からのシート（ui/dialog はスマホで自動的に下からのシートになる）に、セクションを
///   縦に並べる。サブメニューは指で辿りにくいので、作成は横スクロールのチップにする。
///
/// セクションは `PlusSection` で区切った独立の部品にしてある。新しいセクション（例: 使うツールを
/// 選ぶ）は、選択状態を Composer の state に持たせ、props で渡してここへ 1 ブロック足せばよい。
///
/// 別の面（ドライブの選択・入力欄の `/` 補完）を開く項目は、メニュー/シートが閉じきってから
/// 開く。閉じる途中で開くと、閉じる側の後始末（フォーカスを「+」へ戻す）が新しい面の外側操作と
/// 見なされて即座に閉じてしまう。

import * as React from "react";
import {
  Check,
  ChevronRight,
  Cpu,
  FilePlus2,
  FileSpreadsheet,
  FileText,
  HardDrive,
  ImagePlus,
  NotebookPen,
  Plus,
  Presentation,
  Search,
  Sparkles,
  Upload,
} from "lucide-react";

import { cn } from "@/lib/utils";
import { commandLabel, type SlashSuggestion } from "@/lib/slash-command";
import { useMediaQuery } from "@/hooks/use-media-query";
import { useCreateContent } from "@/hooks/use-create-content";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { SELECTABLE_TOOLS, useToolChoice } from "@/lib/tool-choice";
import { useModelSummary } from "./model-picker";
import {
  SkillRow,
  UndeclaredBadge,
  recordRecentSkill,
  useRankedSkills,
} from "./skill-browser";

/// PC のメニューに並べるスキルの件数（残りは「スキルを検索」＝入力欄の `/` 補完から）。
const MAX_MENU_SKILLS = 5;
/// スマホのシートに並べるスキルの件数（残りは「スキルを検索」＝入力欄の `/` 補完から）。
const SHEET_SKILLS = 3;

export type PlusMenuProps = {
  open: boolean;
  onOpenChange: (v: boolean) => void;
  /// 端末のファイルを選ぶ。スマホのシートは開いたままにするので、ファイルを選んだら呼び出し側で閉じる。
  onUploadLocal: () => void;
  onOpenDrive: () => void;
  /// モデル選択のスコープ（スレッド id かホーム・#553）。
  modelScope: string;
  /// 「作成」の保存先フォルダ（エージェントモードのワークスペース選択時はそれ・既定はマイドライブ直下）。
  createParentId?: string | null;
  /// スラッシュコマンドを持つスキル（#387）。選ぶと入力欄へコマンドが確定する。
  skills?: SlashSuggestion[];
  onPickSkill?: (s: SlashSuggestion) => void;
  /// 「スキルを検索」: 入力欄に `/` を入れて補完を開く（メニューが閉じきってから呼ぶ）。
  onSearchSkills?: () => void;
  /// スマホのシートに「モデル」の行を出し、押したら選ぶ面を開く（入力欄にモデルを出していないとき）。
  onOpenModel?: () => void;
};

/// 閉じきってから走らせる操作の予約（ドライブ・スキル一覧を開く）。
///
/// 走らせる前に「+」（`trigger`）へフォーカスを置く。開いた面（ドライブから選ぶなど）は、閉じたときに開いたときの
/// 要素へフォーカスを戻すので、キーボードで操作する人が「+」の位置に戻れる（BUG-261）。面はこの後に開くので、
/// このフォーカスは面の外側の操作と見なされない。
///
/// 予約が無いときは Radix の既定に任せる。PC のドロップダウンはトリガ（「+」）へフォーカスを戻す。
/// スマホのシート（Dialog）は「+」が DialogTrigger ではないので、閉じるとフォーカスは body に残る
/// （既知の挙動・ここでは変えない）。ただし閉じきる（閉じるアニメーションが終わる）までに利用者が
/// 別の所へ移っていたら、既定のフォーカス処理を止める。PC で Esc の直後に入力欄を押して打ち始めると、
/// 閉じきったところでフォーカスが「+」へ奪われ、続きの打鍵が入力欄に入らない。メニューの中にいたまま
/// 閉じたなら、中身が外れてフォーカスは body にあるので、PC では従来どおり「+」へ戻る。
function useAfterClose(trigger: React.RefObject<HTMLButtonElement | null>) {
  const pending = React.useRef<(() => void) | null>(null);
  const onCloseAutoFocus = React.useCallback(
    (e: Event) => {
      const run = pending.current;
      if (!run) {
        const active = document.activeElement;
        if (active && active !== document.body) e.preventDefault();
        return;
      }
      pending.current = null;
      e.preventDefault();
      trigger.current?.focus({ preventScroll: true });
      run();
    },
    [trigger],
  );
  return { pending, onCloseAutoFocus };
}

export function PlusMenu(props: PlusMenuProps) {
  const desktop = useMediaQuery("(min-width: 768px)");
  const { open, onOpenChange, onPickSkill } = props;
  const pickSkill = React.useCallback(
    (s: SlashSuggestion) => {
      recordRecentSkill(s.key);
      onPickSkill?.(s);
    },
    [onPickSkill],
  );

  const triggerRef = React.useRef<HTMLButtonElement>(null);
  const button = (
    <button
      ref={triggerRef}
      type="button"
      aria-label="追加メニューを開く"
      title="追加（添付・作成・ツール・スキル）"
      aria-haspopup={desktop ? "menu" : "dialog"}
      aria-expanded={open}
      onClick={desktop ? undefined : () => onOpenChange(!open)}
      className={cn(
        "flex size-10 shrink-0 items-center justify-center rounded-full transition-colors md:size-9 md:border",
        "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
        open
          ? "bg-secondary text-foreground md:border-foreground/30"
          : "text-foreground/70 hover:bg-secondary hover:text-foreground md:border-border",
      )}
    >
      <Plus className={cn("size-5 transition-transform md:size-[18px]", open && "rotate-45")} aria-hidden />
    </button>
  );

  const shared = { ...props, pickSkill, triggerRef };

  return (
    <>
      {desktop ? (
        <DesktopPlusMenu {...shared} button={button} />
      ) : (
        <>
          {button}
          <PlusSheet {...shared} />
        </>
      )}
    </>
  );
}

type SharedProps = PlusMenuProps & {
  pickSkill: (s: SlashSuggestion) => void;
  /// 「+」のボタン（閉じてから別の面を開くとき、先にフォーカスを置く）。
  triggerRef: React.RefObject<HTMLButtonElement | null>;
};

// ── PC: ドロップダウン ─────────────────────────────────────────────

function DesktopPlusMenu({
  open,
  onOpenChange,
  onUploadLocal,
  onOpenDrive,
  createParentId = null,
  skills = [],
  onPickSkill,
  pickSkill,
  modelScope,
  onSearchSkills,
  triggerRef,
  button,
}: SharedProps & {
  button: React.ReactElement;
}) {
  // 作成ロジックはドライブの「新規作成」と共通（use-create-content・重複実装しない）。
  const create = useCreateContent({ parentId: createParentId });
  const after = useAfterClose(triggerRef);
  const ranked = useRankedSkills(skills, open);
  return (
    <DropdownMenu open={open} onOpenChange={onOpenChange}>
      <DropdownMenuTrigger asChild>{button}</DropdownMenuTrigger>

      <DropdownMenuContent
        side="top"
        align="start"
        sideOffset={8}
        collisionPadding={12}
        className="max-h-[var(--radix-dropdown-menu-content-available-height)] w-72 overflow-y-auto p-1.5"
        onCloseAutoFocus={after.onCloseAutoFocus}
      >
        {/* 添付 */}
        <DropdownMenuLabel className="uppercase tracking-wide">添付</DropdownMenuLabel>
        <DropdownMenuItem className="gap-2.5 px-2.5 py-2" onSelect={onUploadLocal}>
          <Upload className="text-muted-foreground" />
          ローカルからアップロード
        </DropdownMenuItem>
        <DropdownMenuItem
          className="gap-2.5 px-2.5 py-2"
          onSelect={() => {
            after.pending.current = onOpenDrive;
          }}
        >
          <HardDrive className="text-muted-foreground" />
          ドライブから選択
        </DropdownMenuItem>

        <DropdownMenuSeparator />

        {/* 作成（ノート/ドキュメント/スライド/CSV・#333）。作成後は対応エディタへ遷移する。 */}
        <DropdownMenuSub>
          <DropdownMenuSubTrigger className="gap-2.5 px-2.5 py-2" data-testid="composer-create-menu">
            <FilePlus2 className="text-muted-foreground" />
            作成
          </DropdownMenuSubTrigger>
          <DropdownMenuSubContent className="w-max min-w-56 p-1.5">
            {CREATE_ITEMS.map((item) => (
              <DropdownMenuItem
                key={item.key}
                className="gap-2.5 px-2.5 py-2"
                onSelect={() => void create[item.fn]()}
                data-testid={`composer-create-${item.key}`}
              >
                <item.icon className={item.iconClass} aria-hidden />
                {item.label}
              </DropdownMenuItem>
            ))}
          </DropdownMenuSubContent>
        </DropdownMenuSub>

        {/* ツール（#734）。選んだツールはこの発話にだけ優先して使われる。選んでもメニューは閉じない。 */}
        <DesktopToolItems scope={modelScope} />

        {/* スキル（#387・#390）。検索 → 最近使ったもの → 先頭の数件。 */}
        {skills.length > 0 && onPickSkill ? (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuLabel className="uppercase tracking-wide">スキル</DropdownMenuLabel>
            {/* 件数に関わらず常に出し、見出しの直下に置く（メニューが内部スクロールしても見える位置に。
                数件しか無くても、名前や説明で探す入口が要る）。 */}
            {onSearchSkills ? (
            <DropdownMenuItem
              className="gap-2.5 px-2.5 py-2"
              data-testid="composer-search-skills"
              onSelect={() => {
                after.pending.current = onSearchSkills;
              }}
            >
              <Search className="text-muted-foreground" aria-hidden />
              <span className="flex-1">スキルを検索</span>
              <kbd className="font-sans text-[11.5px] text-muted-foreground">/</kbd>
            </DropdownMenuItem>
            ) : null}
            {ranked.slice(0, MAX_MENU_SKILLS).map((s) => (
              <DropdownMenuItem
                key={s.key}
                className="gap-2.5 px-2.5 py-2"
                data-testid="composer-skill-command"
                onSelect={() => pickSkill(s)}
              >
                <Sparkles className="text-primary" aria-hidden />
                <span className="min-w-0 flex-1">
                  <span className="flex min-w-0 items-center gap-1.5">
                    <span className="block truncate text-sm">{commandLabel(s)}</span>
                    {s.token ? null : <UndeclaredBadge />}
                  </span>
                  <span className="mt-0.5 block truncate text-[12px] text-muted-foreground">
                    {s.summary}
                  </span>
                </span>
              </DropdownMenuItem>
            ))}
          </>
        ) : null}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

// ── スマホ: 下からのシート ─────────────────────────────────────────

type CreateFn =
  | "createNoteAndOpen"
  | "createDocumentAndOpen"
  | "createSheetAndOpen"
  | "createPresentationAndOpen"
  | "createSlideAndOpen"
  | "createCsvAndOpen";

const CREATE_ITEMS: {
  key: string;
  label: string;
  /// スマホのチップに出す短い名前。
  short: string;
  icon: React.ComponentType<{ className?: string }>;
  iconClass: string;
  fn: CreateFn;
}[] = [
  { key: "note", label: "ノート", short: "ノート", icon: NotebookPen, iconClass: "text-primary", fn: "createNoteAndOpen" },
  {
    key: "document",
    label: "ドキュメント（Word）",
    short: "Word",
    icon: FileText,
    iconClass: "text-blue-600 dark:text-blue-400",
    fn: "createDocumentAndOpen",
  },
  {
    key: "sheet",
    label: "スプレッドシート（Excel）",
    short: "Excel",
    icon: FileSpreadsheet,
    iconClass: "text-emerald-600 dark:text-emerald-400",
    fn: "createSheetAndOpen",
  },
  {
    key: "presentation",
    label: "プレゼンテーション（PowerPoint）",
    short: "PowerPoint",
    icon: Presentation,
    iconClass: "text-red-600 dark:text-red-400",
    fn: "createPresentationAndOpen",
  },
  {
    key: "slide",
    label: "スライド",
    short: "スライド",
    icon: Presentation,
    iconClass: "text-orange-500 dark:text-orange-400",
    fn: "createSlideAndOpen",
  },
  {
    key: "csv",
    label: "CSV（表・SQL 分析）",
    short: "CSV",
    icon: FileSpreadsheet,
    iconClass: "text-green-600 dark:text-green-400",
    fn: "createCsvAndOpen",
  },
];

/// シートの 1 セクション（見出し＋中身）。
export function PlusSection({
  title,
  children,
  className,
}: {
  title: string;
  children: React.ReactNode;
  className?: string;
}) {
  const id = React.useId();
  return (
    <section aria-labelledby={id} className={cn("min-w-0", className)}>
      <h3 id={id} className="mb-2 px-1 text-[12px] font-semibold tracking-wide text-muted-foreground">
        {title}
      </h3>
      {children}
    </section>
  );
}

function PlusSheet({
  open,
  onOpenChange,
  onUploadLocal,
  onOpenDrive,
  createParentId = null,
  skills = [],
  onPickSkill,
  pickSkill,
  modelScope,
  onSearchSkills,
  onOpenModel,
  triggerRef,
}: SharedProps) {
  const create = useCreateContent({ parentId: createParentId });
  const modelSummary = useModelSummary(modelScope);
  const after = useAfterClose(triggerRef);
  const ranked = useRankedSkills(skills, open);
  const hits = ranked.slice(0, SHEET_SKILLS);

  /// シートを閉じてから別の面を開く。
  const thenOpen = (fn: () => void) => {
    after.pending.current = fn;
    onOpenChange(false);
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className="gap-5 sm:max-w-md"
        data-testid="composer-plus-sheet"
        // 開いた瞬間に検索欄へフォーカスしない（ソフトキーボードがシートを覆う）。
        onOpenAutoFocus={(e) => e.preventDefault()}
        onCloseAutoFocus={after.onCloseAutoFocus}
      >
        <div className="pr-10">
          <DialogTitle className="text-base">追加</DialogTitle>
          <DialogDescription className="sr-only">添付・作成・ツール・スキル</DialogDescription>
        </div>

        {/* ① 添付 */}
        <PlusSection title="添付">
          <div className="grid grid-cols-2 gap-2.5">
            <AttachTile
              icon={ImagePlus}
              label="ファイル・写真"
              hint="この端末から"
              // ファイル選択はタップの操作の中で開く必要がある（閉じてからでは開かない端末がある）。
              // シートは開いたままにし、ファイルを選んだら入力欄側で閉じる（取り消したら残る）。
              onClick={onUploadLocal}
            />
            <AttachTile icon={HardDrive} label="ドライブから" hint="社内のファイル" onClick={() => thenOpen(onOpenDrive)} />
          </div>
        </PlusSection>

        {/* ② 作成（ドライブの「新規作成」と同じ作成関数・作成後は対応エディタへ遷移） */}
        <PlusSection title="作成">
          <div className="-mx-5 flex gap-2 overflow-x-auto overscroll-x-contain px-5 pb-0.5 sm:-mx-6 sm:px-6 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
            {CREATE_ITEMS.map((item) => (
              <button
                key={item.key}
                type="button"
                aria-label={`${item.label}を作成`}
                data-testid={`composer-create-${item.key}`}
                onClick={() => {
                  onOpenChange(false);
                  void create[item.fn]();
                }}
                className="inline-flex h-10 shrink-0 items-center gap-2 rounded-full border border-border bg-card px-3.5 text-sm text-foreground/85 transition-colors active:bg-accent"
              >
                <item.icon className={cn("size-4", item.iconClass)} aria-hidden />
                {item.short}
              </button>
            ))}
          </div>
        </PlusSection>

        {/* ③ モデル（入力欄にモデルを出していないときだけ・選ぶと入力欄に出る） */}
        {onOpenModel && modelSummary ? (
          <PlusSection title="モデル">
            <button
              type="button"
              onClick={() => thenOpen(onOpenModel)}
              data-testid="composer-open-model"
              className="flex h-12 w-full items-center gap-3 rounded-xl border border-border bg-card px-3 text-left text-[15px] transition-colors active:bg-accent"
            >
              <Cpu className="size-[18px] shrink-0 text-muted-foreground" aria-hidden />
              <span className="min-w-0 flex-1 truncate">{modelSummary}</span>
              <ChevronRight className="size-4 shrink-0 text-muted-foreground" aria-hidden />
            </button>
          </PlusSection>
        ) : null}

        {/* ④ ツール（#734・この発話にだけ優先して使う） */}
        <ToolChoiceSection scope={modelScope} />

        {/* ⑤ スキル */}
        {skills.length > 0 && onPickSkill ? (
          <PlusSection title="スキル">
            <div>
              {hits.map((s) => (
                <SkillRow
                  key={s.key}
                  skill={s}
                  testId="composer-skill-command"
                  onPick={(picked) => {
                    pickSkill(picked);
                    onOpenChange(false);
                  }}
                />
              ))}
              {onSearchSkills ? (
              <button
                type="button"
                onClick={() => thenOpen(onSearchSkills)}
                data-testid="composer-search-skills"
                className="flex h-12 w-full items-center gap-3 rounded-xl px-3 text-left text-[15px] transition-colors active:bg-accent"
              >
                <Search className="size-[18px] shrink-0 text-muted-foreground" aria-hidden />
                <span className="flex-1">スキルを検索</span>
                <kbd className="font-sans text-[13px] text-muted-foreground">/</kbd>
              </button>
              ) : null}
            </div>
          </PlusSection>
        ) : null}

      </DialogContent>
    </Dialog>
  );
}

function AttachTile({
  icon: Icon,
  label,
  hint,
  onClick,
}: {
  icon: React.ComponentType<{ className?: string }>;
  label: string;
  hint: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="flex h-[84px] flex-col items-start justify-between rounded-2xl border border-border bg-card p-3 text-left transition-colors active:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      <Icon className="size-5 text-primary" aria-hidden />
      <span>
        <span className="block text-[15px] font-medium leading-tight text-foreground">{label}</span>
        <span className="mt-0.5 block text-[12px] text-muted-foreground">{hint}</span>
      </span>
    </button>
  );
}

// ── ツール（#734） ─────────────────────────────────────────────

/// PC のメニュー内のツール欄（チェック項目。選んでもメニューは閉じない）。
function DesktopToolItems({ scope }: { scope: string }) {
  const { tools, toggle } = useToolChoice(scope);
  return (
    <>
      <DropdownMenuSeparator />
      <DropdownMenuLabel className="uppercase tracking-wide">ツール</DropdownMenuLabel>
      {SELECTABLE_TOOLS.map((t) => (
        <DropdownMenuCheckboxItem
          key={t.name}
          checked={tools.includes(t.name)}
          onCheckedChange={() => toggle(t.name)}
          // 複数選ぶ操作なので、選んでもメニューを閉じない。
          onSelect={(e) => e.preventDefault()}
          className="gap-2.5 py-2"
          data-testid={`composer-tool-${t.name}`}
        >
          <t.icon className="size-4 text-muted-foreground" aria-hidden />
          <span className="min-w-0 flex-1">
            <span className="block truncate text-sm">{t.label}</span>
            <span className="mt-0.5 block truncate text-[12px] text-muted-foreground">{t.hint}</span>
          </span>
        </DropdownMenuCheckboxItem>
      ))}
    </>
  );
}

/// スマホのシートのツール欄（押すたびに付け外しするタイル・複数選べる）。
function ToolChoiceSection({ scope }: { scope: string }) {
  const { tools, toggle } = useToolChoice(scope);
  return (
    <PlusSection title="ツール">
      <div className="grid grid-cols-2 gap-2">
        {SELECTABLE_TOOLS.map((t) => {
          const on = tools.includes(t.name);
          return (
            <button
              key={t.name}
              type="button"
              aria-pressed={on}
              onClick={() => toggle(t.name)}
              data-testid={`composer-tool-${t.name}`}
              className={cn(
                "flex min-h-12 items-center gap-2.5 rounded-xl border px-3 py-2 text-left transition-colors",
                "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
                on
                  ? "border-transparent bg-accent text-foreground"
                  : "border-border bg-card text-foreground/85 active:bg-accent",
              )}
            >
              <t.icon className={cn("size-[18px] shrink-0", on ? "text-primary" : "text-muted-foreground")} aria-hidden />
              <span className="min-w-0 flex-1 text-[14px] font-medium leading-tight">{t.label}</span>
              {on ? <Check className="size-4 shrink-0 text-primary" aria-hidden /> : null}
            </button>
          );
        })}
      </div>
      <p className="mt-1.5 px-1 text-[12px] text-muted-foreground">選んだツールを、この発話で優先して使います</p>
    </PlusSection>
  );
}
