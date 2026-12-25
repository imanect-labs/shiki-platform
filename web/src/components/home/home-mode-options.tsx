"use client";

import * as React from "react";
import Link from "next/link";
import { ArrowUpRight, ChevronDown, FolderSearch, HardDrive, Lock, Sparkles, X } from "lucide-react";

import { cn } from "@/lib/utils";
import type { ArtifactMeta } from "@/lib/artifact-api";
import type { AutonomousMode, WorkspaceChoice } from "@/lib/chat-api";
import { CREATE_KINDS, type CreateKind, type HomeMode } from "@/lib/home-modes";
import { APPROVAL_MODES, approvalModeDef } from "@/components/chat/approval-mode-select";
import { FolderPicker } from "@/components/artifacts/folder-picker";
import { SkillPicker } from "@/components/home/skill-picker";
import { TemplateStrip } from "@/components/home/template-strip";
import type { OrgTemplate, TemplateSummary } from "@/lib/store-api";
import { ActiveIndicator } from "@/components/ui/motion-primitives";
import { Skeleton } from "@/components/ui/skeleton";
import { DANGER_TEXT, HOME_MODE_PANEL_ID, THUMB_SURFACE, homeModeTabId } from "./home-mode-tabs";
import { useRovingSelect } from "./use-roving-select";

/// 社内検索で探すフォルダ（ホームで選んだもの）。
export type SearchFolder = { id: string; name: string };

const APPROVAL_KEYS = APPROVAL_MODES.map((m) => m.mode);
const CREATE_KEYS = CREATE_KINDS.map((k) => k.key);

/// 承認モードを選んでいるときのアイコンの色（承認必須＝安全の緑、オート＝注意の琥珀、全自動＝危険の赤）。
const APPROVAL_TONE: Record<AutonomousMode, string> = {
  require_approval: "var(--season-summer)",
  auto: "var(--season-autumn)",
  bypass: "var(--destructive)",
};

/// 入力欄の下に引き出すトレイ。そのモードの設定を出す（#964）。
/// - チャット: スキル（無ければ一言の説明）
/// - 社内検索: 探すフォルダ（未指定は見られる社内文書すべて）と、検索画面への導線
/// - エージェント: 作業フォルダ（ワークスペース）と承認モード、承認モードの説明
/// - 作成: 作るものの種類と、その種類のテンプレート（#1482）
///
/// 入力欄の下に置くので、モードを切り替えて段の高さが変わっても入力欄は動かない。高さの変化は滑らかに
/// 伸び縮みさせ、出てきた段は下からわずかに浮かせて見せる。
/// どのモードの段も全部描いておき、選んでいないものは隠す（切り替えるたびにスキル一覧を読み直さない）。
export function HomeModeOptions({
  mode,
  skill,
  onSkillChange,
  workspace,
  onWorkspaceChange,
  approvalMode,
  onApprovalModeChange,
  createKind,
  onCreateKindChange,
  searchFolder,
  onSearchFolderChange,
  bypassAllowed = true,
  onPicked,
  templates = [],
  template = null,
  onTemplateChange = () => undefined,
  orgTemplates = [],
  orgTemplate = null,
  onOrgTemplateChange = () => undefined,
}: {
  mode: HomeMode;
  skill: ArtifactMeta | null;
  onSkillChange: (skill: ArtifactMeta | null) => void;
  workspace: WorkspaceChoice | null;
  onWorkspaceChange: (w: WorkspaceChoice | null) => void;
  approvalMode: AutonomousMode;
  onApprovalModeChange: (m: AutonomousMode) => void;
  createKind: CreateKind;
  onCreateKindChange: (k: CreateKind) => void;
  /// 社内検索で探すフォルダ（null は見られる社内文書すべて・#965）。
  searchFolder: SearchFolder | null;
  onSearchFolderChange: (f: SearchFolder | null) => void;
  /// 組織が全自動（bypass）を許しているか。許していなければ選べない形で見せる（選んでから断らない）。
  bypassAllowed?: boolean;
  /// 作るものをポインタで選んだあとに呼ぶ（入力欄へ移って、そのまま書き始められるようにする）。
  onPicked?: () => void;
  /// 作成モードで選べるテンプレート（選んでいる種類のもの）。
  templates?: TemplateSummary[];
  template?: TemplateSummary | null;
  onTemplateChange?: (t: TemplateSummary | null) => void;
  /// この種類の社内のテンプレート（ドライブの Word・Excel から出したもの）。
  orgTemplates?: OrgTemplate[];
  orgTemplate?: OrgTemplate | null;
  onOrgTemplateChange?: (t: OrgTemplate) => void;
}) {
  const [wsPickerOpen, setWsPickerOpen] = React.useState(false);
  // フォルダの指定を外す × は押すと消えるので、フォーカスはフォルダのチップへ戻す（body に落とさない）。
  const wsChip = React.useRef<HTMLButtonElement>(null);
  const searchChip = React.useRef<HTMLButtonElement>(null);
  const [searchPickerOpen, setSearchPickerOpen] = React.useState(false);
  // 矢印キーで移る先からも、選べない全自動は外す。
  const approvalKeys = React.useMemo(
    () => (bypassAllowed ? APPROVAL_KEYS : APPROVAL_KEYS.filter((k) => k !== "bypass")),
    [bypassAllowed],
  );
  const approvalRoving = useRovingSelect(approvalKeys, approvalMode, onApprovalModeChange);
  const createRoving = useRovingSelect(CREATE_KEYS, createKind, onCreateKindChange);
  const approval = approvalModeDef(approvalMode);
  const ApprovalIcon = approval.icon;
  const uid = React.useId();

  // スマホの「作るもの」は横に流すので、選んだ種類が右端のぼかしや画面の外に掛かっていたら見える所へ寄せる。
  const createRow = React.useRef<HTMLDivElement>(null);
  // 横に流した列の、まだ続きがある側だけをぼかす（端まで来た側は切らずに見せる）。
  const [createEdges, setCreateEdges] = React.useState({ start: false, end: true });
  const updateCreateEdges = React.useCallback(() => {
    const row = createRow.current;
    if (!row) return;
    const start = row.scrollLeft > 2;
    const end = row.scrollLeft + row.clientWidth < row.scrollWidth - 2;
    setCreateEdges((prev) => (prev.start === start && prev.end === end ? prev : { start, end }));
  }, []);
  React.useEffect(() => {
    const row = createRow.current;
    if (!row || mode !== "create" || row.scrollWidth <= row.clientWidth) return;
    const chip = row.querySelector<HTMLElement>('[aria-checked="true"]');
    if (!chip) return;
    const r = row.getBoundingClientRect();
    const c = chip.getBoundingClientRect();
    const fade = r.width * 0.15; // 右端のぼかし（mask の 85% から先）
    const delta =
      c.right > r.right - fade ? c.right - (r.right - fade) : c.left < r.left ? c.left - r.left - 4 : 0;
    if (delta === 0) return;
    const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    row.scrollBy({ left: delta, behavior: reduce ? "auto" : "smooth" });
  }, [mode, createKind]);
  // 開いたときと幅が変わったときにも、どちらに続きがあるかを測り直す。
  React.useEffect(() => {
    const row = createRow.current;
    if (!row) return;
    updateCreateEdges();
    const ro = new ResizeObserver(updateCreateEdges);
    ro.observe(row);
    return () => ro.disconnect();
  }, [mode, updateCreateEdges]);

  return (
    // スマホでは、チャットの段（スキル・説明）は出さない（スキルは「+」から選べる）。
    <AutoHeight className={cn(mode === "chat" && "max-sm:hidden")}>
      <div
        id={HOME_MODE_PANEL_ID}
        role="tabpanel"
        aria-labelledby={homeModeTabId(mode)}
        // 入力欄の下端から引き出した引き出しの形（左右を少し内側に入れ、上辺は入力欄の枠に付ける）。
        className={cn(
          "mx-4 rounded-b-[20px] border border-t-0 border-border/80 bg-muted/50 px-3 pb-2.5 pt-3 sm:mx-5 sm:px-3.5",
          // 入力欄の影が落ちているように、上辺の内側をごく薄く暗くする。
          "shadow-[inset_0_10px_12px_-12px_rgb(0_0_0/0.16)] dark:shadow-[inset_0_10px_12px_-12px_rgb(0_0_0/0.5)]",
        )}
        data-testid="home-mode-options"
      >
        <Row hidden={mode !== "chat"}>
          <SkillPicker
            selected={skill}
            onSelect={onSkillChange}
            loading={
              <span className="inline-flex items-center gap-1.5" aria-hidden>
                <Skeleton className="h-7 w-14 rounded-full" />
                <Skeleton className="h-7 w-20 rounded-full" />
                <Skeleton className="h-7 w-16 rounded-full" />
              </span>
            }
            empty={
              <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
                <Sparkles className="size-3.5 shrink-0" aria-hidden />
                必要に応じて社内文書や Web も調べて答えます
              </span>
            }
          />
        </Row>

        <Row hidden={mode !== "search"}>
          {/* エージェントの作業フォルダと同じ形。選ぶとその会話の社内文書検索をフォルダの配下に絞る。 */}
          <Field label="探すフォルダ">
            <span className="inline-flex items-center">
              <button
                type="button"
                ref={searchChip}
                onClick={() => setSearchPickerOpen(true)}
                aria-label={`探すフォルダ: ${searchFolder ? searchFolder.name : "すべての社内文書"}`}
                title="社内文書を探すフォルダを選ぶ"
                data-testid="home-search-folder"
                className={cn(
                  OPTION,
                  searchFolder
                    ? "rounded-r-none border-r-0 border-[var(--season-winter)]/50 bg-[var(--season-winter)]/[0.1] text-foreground"
                    : "text-foreground/80",
                )}
              >
                <FolderSearch className="size-3.5 shrink-0 text-[var(--season-winter)]" aria-hidden />
                <span className="max-w-[180px] truncate">
                  {searchFolder ? searchFolder.name : "すべての社内文書"}
                </span>
                {searchFolder ? null : (
                  <ChevronDown className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />
                )}
              </button>
              {searchFolder ? (
                <button
                  type="button"
                  onClick={() => {
                    onSearchFolderChange(null);
                    searchChip.current?.focus();
                  }}
                  aria-label="フォルダの指定を外す"
                  className="inline-flex h-8 items-center rounded-r-full pointer-coarse:h-10 border border-l-0 border-[var(--season-winter)]/50 bg-[var(--season-winter)]/[0.1] pl-1 pr-2.5 text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
                >
                  <X className="size-3.5" aria-hidden />
                </button>
              ) : null}
            </span>
          </Field>
          <Link
            href="/search"
            className="group ml-auto hidden items-center gap-0.5 rounded text-xs text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring sm:inline-flex"
          >
            検索画面で探す
            <ArrowUpRight
              className="size-3.5 transition-transform duration-[var(--duration-fast)] group-hover:-translate-y-px group-hover:translate-x-px"
              aria-hidden
            />
          </Link>
        </Row>

        <div hidden={mode !== "agent"} className="flex flex-col gap-2.5">
          <Row>
            <Field label="作業フォルダ">
              <span className="inline-flex items-center">
                <button
                  type="button"
                  ref={wsChip}
                  onClick={() => setWsPickerOpen(true)}
                  aria-label={`作業フォルダ: ${workspace ? workspace.folderName : "マイドライブ"}`}
                  title="エージェントが作業するワークスペースの場所を選ぶ"
                  className={cn(
                    OPTION,
                    workspace
                      ? "rounded-r-none border-r-0 border-[var(--season-summer)]/50 bg-[var(--season-summer)]/[0.1] text-foreground"
                      : "text-foreground/80",
                  )}
                >
                  <HardDrive className="size-3.5 shrink-0 text-[var(--season-summer)]" aria-hidden />
                  <span className="max-w-[160px] truncate">
                    {workspace ? workspace.folderName : "マイドライブ"}
                  </span>
                  {workspace ? null : (
                    <ChevronDown className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />
                  )}
                </button>
                {workspace ? (
                  <button
                    type="button"
                    onClick={() => {
                      onWorkspaceChange(null);
                      wsChip.current?.focus();
                    }}
                    aria-label="作業フォルダをマイドライブに戻す"
                    title="マイドライブに戻す"
                    className="inline-flex h-8 items-center rounded-r-full pointer-coarse:h-10 border border-l-0 border-[var(--season-summer)]/50 bg-[var(--season-summer)]/[0.1] pl-1 pr-2.5 text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <X className="size-3.5" aria-hidden />
                  </button>
                ) : null}
              </span>
            </Field>
            <Field label="承認" labelId="home-approval-label" className="sm:ml-auto">
              <div
                role="radiogroup"
                aria-labelledby="home-approval-label"
                aria-describedby="home-approval-description"
                className="inline-flex gap-0.5 rounded-full border border-border/70 bg-background/70 p-0.5"
              >
                {APPROVAL_MODES.map((m) => {
                  const active = m.mode === approvalMode;
                  const Icon = m.icon;
                  // 組織が禁じている全自動は、並びには残して選べない形で見せる（何が選べないかが分かる）。
                  const forbidden = m.mode === "bypass" && !bypassAllowed;
                  const i = approvalKeys.indexOf(m.mode);
                  return (
                    <button
                      key={m.mode}
                      ref={forbidden ? undefined : approvalRoving.ref(i)}
                      type="button"
                      role="radio"
                      aria-checked={active}
                      disabled={forbidden}
                      tabIndex={forbidden ? -1 : approvalRoving.tabIndex(i)}
                      title={forbidden ? "組織の設定で、全自動は使えません" : m.description}
                      data-testid={`home-approval-${m.mode}`}
                      onClick={() => onApprovalModeChange(m.mode)}
                      onKeyDown={forbidden ? undefined : approvalRoving.onKeyDown(i)}
                      className={cn(
                        "relative inline-flex h-7 items-center gap-1 whitespace-nowrap rounded-full px-2.5 text-xs outline-none pointer-coarse:h-9 focus-visible:ring-2 focus-visible:ring-ring",
                        "transition-[color,background-color,scale] duration-[var(--duration-normal)] ease-[var(--ease-standard)] enabled:active:scale-[0.96]",
                        "disabled:cursor-not-allowed disabled:opacity-60",
                        active
                          ? m.danger
                            ? cn("font-medium", DANGER_TEXT)
                            : "font-medium text-foreground"
                          : "text-muted-foreground enabled:hover:bg-foreground/[0.05] enabled:hover:text-foreground",
                      )}
                    >
                      {active ? (
                        <ActiveIndicator
                          layoutId={`home-approval-thumb-${uid}`}
                          className={cn(
                            "absolute inset-0 rounded-full shadow-xs ring-1 transition-colors duration-[var(--duration-normal)]",
                            m.danger ? "bg-destructive/10 ring-destructive/35" : cn(THUMB_SURFACE, "ring-border"),
                          )}
                        />
                      ) : null}
                      {/* アイコンは currentColor で描くので、色は包みで当てる（定義の型は className だけ受ける）。 */}
                      <span
                        className="relative z-[1] inline-flex transition-colors duration-[var(--duration-normal)]"
                        style={active ? { color: APPROVAL_TONE[m.mode] } : undefined}
                        aria-hidden
                      >
                        {/* 組織が禁じているものは鍵で示す（薄いだけだと、なぜ選べないかが分からない）。 */}
                        {forbidden ? <Lock className="size-3.5 shrink-0" /> : <Icon className="size-3.5 shrink-0" />}
                      </span>
                      <span className="relative z-[1]">{m.label}</span>
                    </button>
                  );
                })}
              </div>
            </Field>
          </Row>
          {/* 選んでいる承認モードで何が起きるかを常に文字で出す（ホバーの無いタッチ端末でも分かる）。
              選び直すたびに出し直して、変わったことを目で追えるようにする。 */}
          <p
            key={approvalMode}
            id="home-approval-description"
            className={cn(
              "shiki-rise flex items-start gap-1.5 border-t border-border/60 pt-2 text-xs leading-5 [--rise-duration:180ms]",
              approval.danger ? DANGER_TEXT : "text-muted-foreground",
            )}
          >
            <span className="mt-[3px] inline-flex shrink-0" style={{ color: APPROVAL_TONE[approvalMode] }} aria-hidden>
              <ApprovalIcon className="size-3.5" />
            </span>
            <span>
              {approval.description}
              {bypassAllowed ? null : (
                <span className="text-muted-foreground">。全自動は組織の設定で使えません</span>
              )}
            </span>
          </p>
        </div>

        <Row
          ref={createRow}
          hidden={mode !== "create"}
          role="radiogroup"
          aria-label="作るもの"
          onScroll={updateCreateEdges}
          // スマホは折り返さずに横へ流す（2 段に積まない）。選んだ面の枠が上下で切れないよう少し余白を持たせる。
          className={cn(
            "gap-x-1 max-sm:-mx-1 max-sm:-my-0.5 max-sm:flex-nowrap max-sm:overflow-x-auto max-sm:px-1 max-sm:py-0.5 max-sm:[scrollbar-width:none]",
            createEdges.start && createEdges.end
              ? "max-sm:[mask-image:linear-gradient(to_right,transparent,black_12%,black_85%,transparent)]"
              : createEdges.start
                ? "max-sm:[mask-image:linear-gradient(to_right,transparent,black_12%)]"
                : createEdges.end
                  ? "max-sm:[mask-image:linear-gradient(to_right,black_85%,transparent)]"
                  : null,
          )}
        >
          {CREATE_KINDS.map((k, i) => {
            const active = k.key === createKind;
            const Icon = k.icon;
            return (
              <button
                key={k.key}
                ref={createRoving.ref(i)}
                type="button"
                role="radio"
                aria-checked={active}
                tabIndex={createRoving.tabIndex(i)}
                data-testid={`home-create-${k.key}`}
                onClick={(e) => {
                  onCreateKindChange(k.key);
                  // ポインタで選んだときだけ入力欄へ移る（キーボードでは並びの中を矢印で移り続けられるように）。
                  if (e.detail > 0) onPicked?.();
                }}
                onKeyDown={createRoving.onKeyDown(i)}
                className={cn(
                  "relative inline-flex h-8 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full px-3 text-[12.5px] outline-none pointer-coarse:h-10 focus-visible:ring-2 focus-visible:ring-ring",
                  "transition-[color,background-color,scale] duration-[var(--duration-normal)] ease-[var(--ease-standard)] active:scale-[0.96]",
                  active
                    ? "font-medium text-foreground"
                    : "text-foreground/65 hover:bg-foreground/[0.05] hover:text-foreground",
                )}
              >
                {active ? (
                  <ActiveIndicator
                    layoutId={`home-create-thumb-${uid}`}
                    className={cn("absolute inset-0 rounded-full shadow-xs ring-1 ring-[var(--season-autumn)]/50", THUMB_SURFACE)}
                  />
                ) : null}
                <Icon
                  className="relative z-[1] size-3.5 shrink-0 transition-colors duration-[var(--duration-normal)]"
                  style={active ? { color: "var(--season-autumn)" } : undefined}
                  aria-hidden
                />
                <span className="relative z-[1]">{k.label}</span>
              </button>
            );
          })}
        </Row>
        {/* その種類のテンプレート（無ければ出さない・#1482）。 */}
        <div hidden={mode !== "create"} className="mt-2.5">
          <TemplateStrip
            templates={templates}
            selected={template}
            onSelect={onTemplateChange}
            orgTemplates={orgTemplates}
            selectedOrg={orgTemplate}
            onSelectOrg={onOrgTemplateChange}
          />
        </div>

        <FolderPicker
          open={wsPickerOpen}
          onOpenChange={setWsPickerOpen}
          purpose="workspace"
          onSelect={(f) => onWorkspaceChange({ mode: f.mode, folderId: f.id, folderName: f.name })}
        />
        <FolderPicker
          open={searchPickerOpen}
          onOpenChange={setSearchPickerOpen}
          purpose="search"
          onSelect={(f) => onSearchFolderChange({ id: f.id, name: f.name })}
        />
      </div>
    </AutoHeight>
  );
}

/// トレイの中の丸いチップ（作業フォルダ・探すフォルダ）。
const OPTION =
  "inline-flex h-8 items-center gap-1.5 whitespace-nowrap rounded-full border border-border bg-card px-3 text-[12.5px] shadow-xs outline-none pointer-coarse:h-10 " +
  "transition-[color,border-color,box-shadow,scale] duration-[var(--duration-fast)] ease-[var(--ease-standard)] " +
  "hover:border-foreground/20 hover:text-foreground hover:shadow-sm active:scale-[0.97] focus-visible:ring-2 focus-visible:ring-ring";

/// トレイの 1 段。どのモードの段も 1 行の高さを揃え、モードを行き来しても高さが変わらないようにする。
/// 表示に戻るたびに浮かせて出す（`shiki-rise` は display が戻ると再生される）。
function Row({
  ref,
  hidden = false,
  className,
  children,
  ...aria
}: {
  ref?: React.Ref<HTMLDivElement>;
  hidden?: boolean;
  className?: string;
  children: React.ReactNode;
  role?: string;
  "aria-label"?: string;
  onScroll?: React.UIEventHandler<HTMLDivElement>;
}) {
  return (
    <div
      ref={ref}
      hidden={hidden}
      {...aria}
      // 段の入れ替えは短く出す（高さが伸びる間に中身が空いて見える時間を作らない）。
      className={cn(
        "shiki-rise flex min-h-8 flex-wrap items-center gap-x-3 gap-y-2 [--rise-duration:160ms]",
        className,
      )}
    >
      {children}
    </div>
  );
}

/// 見出し＋操作の組。見出しはスマホでも出す（無いと、並んだ選択肢が何を選ぶものか分からない）。
function Field({
  label,
  labelId,
  className,
  children,
}: {
  label: string;
  labelId?: string;
  className?: string;
  children: React.ReactNode;
}) {
  return (
    <span className={cn("inline-flex items-center gap-2", className)}>
      <span id={labelId} className="shrink-0 text-xs text-muted-foreground">
        {label}
      </span>
      {children}
    </span>
  );
}

/// 中身の高さに合わせて滑らかに伸び縮みする枠。最初の 1 回は測るだけで動かさない（開いた瞬間に伸びない）。
/// 幅が変わったせい（ウィンドウのリサイズ・折り返しの変化）で高さが変わったときは、動かさずにすぐ合わせる
/// （リサイズの間じゅう毎フレーム遷移を掛け直して、下の段を遅れて引きずらない）。
function AutoHeight({ className, children }: { className?: string; children: React.ReactNode }) {
  const inner = React.useRef<HTMLDivElement>(null);
  const [box, setBox] = React.useState<{ height: number; instant: boolean } | null>(null);
  const [ready, setReady] = React.useState(false);

  React.useLayoutEffect(() => {
    const el = inner.current;
    if (!el) return;
    let width = el.offsetWidth;
    const measure = () => {
      const w = el.offsetWidth;
      // 隠れていた（幅 0）ところから出てきたときは、リサイズではないので伸ばして見せる。
      const instant = width !== 0 && w !== 0 && w !== width;
      width = w;
      const height = el.offsetHeight;
      setBox((prev) => (prev && prev.height === height && prev.instant === instant ? prev : { height, instant }));
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    const raf = requestAnimationFrame(() => setReady(true));
    return () => {
      ro.disconnect();
      cancelAnimationFrame(raf);
    };
  }, []);

  return (
    <div
      className={cn(
        "overflow-hidden",
        ready && !box?.instant && "transition-[height] duration-[260ms] ease-[var(--ease-standard)]",
        className,
      )}
      style={box === null ? undefined : { height: box.height }}
    >
      <div ref={inner}>{children}</div>
    </div>
  );
}
