"use client";

/// スライドエディタのツールバー（アプリ側・砂箱エディタをコマンドで操作する）。
///
/// GrapesJS 既定のパネル UI は使わず、アプリのデザインシステムで操作面を作る。砂箱から届く
/// 選択・書式の状態（[`EditorState`]）で各ボタンの有効/押下を出し分ける。
///
/// 並び: 元に戻す/やり直す ｜ 挿入 ｜ テキストの種類・文字サイズ ｜ 太字/斜体/下線/取り消し線 ｜
/// 文字色・揃え・塗り ｜ 要素の複製/削除 … 右端にスライドの背景とデッキのテーマ。

import {
  AlignCenter,
  AlignLeft,
  AlignRight,
  Baseline,
  Bold,
  ChartBarBig,
  ChartColumn,
  ChartGantt,
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Columns2,
  Copy,
  HardDrive,
  Hash,
  Heading1,
  Heading2,
  Heading3,
  ImageIcon,
  Italic,
  LayoutTemplate,
  List,
  ListOrdered,
  MessageSquareText,
  Minus,
  PaintBucket,
  Palette,
  PanelTop,
  Plus,
  Quote,
  Redo2,
  Sigma,
  Square,
  Strikethrough,
  Table2,
  Tag,
  TextQuote,
  Trash2,
  Type,
  Underline,
  Undo2,
  Upload,
  type LucideIcon,
} from "lucide-react";
import * as React from "react";

import type { EditorController } from "@/components/slides/slide-editor-host";
import {
  keepCanvasFocus,
  type EditorState,
  type TextKind,
} from "@/components/slides/editor-bridge";
import { FigureControl } from "@/components/slides/slide-figure-control";
import {
  ImageAltControl,
  ImageReplaceControl,
} from "@/components/slides/slide-image-alt";
import { LayoutGallery } from "@/components/slides/slide-filmstrip";
import { TableControl } from "@/components/slides/slide-table-control";
import type { DeckChrome } from "@/components/slides/use-slides";
import { Button } from "@/components/ui/button";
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
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Switch } from "@/components/ui/switch";
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import {
  FOOTER_MAX_CHARS,
  SLIDE_THEMES,
  type SlideTheme,
} from "@/lib/slides/design";
import { INSERT_BLOCKS } from "@/lib/slides/layouts";
import { cn } from "@/lib/utils";
import { shortcutLabel, useModKeyLabel } from "@/hooks/use-mod-key";

const INSERT_ICONS: Record<string, LucideIcon> = {
  heading: Heading2,
  subheading: Heading3,
  text: Type,
  list: List,
  numbered: ListOrdered,
  card: Square,
  stat: Hash,
  columns: Columns2,
  table: Table2,
  quote: Quote,
  "heading-bar": PanelTop,
  statement: MessageSquareText,
  chart: ChartColumn,
  hbars: ChartBarBig,
  gantt: ChartGantt,
  breakdown: Sigma,
  takeaway: TextQuote,
  tag: Tag,
  divider: Minus,
};

/// 挿入メニューの並び。文字 / 箱 / 強調・図（サブメニュー）/ 装飾の群に分け、項目が多い強調と図は
/// サブメニューに畳んでメニューの丈をスライドの上に被らない高さに抑える。
const INSERT_GROUPS: readonly (readonly string[])[] = [
  ["heading", "subheading", "text", "list", "numbered"],
  ["card", "stat", "columns", "table", "quote"],
];
const INSERT_SUBMENUS: readonly {
  label: string;
  icon: LucideIcon;
  ids: readonly string[];
  testId: string;
}[] = [
  {
    label: "強調",
    icon: PanelTop,
    ids: ["heading-bar", "statement", "takeaway"],
    testId: "slide-insert-emphasis",
  },
  {
    label: "図",
    icon: ChartColumn,
    ids: ["chart", "hbars", "gantt", "breakdown"],
    testId: "slide-insert-figures",
  },
];
/// 上のどれにも入れていないブロック（タグ・区切り線など）。新しいブロックがメニューから漏れないよう残りを並べる。
const INSERT_TAIL: readonly string[] = INSERT_BLOCKS.map((b) => b.id).filter(
  (id) =>
    !INSERT_GROUPS.some((g) => g.includes(id)) &&
    !INSERT_SUBMENUS.some((m) => m.ids.includes(id)),
);

const TEXT_KINDS: { tag: TextKind; label: string; icon: LucideIcon }[] = [
  { tag: "h1", label: "タイトル", icon: Heading1 },
  { tag: "h2", label: "見出し", icon: Heading2 },
  { tag: "h3", label: "小見出し", icon: Heading3 },
  { tag: "p", label: "本文", icon: Type },
];

/// 文字の揃え（`match` は要素の text-align の値のうち、その揃えとみなすもの）。
const TEXT_ALIGNS: {
  value: string;
  label: string;
  icon: LucideIcon;
  match: string[];
}[] = [
  { value: "left", label: "左揃え", icon: AlignLeft, match: ["left", "start"] },
  { value: "center", label: "中央揃え", icon: AlignCenter, match: ["center"] },
  {
    value: "right",
    label: "右揃え",
    icon: AlignRight,
    match: ["right", "end"],
  },
];

const FONT_SIZES = [
  14, 16, 18, 20, 22, 24, 26, 28, 32, 36, 40, 44, 48, 56, 64, 72, 88, 96, 120,
];

/// 色の候補（テーマの色は CSS 変数で指定し、テーマを替えると追従する）。
function themeSwatches(
  theme: SlideTheme,
): { label: string; value: string; display: string }[] {
  return [
    {
      label: "見出しの色",
      value: "var(--slide-heading)",
      display: theme.heading,
    },
    { label: "本文の色", value: "var(--slide-fg)", display: theme.fg },
    {
      label: "アクセント",
      value: "var(--slide-accent)",
      display: theme.accent,
    },
    { label: "補助の色", value: "var(--slide-muted)", display: theme.muted },
    {
      label: "淡いアクセント",
      value: "var(--slide-accent-soft)",
      display: theme.accentSoft,
    },
    { label: "面の色", value: "var(--slide-surface)", display: theme.surface },
  ];
}

/// 標準色（テーマ色と同じ 6 列で 2 段: 無彩色 4・赤・橙／黄・緑・青緑・青・紫・桃）。
const STANDARD_COLORS = [
  "#ffffff",
  "#e2e8f0",
  "#78716c",
  "#0f172a",
  "#dc2626",
  "#ea580c",
  "#ca8a04",
  "#16a34a",
  "#0891b2",
  "#2563eb",
  "#7c3aed",
  "#db2777",
];

function ToolButton({
  label,
  shortcut,
  icon: Icon,
  onClick,
  disabled,
  active,
  testId,
  className,
}: {
  label: string;
  shortcut?: string;
  icon: LucideIcon;
  onClick: () => void;
  disabled?: boolean;
  active?: boolean;
  testId?: string;
  className?: string;
}) {
  const mod = useModKeyLabel();
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="icon"
          aria-label={label}
          aria-pressed={active === undefined ? undefined : active}
          disabled={disabled}
          // ツールバーを押してもキャンバスのテキスト選択（RTE）を失わない。
          onMouseDown={(e) => e.preventDefault()}
          onClick={onClick}
          data-testid={testId}
          className={cn(
            "size-8 shrink-0 text-foreground/75 hover:text-foreground",
            active && "bg-accent text-foreground",
            className,
          )}
        >
          <Icon className="size-[17px]" aria-hidden />
        </Button>
      </TooltipTrigger>
      <TooltipContent side="bottom">
        {label}
        {shortcut ? (
          <span className="ml-2 opacity-60">
            {shortcutLabel(shortcut, mod)}
          </span>
        ) : null}
      </TooltipContent>
    </Tooltip>
  );
}

/// 色を比べられる形（`#rrggbb`）にする。`#rgb`・`#rrggbb`・不透明な `rgb()`/`rgba()` を読み、
/// 透明・半透明・それ以外の書き方（グラデーション・変数など）は null（どの見本とも一致させない）。
export function colorKey(value: string | null | undefined): string | null {
  const v = (value ?? "").trim().toLowerCase();
  const hex = /^#([0-9a-f]{3}|[0-9a-f]{6})$/.exec(v);
  if (hex) {
    const h = hex[1];
    return h.length === 3
      ? `#${h[0]}${h[0]}${h[1]}${h[1]}${h[2]}${h[2]}`
      : `#${h}`;
  }
  const rgb =
    /^rgba?\(\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*(\d{1,3})\s*(?:,\s*([\d.]+)\s*)?\)$/.exec(
      v,
    );
  if (!rgb || (rgb[4] !== undefined && Number(rgb[4]) < 1)) return null;
  const parts = rgb.slice(1, 4).map(Number);
  if (parts.some((n) => n > 255)) return null;
  return `#${parts.map((n) => n.toString(16).padStart(2, "0")).join("")}`;
}

/// 見本の上に重ねる印の色（明るい色には濃い印、暗い色には白い印）。
function markColor(key: string): string {
  const [r, g, b] = [1, 3, 5].map(
    (i) => parseInt(key.slice(i, i + 2), 16) / 255,
  );
  return 0.299 * r + 0.587 * g + 0.114 * b > 0.6 ? "#0f172a" : "#ffffff";
}

/// 狭いツールバーで、揃えの 3 つのボタンの代わりに置くメニュー（ボタンにはいまの揃えを出す）。
function AlignMenu({
  current,
  disabled,
  onPick,
}: {
  current: (typeof TEXT_ALIGNS)[number] | undefined;
  disabled: boolean;
  onPick: (value: string) => void;
}) {
  const Icon = (current ?? TEXT_ALIGNS[0]).icon;
  return (
    <DropdownMenu>
      <Tooltip>
        <TooltipTrigger asChild>
          <DropdownMenuTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={disabled}
              aria-label="揃え"
              onMouseDown={(e) => e.preventDefault()}
              className="h-8 shrink-0 gap-0.5 px-1.5 text-foreground/75 hover:text-foreground"
              data-testid="slide-align"
            >
              <Icon className="size-[17px]" aria-hidden />
              <ChevronDown className="size-3 opacity-60" aria-hidden />
            </Button>
          </DropdownMenuTrigger>
        </TooltipTrigger>
        <TooltipContent side="bottom">揃え</TooltipContent>
      </Tooltip>
      <DropdownMenuContent
        align="start"
        className="w-40"
        onCloseAutoFocus={(e) => e.preventDefault()}
      >
        {TEXT_ALIGNS.map((a) => (
          <DropdownMenuCheckboxItem
            key={a.value}
            checked={a === current}
            onSelect={() => onPick(a.value)}
            data-testid={`slide-align-${a.value}`}
          >
            <a.icon className="size-4" aria-hidden />
            {a.label}
          </DropdownMenuCheckboxItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/// 要素の幅が `px` 未満か。幅が変わるたびに測り直す。
function useNarrower(ref: React.RefObject<HTMLDivElement | null>, px: number) {
  const [narrow, setNarrow] = React.useState(false);
  React.useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setNarrow(el.clientWidth < px);
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref, px]);
  return narrow;
}

/// 右端の「レイアウト・背景・テーマ」を開くボタン。ツールバーが狭いときは名前を隠してアイコンだけにし、
/// 書式のボタンに幅を譲る（名前はツールチップと読み上げで伝える）。開閉の props は Popover から受け取り、
/// そのままボタンに渡す。
function PanelTrigger({
  compact,
  label,
  children,
  className,
  ...props
}: React.ComponentProps<typeof Button> & { compact: boolean; label: string }) {
  const button = (
    <Button
      type="button"
      variant="ghost"
      size="sm"
      aria-label={compact ? label : undefined}
      className={cn(
        "h-8 shrink-0 gap-1.5 text-[13px]",
        compact ? "px-2" : "px-2.5",
        className,
      )}
      {...props}
    >
      {children}
      {compact ? null : label}
    </Button>
  );
  if (!compact) return button;
  return (
    <Tooltip>
      <TooltipTrigger asChild>{button}</TooltipTrigger>
      <TooltipContent side="bottom">{label}</TooltipContent>
    </Tooltip>
  );
}

/// 書式の列と右端の操作が名前付きで 1 行に収まる、ツールバーの幅（何も選んでいないときの実測）。
const TOOLBAR_FULL_PX = 1140;
/// これより狭いツールバーでは、揃えの 3 つを 1 つのメニューにまとめ、テキストの種類の欄も詰める。
const TOOLBAR_TIGHT_PX = 900;

/// 横に流れる列の、左右に続きがあるか（スクロールの余り）。幅・中身・位置が変わるたびに測り直す。
function useOverflow(ref: React.RefObject<HTMLDivElement | null>) {
  const [edges, setEdges] = React.useState({ left: false, right: false });
  const measure = React.useCallback(() => {
    const el = ref.current;
    if (!el) return;
    const left = el.scrollLeft > 1;
    const right = el.scrollLeft + el.clientWidth < el.scrollWidth - 1;
    setEdges((e) =>
      e.left === left && e.right === right ? e : { left, right },
    );
  }, [ref]);
  React.useEffect(() => {
    const el = ref.current;
    if (!el) return;
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    for (const c of Array.from(el.children)) ro.observe(c);
    el.addEventListener("scroll", measure, { passive: true });
    return () => {
      ro.disconnect();
      el.removeEventListener("scroll", measure);
    };
  }, [ref, measure]);
  // 選択に応じて出入りする部品（図・表の操作）で中身の幅が変わるので、描き直しのたびにも測る。
  React.useEffect(measure);
  return edges;
}

/// ツールバーの中を ←→（端で折り返す）と Home / End でボタン間を移る（ARIA の toolbar の作法）。
/// Tab の順はそのまま。ポータルで外に出したポップオーバーの中のキーは React の木を伝って届くので、
/// DOM の上でツールバーの中にあるボタンからのキーだけを扱う。
function moveToolbarFocus(e: React.KeyboardEvent<HTMLDivElement>) {
  if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
  if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) return;
  const from = e.target;
  if (!(from instanceof HTMLButtonElement) || !e.currentTarget.contains(from))
    return;
  const items = Array.from(
    e.currentTarget.querySelectorAll<HTMLButtonElement>(
      "button:not(:disabled):not([tabindex='-1'])",
    ),
  );
  const at = items.indexOf(from);
  if (at < 0 || items.length === 0) return;
  const n = items.length;
  const to =
    e.key === "Home"
      ? 0
      : e.key === "End"
        ? n - 1
        : (at + (e.key === "ArrowRight" ? 1 : -1) + n) % n;
  e.preventDefault();
  items[to].focus();
}

/// 流れて隠れた側へ送るボタン（列の端に重ねる）。キーボードでは各ボタンへの移動で列が送られるので、
/// タブ順には入れない。
function ScrollNudge({
  side,
  onClick,
}: {
  side: "left" | "right";
  onClick: () => void;
}) {
  const Icon = side === "left" ? ChevronLeft : ChevronRight;
  return (
    <button
      type="button"
      tabIndex={-1}
      aria-label={side === "left" ? "前のツールを表示" : "続きのツールを表示"}
      onMouseDown={(e) => e.preventDefault()}
      onClick={onClick}
      className={cn(
        "absolute top-1/2 z-10 grid size-6 -translate-y-1/2 place-items-center rounded-full border border-border bg-background text-foreground/70 shadow-sm transition-colors hover:bg-accent hover:text-foreground",
        side === "left" ? "left-0" : "right-0",
      )}
      data-testid={`slide-toolbar-scroll-${side}`}
    >
      <Icon className="size-3.5" aria-hidden />
    </button>
  );
}

const Divider = () => (
  <div className="mx-1 h-5 w-px shrink-0 bg-border" aria-hidden />
);

/// 色見本のグリッド（テーマ色＋標準色＋なし）。いまの色（current）と同じ見本に印を付ける
/// （同じ色の見本が複数あれば最初の 1 つだけ。テーマ色を先に見る）。
function ColorGrid({
  theme,
  onPick,
  noneLabel,
  testId,
  current,
  noneActive,
}: {
  theme: SlideTheme;
  onPick: (value: string | null) => void;
  noneLabel?: string;
  testId?: string;
  current?: string | null;
  /// 「なし」（既定に戻す）がいまの状態か。そうなら押しても変わらないので押せなくする。
  noneActive?: boolean;
}) {
  const key = colorKey(current);
  const swatches = themeSwatches(theme);
  const hit = key
    ? (swatches.find((s) => colorKey(s.display) === key)?.value ??
      STANDARD_COLORS.find((c) => colorKey(c) === key))
    : undefined;
  return (
    <div className="space-y-3" data-testid={testId}>
      <div>
        <div className="mb-1.5 text-xs font-medium text-muted-foreground">
          テーマ
        </div>
        <div className="grid grid-cols-6 gap-1.5">
          {themeSwatches(theme).map((s) => (
            <Swatch
              key={s.value}
              label={s.label}
              color={s.display}
              selected={hit === s.value}
              onClick={() => onPick(s.value)}
            />
          ))}
        </div>
      </div>
      <div>
        <div className="mb-1.5 text-xs font-medium text-muted-foreground">
          標準
        </div>
        <div className="grid grid-cols-6 gap-1.5">
          {STANDARD_COLORS.map((c) => (
            <Swatch
              key={c}
              label={c}
              color={c}
              selected={hit === c}
              onClick={() => onPick(c)}
            />
          ))}
        </div>
      </div>
      {noneLabel ? (
        <Button
          type="button"
          variant="outline"
          size="sm"
          // いまの状態なら押しても変わらないので押せなくするが、薄くはしない（押せないボタンではなく
          // 「いまこれ」の印として見せる。色見本の選択と同じくチェックを付ける）。
          className={cn(
            "w-full",
            noneActive &&
              "disabled:opacity-100 border-primary/50 text-foreground",
          )}
          disabled={noneActive}
          aria-pressed={noneActive}
          onClick={() => onPick(null)}
        >
          {noneActive ? (
            <Check className="size-3.5" strokeWidth={3} aria-hidden />
          ) : null}
          {noneLabel}
        </Button>
      ) : null}
    </div>
  );
}

/// 色のポップオーバーを開いたら、いまの色の見本へフォーカスを置く（無ければポップオーバー自体）。
/// 既定の「最初の見本」へ置くと、そのフォーカス枠が選択の印と見分けにくい。
/// 押せない印（テーマの背景のままの「戻す」）にはフォーカスが乗らないので飛ばす。
function focusCurrentSwatch(e: Event) {
  e.preventDefault();
  const root = e.currentTarget as HTMLElement | null;
  const current = root?.querySelector<HTMLElement>(
    '[aria-pressed="true"]:not(:disabled)',
  );
  (current ?? root)?.focus();
}

function Swatch({
  label,
  color,
  selected,
  onClick,
}: {
  label: string;
  color: string;
  selected?: boolean;
  onClick: () => void;
}) {
  const key = colorKey(color);
  return (
    <button
      type="button"
      title={label}
      aria-label={label}
      aria-pressed={selected}
      onMouseDown={(e) => e.preventDefault()}
      onClick={onClick}
      className={cn(
        "grid size-7 place-items-center rounded-md border border-black/15 shadow-xs transition-transform dark:border-white/40 hover:scale-110 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
        selected && "ring-2 ring-primary ring-offset-2 ring-offset-popover",
      )}
      style={{ background: color }}
    >
      {selected ? (
        <Check
          className="size-3.5"
          strokeWidth={3}
          style={{ color: key ? markColor(key) : undefined }}
          aria-hidden
        />
      ) : null}
    </button>
  );
}

/// テーマの見本（ミニプレビュー）。
export function ThemePreview({
  theme,
  className,
}: {
  theme: SlideTheme;
  className?: string;
}) {
  return (
    <div
      className={cn(
        "relative aspect-video w-full overflow-hidden rounded-md border border-black/10 dark:border-white/20",
        className,
      )}
      style={{ background: theme.bg }}
      aria-hidden
    >
      <div
        className="absolute left-[10%] top-[20%] h-[5%] w-[16%] rounded-full"
        style={{ background: theme.accent }}
      />
      <div
        className="absolute left-[10%] top-[32%] text-[11px] font-bold leading-none"
        style={{ color: theme.heading, fontFamily: theme.fontHeading }}
      >
        タイトル
      </div>
      <div
        className="absolute left-[10%] top-[64%] h-[5%] w-[55%] rounded-full"
        style={{ background: theme.muted, opacity: 0.5 }}
      />
      <div
        className="absolute left-[10%] top-[76%] h-[5%] w-[40%] rounded-full"
        style={{ background: theme.muted, opacity: 0.35 }}
      />
      <div
        className="absolute inset-y-0 right-0 w-[26%]"
        style={{ background: theme.panel ?? theme.accent }}
      />
      <div
        className="absolute right-[7%] top-[40%] h-[5%] w-[12%] rounded-full"
        style={{ background: theme.panelFg ?? theme.accentFg, opacity: 0.85 }}
      />
    </div>
  );
}

/// フッターの入力。打鍵ごとにデッキへ書くと全サムネイルが描き直されるので、手元で持ち、
/// 打ち終えて少し経つか、フォーカスを外したときに確定する。
function FooterInput({
  value,
  onCommit,
}: {
  value: string;
  onCommit: (footer: string) => void;
}) {
  const [draft, setDraft] = React.useState(value);
  const editing = React.useRef(false);
  const timer = React.useRef<number | null>(null);
  const commitRef = React.useRef(onCommit);
  commitRef.current = onCommit;
  // 他の人の変更は、入力中でなければ取り込む。
  React.useEffect(() => {
    if (!editing.current) setDraft(value);
  }, [value]);
  const flush = React.useCallback((next: string) => {
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = null;
    commitRef.current(next);
  }, []);
  // 閉じる・アンマウントの前に、確定していない入力を書く。
  const draftRef = React.useRef(draft);
  draftRef.current = draft;
  React.useEffect(
    () => () => {
      if (timer.current !== null) flush(draftRef.current);
    },
    [flush],
  );
  return (
    <Input
      value={draft}
      onFocus={() => (editing.current = true)}
      onChange={(e) => {
        const next = e.target.value;
        setDraft(next);
        if (timer.current !== null) window.clearTimeout(timer.current);
        timer.current = window.setTimeout(() => flush(next), 400);
      }}
      onBlur={() => {
        editing.current = false;
        if (timer.current !== null) flush(draftRef.current);
      }}
      onKeyDown={(e) => {
        if (e.key === "Enter") flush(draftRef.current);
      }}
      maxLength={FOOTER_MAX_CHARS}
      placeholder="フッター（資料名・著作権表記など）"
      aria-label="フッター"
      className="h-8 text-sm"
      data-testid="slide-footer-input"
    />
  );
}

/// テーマ選択（デッキ全体）。枠（ページ番号・フッター）の設定も同じ場所に置く。
export function ThemePicker({
  theme,
  onChange,
  trigger,
  chrome,
  onChromeChange,
  dismiss,
}: {
  theme: SlideTheme;
  onChange: (id: string) => void;
  trigger: React.ReactNode;
  chrome?: DeckChrome;
  onChromeChange?: (patch: { footer?: string; pageNumbers?: boolean }) => void;
  /// 増えたら閉じる（キャンバスを押した・Escape を押した合図）。
  dismiss?: number;
}) {
  const [open, setOpen] = React.useState(false);
  React.useEffect(() => setOpen(false), [dismiss]);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>{trigger}</PopoverTrigger>
      <PopoverContent
        align="end"
        className="w-[22rem] p-3"
        onCloseAutoFocus={keepCanvasFocus}
        data-testid="slide-theme-picker"
      >
        <div className="grid grid-cols-3 gap-2">
          {SLIDE_THEMES.map((t) => (
            <button
              key={t.id}
              type="button"
              onClick={() => onChange(t.id)}
              aria-pressed={t.id === theme.id}
              data-testid={`slide-theme-${t.id}`}
              className="group rounded-lg p-1 text-left transition-colors hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              <div className="relative">
                <ThemePreview
                  theme={t}
                  className={cn(
                    t.id === theme.id &&
                      "ring-2 ring-primary ring-offset-2 ring-offset-popover",
                  )}
                />
                {t.id === theme.id ? (
                  <span className="absolute -right-1 -top-1 grid size-4 place-items-center rounded-full bg-primary text-primary-foreground shadow-sm">
                    <Check className="size-2.5" strokeWidth={3.5} aria-hidden />
                  </span>
                ) : null}
              </div>
              <div
                className={cn(
                  "mt-1.5 truncate px-0.5 text-xs",
                  t.id === theme.id
                    ? "font-medium text-foreground"
                    : "text-foreground/75",
                )}
              >
                {t.name}
              </div>
            </button>
          ))}
        </div>
        {chrome && onChromeChange ? (
          <div className="mt-3 space-y-2.5 border-t border-border/70 pt-3">
            <label className="flex items-center justify-between gap-3 text-sm">
              ページ番号
              <Switch
                checked={chrome.pageNumbers}
                onCheckedChange={(on) => onChromeChange({ pageNumbers: on })}
                data-testid="slide-page-numbers"
              />
            </label>
            <FooterInput
              value={chrome.footer ?? ""}
              onCommit={(footer) => onChromeChange({ footer })}
            />
          </div>
        ) : null}
      </PopoverContent>
    </Popover>
  );
}

export function SlideToolbar({
  state,
  dismiss,
  controller,
  theme,
  onThemeChange,
  chrome,
  onChromeChange,
  bgSwatch,
  slideBg = null,
  onSlideBgChange,
  hasSlide = true,
  currentLayout = null,
  onRelayout,
  image,
}: {
  state: EditorState | null;
  /// キャンバスを押した・Escape を押した合図（増えたら開いているポップオーバーを閉じる）。
  dismiss?: number;
  controller: React.MutableRefObject<EditorController | null>;
  theme: SlideTheme;
  onThemeChange: (id: string) => void;
  /// デッキの枠（ページ番号・フッター）とその変更。
  chrome?: DeckChrome;
  onChromeChange?: (patch: { footer?: string; pageNumbers?: boolean }) => void;
  /// 背景の見本（いまのスライドの地として見えるもの・CSS の background 値）。
  bgSwatch: string;
  /// スライドに指定した背景色（null = テーマの背景のまま）。色見本の印と「戻す」の可否に使う。
  slideBg?: string | null;
  onSlideBgChange: (color: string | null) => void;
  /// 編集中のスライドがある（0 枚のデッキでは挿入・背景を押せなくする）。
  hasSlide?: boolean;
  /// 編集中のスライドのレイアウト（レイアウトの一覧で印を付ける。どれとも言えなければ null）。
  currentLayout?: string | null;
  /// レイアウトを選んだ（組み直しを頼んだ直後に呼ぶ）。
  onRelayout?: (layout: string) => void;
  /// 画像の挿入（ドライブから選ぶ・コンピュータから上げる）。無ければメニューに出さない。
  image?: {
    fromDrive: () => void;
    fromComputer: () => void;
    /// 選んでいる画像を差し替える。
    /// 引数は差し替える画像（選んでいる画像）の参照。
    replaceFromDrive: (target: string) => void;
    replaceFromComputer: (target: string) => void;
    /// 選んでいる空の画像の枠に入れる。
    fillFromDrive: () => void;
    fillFromComputer: () => void;
    busy: boolean;
  };
}) {
  const sel = state?.selection ?? null;
  const c = () => controller.current;
  const insertItem = (id: string) => {
    const b = INSERT_BLOCKS.find((x) => x.id === id);
    if (!b) return null;
    const Icon = INSERT_ICONS[b.id] ?? Square;
    return (
      <DropdownMenuItem
        key={b.id}
        onSelect={() => c()?.insert(b.id)}
        data-testid={`slide-insert-${b.id}`}
      >
        <Icon aria-hidden />
        {b.label}
      </DropdownMenuItem>
    );
  };
  const text = Boolean(sel?.isText);
  // 画像を選んでいる間は、使えない文字の書式の代わりに画像の操作を並べる（見える所に出す）。
  const pickedImage = sel?.image ?? null;
  const cell = sel?.tag === "td" || sel?.tag === "th";
  const kind = TEXT_KINDS.find((k) => k.tag === sel?.tag);
  const [fillOpen, setFillOpen] = React.useState(false);
  const [colorOpen, setColorOpen] = React.useState(false);
  const [bgOpen, setBgOpen] = React.useState(false);
  const [layoutOpen, setLayoutOpen] = React.useState(false);
  const stripRef = React.useRef<HTMLDivElement>(null);
  const edges = useOverflow(stripRef);
  const rootRef = React.useRef<HTMLDivElement>(null);
  const compact = useNarrower(rootRef, TOOLBAR_FULL_PX);
  const tight = useNarrower(rootRef, TOOLBAR_TIGHT_PX);
  const align = TEXT_ALIGNS.find((a) => a.match.includes(sel?.textAlign ?? ""));
  const nudge = (dir: 1 | -1) => {
    const el = stripRef.current;
    if (el)
      el.scrollBy({
        left: dir * Math.max(120, el.clientWidth * 0.7),
        behavior: "smooth",
      });
  };
  const fade = "2.25rem";
  const stripMask = `linear-gradient(to right, ${edges.left ? `transparent, black ${fade}` : "black"}, ${
    edges.right ? `black calc(100% - ${fade}), transparent` : "black"
  })`;
  // キャンバスの中のクリック・Escape は外側クリックとして届かないので、合図で閉じる。
  React.useEffect(() => {
    setFillOpen(false);
    setColorOpen(false);
    setBgOpen(false);
    setLayoutOpen(false);
  }, [dismiss]);
  // 押せなくなった操作のポップオーバーは開いたまま残さない（選択が変わって対象が無くなった）。
  const fillable = Boolean(sel && !sel.isLayout);
  React.useEffect(() => {
    if (!text) setColorOpen(false);
  }, [text]);
  React.useEffect(() => {
    if (!fillable) setFillOpen(false);
  }, [fillable]);
  const relayoutable = hasSlide && state?.editable !== false;
  React.useEffect(() => {
    if (!hasSlide) setBgOpen(false);
    if (!relayoutable) setLayoutOpen(false);
  }, [hasSlide, relayoutable]);

  return (
    <TooltipProvider delayDuration={400}>
      <div
        ref={rootRef}
        role="toolbar"
        aria-label="スライドの編集"
        onKeyDown={moveToolbarFocus}
        className="flex min-h-11 shrink-0 items-center border-b border-border/60 bg-background/80 px-2 py-1"
        data-testid="slide-toolbar"
      >
        {/* 書式の列は狭い幅でも折り返さず 1 行で横に流す（折り返すと行末に区切り線だけが残り、縦も 3 行ぶん
            取っていた）。背景・テーマは右端に残す。流れた側は端を薄くし、送りボタンを重ねる（横に回せない
            マウスでも届くよう、縦のホイールも横送りに読み替える）。 */}
        <div className="relative flex min-w-0 flex-1 items-center">
          <div
            ref={stripRef}
            onWheel={(e) => {
              const el = stripRef.current;
              if (!el || e.deltaX !== 0 || el.scrollWidth <= el.clientWidth)
                return;
              el.scrollLeft += e.deltaY;
            }}
            className="flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto overscroll-x-contain [scrollbar-width:none] [&::-webkit-scrollbar]:hidden [&>*]:shrink-0"
            style={{ maskImage: stripMask, WebkitMaskImage: stripMask }}
            data-testid="slide-toolbar-format"
          >
            <ToolButton
              label="元に戻す"
              shortcut="⌘Z"
              icon={Undo2}
              disabled={!state?.canUndo}
              onClick={() => c()?.command("undo")}
              testId="slide-undo"
            />
            <ToolButton
              label="やり直す"
              shortcut="⇧⌘Z"
              icon={Redo2}
              disabled={!state?.canRedo}
              onClick={() => c()?.command("redo")}
              testId="slide-redo"
            />
            <Divider />

            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-8 shrink-0 gap-1 px-2.5 text-[13px] font-medium"
                  onMouseDown={(e) => e.preventDefault()}
                  disabled={!hasSlide}
                  data-testid="slide-insert"
                >
                  <Plus className="size-4" aria-hidden />
                  挿入
                  <ChevronDown className="size-3.5 opacity-60" aria-hidden />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent
                align="start"
                className="max-h-(--radix-dropdown-menu-content-available-height) w-52 overflow-y-auto"
                onCloseAutoFocus={keepCanvasFocus}
              >
                {INSERT_GROUPS.map((ids, g) => (
                  <React.Fragment key={g}>
                    {g > 0 ? <DropdownMenuSeparator /> : null}
                    {ids.map((id) => insertItem(id))}
                  </React.Fragment>
                ))}
                <DropdownMenuSeparator />
                {image ? (
                  <DropdownMenuSub>
                    <DropdownMenuSubTrigger data-testid="slide-insert-image">
                      <ImageIcon aria-hidden />
                      画像
                    </DropdownMenuSubTrigger>
                    <DropdownMenuSubContent className="w-52">
                      <DropdownMenuItem
                        onSelect={image.fromDrive}
                        data-testid="slide-insert-image-drive"
                      >
                        <HardDrive aria-hidden />
                        ドライブから選ぶ…
                      </DropdownMenuItem>
                      <DropdownMenuItem
                        onSelect={image.fromComputer}
                        disabled={image.busy}
                        data-testid="slide-insert-image-upload"
                      >
                        <Upload aria-hidden />
                        コンピュータから…
                      </DropdownMenuItem>
                    </DropdownMenuSubContent>
                  </DropdownMenuSub>
                ) : null}
                {INSERT_SUBMENUS.map((m) => (
                  <DropdownMenuSub key={m.label}>
                    <DropdownMenuSubTrigger data-testid={m.testId}>
                      <m.icon aria-hidden />
                      {m.label}
                    </DropdownMenuSubTrigger>
                    <DropdownMenuSubContent className="w-44">
                      {m.ids.map((id) => insertItem(id))}
                    </DropdownMenuSubContent>
                  </DropdownMenuSub>
                ))}
                <DropdownMenuSeparator />
                {INSERT_TAIL.map((id) => insertItem(id))}
              </DropdownMenuContent>
            </DropdownMenu>
            <Divider />

            {pickedImage ? (
              <>
                {image ? (
                  <ImageReplaceControl
                    fromDrive={() => image.replaceFromDrive(pickedImage.node)}
                    fromComputer={() =>
                      image.replaceFromComputer(pickedImage.node)
                    }
                    busy={image.busy}
                    compact={tight}
                  />
                ) : null}
                <ImageAltControl
                  image={pickedImage}
                  controller={controller}
                  compact={tight}
                />
              </>
            ) : sel?.slot ? (
              image ? (
                <ImageReplaceControl
                  label="画像を入れる"
                  hint="画像を入れる"
                  testId="slide-image-slot"
                  fromDrive={image.fillFromDrive}
                  fromComputer={image.fillFromComputer}
                  busy={image.busy}
                  compact={tight}
                />
              ) : null
            ) : (
              <>
                <DropdownMenu>
                  <DropdownMenuTrigger asChild>
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      disabled={!sel?.retaggable}
                      className={cn(
                        "h-8 shrink-0 justify-between gap-1 px-2.5 text-[13px]",
                        tight ? "w-[6.5rem]" : "w-[8.25rem]",
                      )}
                      onMouseDown={(e) => e.preventDefault()}
                      aria-label="テキストの種類"
                      data-testid="slide-text-kind"
                    >
                      <span className="truncate">
                        {kind?.label ?? sel?.label ?? "テキスト"}
                      </span>
                      <ChevronDown
                        className="size-3.5 opacity-60"
                        aria-hidden
                      />
                    </Button>
                  </DropdownMenuTrigger>
                  <DropdownMenuContent
                    align="start"
                    className="w-44"
                    onCloseAutoFocus={(e) => e.preventDefault()}
                  >
                    {TEXT_KINDS.map((k) => (
                      <DropdownMenuItem
                        key={k.tag}
                        onSelect={() => c()?.textKind(k.tag)}
                      >
                        <k.icon aria-hidden />
                        {k.label}
                      </DropdownMenuItem>
                    ))}
                  </DropdownMenuContent>
                </DropdownMenu>

                <DropdownMenu>
                  <DropdownMenuTrigger asChild>
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      disabled={!sel}
                      className="h-8 w-[4.25rem] shrink-0 justify-between gap-1 px-2.5 text-[13px] tabular-nums"
                      onMouseDown={(e) => e.preventDefault()}
                      aria-label="文字サイズ"
                      data-testid="slide-font-size"
                    >
                      {sel ? sel.fontSize : "–"}
                      <ChevronDown
                        className="size-3.5 opacity-60"
                        aria-hidden
                      />
                    </Button>
                  </DropdownMenuTrigger>
                  <DropdownMenuContent
                    align="start"
                    className="max-h-72 w-24 min-w-0 overflow-y-auto"
                    onCloseAutoFocus={(e) => e.preventDefault()}
                  >
                    <DropdownMenuLabel className="text-xs">
                      px
                    </DropdownMenuLabel>
                    {FONT_SIZES.map((size) => (
                      <DropdownMenuItem
                        key={size}
                        className={cn(
                          "tabular-nums",
                          sel?.fontSize === size &&
                            "font-semibold text-primary",
                        )}
                        onSelect={() => c()?.style("font-size", `${size}px`)}
                      >
                        {size}
                      </DropdownMenuItem>
                    ))}
                  </DropdownMenuContent>
                </DropdownMenu>
                <Divider />

                <ToolButton
                  label="太字"
                  shortcut="⌘B"
                  icon={Bold}
                  disabled={!text}
                  active={text && sel?.bold}
                  onClick={() => c()?.format("bold")}
                  testId="slide-bold"
                />
                <ToolButton
                  label="斜体"
                  shortcut="⌘I"
                  icon={Italic}
                  disabled={!text}
                  active={text && sel?.italic}
                  onClick={() => c()?.format("italic")}
                />
                <ToolButton
                  label="下線"
                  shortcut="⌘U"
                  icon={Underline}
                  disabled={!text}
                  active={text && sel?.underline}
                  onClick={() => c()?.format("underline")}
                />
                <ToolButton
                  label="取り消し線"
                  icon={Strikethrough}
                  disabled={!text}
                  active={text && sel?.strike}
                  onClick={() => c()?.format("strike")}
                />

                <Popover open={colorOpen} onOpenChange={setColorOpen}>
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <PopoverTrigger asChild>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          disabled={!text}
                          aria-label="文字の色"
                          onMouseDown={(e) => e.preventDefault()}
                          className="relative size-8 shrink-0 text-foreground/75 hover:text-foreground"
                          data-testid="slide-text-color"
                        >
                          <Baseline className="size-[17px]" aria-hidden />
                          <span
                            className="absolute bottom-1 left-2 right-2 h-[3px] rounded-full"
                            style={{
                              backgroundColor: text
                                ? sel?.color
                                : "transparent",
                            }}
                          />
                        </Button>
                      </PopoverTrigger>
                    </TooltipTrigger>
                    <TooltipContent side="bottom">文字の色</TooltipContent>
                  </Tooltip>
                  <PopoverContent
                    align="start"
                    className="w-60"
                    onOpenAutoFocus={(e) => e.preventDefault()}
                    onCloseAutoFocus={(e) => e.preventDefault()}
                  >
                    <ColorGrid
                      theme={theme}
                      noneLabel="既定の色に戻す"
                      current={sel?.color}
                      onPick={(v) => {
                        c()?.style("color", v);
                        setColorOpen(false);
                      }}
                    />
                  </PopoverContent>
                </Popover>
                <Divider />

                {tight ? (
                  <AlignMenu
                    current={text ? align : undefined}
                    disabled={!text}
                    onPick={(v) => c()?.style("text-align", v)}
                  />
                ) : (
                  TEXT_ALIGNS.map((a) => (
                    <ToolButton
                      key={a.value}
                      label={a.label}
                      icon={a.icon}
                      disabled={!text}
                      active={text && a === align}
                      onClick={() => c()?.style("text-align", a.value)}
                    />
                  ))
                )}

                <FigureControl
                  figure={sel?.figure ?? null}
                  controller={controller}
                />
                <TableControl
                  table={sel?.table ?? null}
                  controller={controller}
                />
              </>
            )}
            {/* 塗りは文字にも画像（透ける PNG の地）にも使う。 */}
            <Popover open={fillOpen} onOpenChange={setFillOpen}>
              <Tooltip>
                <TooltipTrigger asChild>
                  <PopoverTrigger asChild>
                    <Button
                      type="button"
                      variant="ghost"
                      size="icon"
                      disabled={!sel || sel.isLayout}
                      aria-label="塗りつぶし"
                      onMouseDown={(e) => e.preventDefault()}
                      className="size-8 shrink-0 text-foreground/75 hover:text-foreground"
                      data-testid="slide-fill"
                    >
                      <PaintBucket className="size-[17px]" aria-hidden />
                    </Button>
                  </PopoverTrigger>
                </TooltipTrigger>
                <TooltipContent side="bottom">塗りつぶし</TooltipContent>
              </Tooltip>
              <PopoverContent
                align="start"
                className="w-60"
                onOpenAutoFocus={(e) => e.preventDefault()}
                onCloseAutoFocus={(e) => e.preventDefault()}
              >
                <ColorGrid
                  theme={theme}
                  noneLabel="塗りなし"
                  current={sel?.backgroundColor}
                  onPick={(v) => {
                    c()?.style("background-color", v);
                    setFillOpen(false);
                  }}
                />
              </PopoverContent>
            </Popover>
            <Divider />

            {/* 表のセルは単独で複製・削除しない（行・列の単位で表メニューから行う）。 */}
            <ToolButton
              label="要素を複製"
              icon={Copy}
              disabled={!sel || sel.isLayout || cell}
              onClick={() => c()?.command("duplicate")}
              testId="slide-element-duplicate"
            />
            <ToolButton
              label="要素を削除"
              shortcut="Delete"
              icon={Trash2}
              disabled={!sel || sel.isLayout || cell}
              onClick={() => c()?.command("delete")}
              testId="slide-element-delete"
            />
          </div>
          {edges.left ? (
            <ScrollNudge side="left" onClick={() => nudge(-1)} />
          ) : null}
          {edges.right ? (
            <ScrollNudge side="right" onClick={() => nudge(1)} />
          ) : null}
        </div>

        <div className="flex shrink-0 items-center gap-0.5 border-l border-border/60 pl-1.5">
          <Popover open={layoutOpen} onOpenChange={setLayoutOpen}>
            <PopoverTrigger asChild>
              <PanelTrigger
                compact={compact}
                label="レイアウト"
                disabled={!relayoutable}
                data-testid="slide-relayout"
              >
                <LayoutTemplate className="size-4" aria-hidden />
              </PanelTrigger>
            </PopoverTrigger>
            <PopoverContent
              align="end"
              className="max-h-(--radix-popover-content-available-height) w-[38rem] overflow-y-auto p-3 max-md:w-[calc(100vw-1.5rem)]"
              onCloseAutoFocus={keepCanvasFocus}
              aria-labelledby="slide-relayout-title"
            >
              <div
                id="slide-relayout-title"
                className="mb-2 text-sm font-medium"
              >
                レイアウトを変更
              </div>
              <LayoutGallery
                theme={theme}
                testId="slide-relayout"
                current={currentLayout}
                onPick={(l) => {
                  c()?.relayout(l.id);
                  onRelayout?.(l.id);
                  setLayoutOpen(false);
                }}
              />
            </PopoverContent>
          </Popover>
          <Popover open={bgOpen} onOpenChange={setBgOpen}>
            <PopoverTrigger asChild>
              <PanelTrigger
                compact={compact}
                label="背景"
                disabled={!hasSlide}
                data-testid="slide-background"
              >
                {/* スライドの形（16:9）の見本にする（正方形だとチェックボックスに見える）。 */}
                <span
                  className="h-2.5 w-[18px] rounded-[2px] ring-1 ring-black/20 dark:ring-white/35"
                  style={{ background: bgSwatch }}
                  aria-hidden
                />
              </PanelTrigger>
            </PopoverTrigger>
            <PopoverContent
              align="end"
              className="w-60"
              onOpenAutoFocus={focusCurrentSwatch}
              onCloseAutoFocus={keepCanvasFocus}
            >
              <ColorGrid
                theme={theme}
                noneLabel="テーマの背景に戻す"
                current={slideBg}
                noneActive={!slideBg}
                onPick={(v) => {
                  // 背景は bg.color（スライド単位の JSON）に入るため、テーマ変数ではなく実色で持つ。
                  const swatch = themeSwatches(theme).find(
                    (s) => s.value === v,
                  );
                  onSlideBgChange(swatch ? swatch.display : v);
                  setBgOpen(false);
                }}
              />
            </PopoverContent>
          </Popover>
          <ThemePicker
            theme={theme}
            onChange={onThemeChange}
            dismiss={dismiss}
            chrome={chrome}
            onChromeChange={onChromeChange}
            trigger={
              <PanelTrigger
                compact={compact}
                label="テーマ"
                data-testid="slide-theme"
              >
                <Palette className="size-4" aria-hidden />
              </PanelTrigger>
            }
          />
        </div>
      </div>
    </TooltipProvider>
  );
}
