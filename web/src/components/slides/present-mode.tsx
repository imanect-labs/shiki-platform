"use client";

/// プレゼンテーションモード（Task 11.1）。全画面でスライドを 1 枚ずつ表示する。
///
/// 操作:
/// - 送る: → ↓ Space PageDown・クリック（左 1/3 は戻る）・横スワイプ / 戻る: ← ↑ PageUp
/// - Home/End で先頭/末尾、数字＋Enter でその番号へ
/// - B（黒）/ W（白）で画面を消す、G で一覧、P で発表者ビュー（ノート・次のスライド・経過時間）、
///   F で全画面の切替、Esc で一覧/消灯を閉じる → 終了
///
/// 開始時にブラウザの全画面へ入り、全画面を抜けたら終了する（全画面に入れない端末では
/// 画面いっぱいのオーバーレイのまま）。前後のスライドは先に描画しておき、送った瞬間に
/// 白い読み込み画面が挟まらないようにする。操作バーとカーソルは操作が止まると隠れる。

import {
  ChevronLeft,
  ChevronRight,
  Clock3,
  LayoutGrid,
  Maximize,
  Minimize,
  NotebookText,
  Pause,
  Play,
  RotateCcw,
  X,
} from "lucide-react";
import * as React from "react";

import { SlideFrame } from "@/components/slides/slide-frame";
import type { DeckChrome } from "@/components/slides/use-slides";
import type { SlideData } from "@/lib/slides-api";
import { chromeVariant, safeBackground, type SlideTheme } from "@/lib/slides/design";
import { cn } from "@/lib/utils";

const IDLE_MS = 2500;

/// 発表者ビューの欄見出し（黒地で読める濃さにする）。
const PANEL_LABEL = "text-xs font-medium tracking-wider text-white/60";
/// 発表者ビューの前へ・次へ。
const PRESENTER_NAV =
  "flex h-12 items-center justify-center gap-1.5 rounded-lg bg-white/[0.07] text-base font-medium text-white/85 transition-colors hover:bg-white/[0.12] hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60 aria-disabled:cursor-default aria-disabled:opacity-35 aria-disabled:hover:bg-white/[0.07]";
// 端で押せない間も disabled にはしない（押した直後に押せなくなるとフォーカスが外れる。送りは端で止まる）。
/// 経過時間の横の小さな操作（止める・再開・リセット）。
const TIMER_BUTTON =
  "rounded-md p-1.5 text-white/55 hover:bg-white/10 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60";

/// いまの時刻（時:分）。発表の残り時間を手元の時計で見るため。
function formatClock(ms: number): string {
  const d = new Date(ms);
  return `${d.getHours()}:${String(d.getMinutes()).padStart(2, "0")}`;
}

function formatElapsed(ms: number): string {
  const total = Math.floor(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const mm = String(m).padStart(2, "0");
  const ss = String(s).padStart(2, "0");
  return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
}

function ControlButton({
  label,
  onClick,
  children,
  active,
  testId,
  className,
}: {
  label: string;
  onClick: () => void;
  children: React.ReactNode;
  active?: boolean;
  testId?: string;
  className?: string;
}) {
  return (
    <button
      type="button"
      onClick={(e) => {
        e.stopPropagation();
        onClick();
      }}
      aria-label={label}
      title={label}
      aria-pressed={active}
      data-testid={testId}
      className={cn(
        "flex size-10 items-center justify-center rounded-full text-white/80 transition-colors hover:bg-white/15 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60 md:size-9",
        active && "bg-white/15 text-white",
        className,
      )}
    >
      {children}
    </button>
  );
}

/// デッキ上の位置 `from` 以降で最初に発表するスライドの、発表する列の中の位置（無ければ最後）。
function shownAtOrAfter(slides: SlideData[], deck: SlideData[], from: number): number {
  const at = slides.findIndex((s) => deck.indexOf(s) >= Math.max(from, 0));
  return at >= 0 ? at : Math.max(slides.length - 1, 0);
}

export function PresentMode({
  slides: deck,
  theme,
  chrome,
  title,
  initialIndex,
  onClose,
}: {
  slides: SlideData[];
  theme: SlideTheme;
  /// デッキの枠（ページ番号・フッター）。
  chrome?: DeckChrome;
  title: string;
  initialIndex: number;
  /// 終了（最後に表示していた index を返す・作業面の選択をそこへ合わせる）。
  onClose: (index: number) => void;
}) {
  // 発表で飛ばす（非表示の）スライドは送らない。index はこの発表する列の中の位置で持ち、
  // ページ番号・番号の表示（n / 全枚数）・打った番号・開始位置・終了時の選択はデッキ全体の位置に
  // 読み替える（非表示も番号を取る。スライドに出るページ番号と食い違わないように）。
  // 全部が非表示なら、何も映らないより全部を出す。
  const slides = React.useMemo(() => {
    const shown = deck.filter((s) => !s.hidden);
    return shown.length > 0 ? shown : deck;
  }, [deck]);
  const deckRef = React.useRef(deck);
  deckRef.current = deck;
  const pageOf = (s: SlideData | undefined) => (s ? deck.indexOf(s) + 1 : 0);
  const toDeckIndex = React.useCallback((i: number) => {
    const s = slidesRef.current[i];
    return s ? deckRef.current.indexOf(s) : i;
  }, []);
  const last = Math.max(slides.length - 1, 0);
  // 開始位置（デッキの位置）が非表示なら、その後ろで最初に発表するスライドから（無ければ最後）。
  const startIndex = shownAtOrAfter(slides, deck, initialIndex);
  // 表示中のスライドは id で持つ（発表中に共同編集で前に足されたり消されたりしても同じ
  // スライドに留まる）。表示中のものが消えたら、同じ位置（末尾を超えれば末尾）へ寄せる。
  const [currentId, setCurrentId] = React.useState<string | null>(
    () => slides[startIndex]?.id ?? null,
  );
  const lastIndexRef = React.useRef(startIndex);
  const found = slides.findIndex((s) => s.id === currentId);
  const index = found >= 0 ? found : Math.min(lastIndexRef.current, last);
  lastIndexRef.current = index;
  const variant = chromeVariant(slides[index]?.html ?? "", Boolean(safeBackground(slides[index]?.bg)));
  // 全面写真は下端の暗い帯の上なので白にする。
  const progressColor =
    variant === "cover" ? "#fff" : variant === "panel" ? (theme.panelFg ?? theme.accentFg) : theme.accent;
  const slidesRef = React.useRef(slides);
  slidesRef.current = slides;
  const [blank, setBlank] = React.useState<null | "black" | "white">(null);
  const [grid, setGrid] = React.useState(false);
  const [presenter, setPresenter] = React.useState(false);
  const [idle, setIdle] = React.useState(false);
  const stageRef = React.useRef<HTMLDivElement>(null);
  const slideBoxRef = React.useRef<HTMLDivElement>(null);
  const barRef = React.useRef<HTMLDivElement>(null);
  const [barBottom, setBarBottom] = React.useState(20);
  const [isFullscreen, setIsFullscreen] = React.useState(false);
  const [typed, setTyped] = React.useState("");
  const [startedAt, setStartedAt] = React.useState(() => Date.now());
  const [now, setNow] = React.useState(() => Date.now());
  /// 経過時間を止めた時刻（null=計測中）。再開時に止めていた分だけ開始時刻を後ろへずらす。
  const [pausedAt, setPausedAt] = React.useState<number | null>(null);
  const rootRef = React.useRef<HTMLDivElement>(null);
  const gridRef = React.useRef<HTMLDivElement>(null);
  const indexRef = React.useRef(index);
  indexRef.current = index;
  const onCloseRef = React.useRef(onClose);
  onCloseRef.current = onClose;
  // 操作バーの「全画面を解除」での退出（プレゼンは続ける）。
  const manualExitRef = React.useRef(false);

  // 表示中のスライドが消えたら、寄せた先のスライドを新しい現在地にする。
  const fallbackId = found < 0 ? (slides[index]?.id ?? null) : null;
  React.useEffect(() => {
    if (fallbackId) setCurrentId(fallbackId);
  }, [fallbackId]);

  const close = React.useCallback(() => {
    if (document.fullscreenElement) void document.exitFullscreen().catch(() => undefined);
    onCloseRef.current(toDeckIndex(indexRef.current));
  }, [toDeckIndex]);

  const goto = React.useCallback((i: number) => {
    setBlank(null);
    const list = slidesRef.current;
    const target = list[Math.min(Math.max(i, 0), Math.max(list.length - 1, 0))];
    if (!target) return;
    indexRef.current = list.indexOf(target);
    setCurrentId(target.id);
  }, []);
  const step = React.useCallback((delta: number) => goto(indexRef.current + delta), [goto]);

  // 一覧・消灯の表示中か（全画面の Esc はページに届かないため、抜けた時点で判断する）。
  const overlayRef = React.useRef(false);
  overlayRef.current = grid || blank !== null;

  // 開いたらフォーカスを移す（起動したボタンに残すと Space/Enter がそのボタンを押してしまう）。
  React.useEffect(() => {
    rootRef.current?.focus({ preventScroll: true });
  }, []);

  // 全画面: 開始時に入り、ユーザーが抜けたら（Esc 等）プレゼンも終える。全画面中の Esc は
  // ブラウザが全画面の解除に使いページへ届かないので、一覧・消灯の表示中ならそれを閉じるだけにする
  // （Esc の段階的な挙動を全画面でも保つ。もう一度 Esc で終了）。
  React.useEffect(() => {
    const el = rootRef.current;
    let entered = false;
    const onChange = () => {
      const fs = document.fullscreenElement === el;
      setIsFullscreen(fs);
      if (fs) entered = true;
      else if (manualExitRef.current) manualExitRef.current = false;
      else if (entered && overlayRef.current) {
        setGrid(false);
        setBlank(null);
      } else if (entered) onCloseRef.current(toDeckIndex(indexRef.current));
    };
    document.addEventListener("fullscreenchange", onChange);
    if (el?.requestFullscreen) void el.requestFullscreen({ navigationUI: "hide" }).catch(() => undefined);
    return () => {
      document.removeEventListener("fullscreenchange", onChange);
      if (document.fullscreenElement) void document.exitFullscreen().catch(() => undefined);
    };
  }, [toDeckIndex]);

  // 終えたら、始める前にフォーカスのあった所（プレゼンのボタン・サムネイルなど）へ戻す（戻さないと
  // フォーカスがページの先頭に落ち、キーボードで続けて操作できない）。最初の描画の時点で控える。
  const [opener] = React.useState(() =>
    typeof document !== "undefined" && document.activeElement instanceof HTMLElement ? document.activeElement : null,
  );
  React.useEffect(
    () => () => {
      if (opener?.isConnected) opener.focus({ preventScroll: true });
    },
    [opener],
  );

  const toggleFullscreen = () => {
    const el = rootRef.current;
    if (document.fullscreenElement) {
      // 明示の切替では終了させない（onChange の「抜けたら終了」を一度だけ外す）。
      manualExitRef.current = true;
      void document.exitFullscreen().catch(() => undefined);
    } else if (el?.requestFullscreen) {
      void el.requestFullscreen({ navigationUI: "hide" }).catch(() => undefined);
    }
  };

  // 一覧を開いたら表示中のスライドにフォーカスを置く（キーボードでそこから選べる）。
  React.useEffect(() => {
    if (grid) gridRef.current?.querySelector<HTMLElement>('[aria-current="true"]')?.focus();
  }, [grid]);

  /// 一覧の中でフォーカスを動かす（左右は前後・上下は見た目で真上/真下の行の一番近い列・Home/End は端）。
  const moveGridFocus = React.useCallback((key: string) => {
    const buttons = Array.from(gridRef.current?.querySelectorAll<HTMLElement>("button[data-grid-index]") ?? []);
    if (buttons.length === 0) return;
    const at = Math.max(buttons.indexOf(document.activeElement as HTMLElement), 0);
    let target = at;
    if (key === "Home") target = 0;
    else if (key === "End") target = buttons.length - 1;
    else if (key === "ArrowLeft") target = at - 1;
    else if (key === "ArrowRight") target = at + 1;
    else {
      const from = buttons[at].getBoundingClientRect();
      const down = key === "ArrowDown";
      const rows = buttons
        .map((b, i) => ({ i, r: b.getBoundingClientRect() }))
        .filter(({ r }) => (down ? r.top > from.top + 1 : r.top < from.top - 1));
      if (rows.length === 0) return;
      const rowTop = down ? Math.min(...rows.map(({ r }) => r.top)) : Math.max(...rows.map(({ r }) => r.top));
      const row = rows.filter(({ r }) => Math.abs(r.top - rowTop) < 1);
      target = row.reduce((best, c) => (Math.abs(c.r.left - from.left) < Math.abs(best.r.left - from.left) ? c : best)).i;
    }
    buttons[Math.min(Math.max(target, 0), buttons.length - 1)].focus();
  }, []);

  // 経過時間（発表者ビュー）。
  // 操作バーはスライドの縁にまたがらせない。下の黒い帯に収まるなら帯の中央に、
  // 収まらなければスライドの上（縁から 20px 上）に置く（縦横比で帯の高さが変わる）。
  React.useLayoutEffect(() => {
    const stage = stageRef.current;
    const box = slideBoxRef.current;
    const bar = barRef.current;
    if (!stage || !box || !bar) return;
    const place = () => {
      const gap = stage.getBoundingClientRect().bottom - box.getBoundingClientRect().bottom;
      const h = bar.offsetHeight;
      setBarBottom(Math.round(gap >= h + 16 ? (gap - h) / 2 : gap + 20));
    };
    place();
    const ro = new ResizeObserver(place);
    ro.observe(stage);
    ro.observe(box);
    return () => ro.disconnect();
  }, []);

  React.useEffect(() => {
    if (!presenter) return;
    // 開き直した直後に、閉じていた間の古い時刻を出さない。
    setNow(Date.now());
    const t = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(t);
  }, [presenter]);

  // 操作が止まったら操作バーとカーソルを隠す。
  React.useEffect(() => {
    let t: number | null = null;
    const wake = () => {
      setIdle(false);
      if (t !== null) window.clearTimeout(t);
      t = window.setTimeout(() => setIdle(true), IDLE_MS);
    };
    wake();
    window.addEventListener("mousemove", wake);
    window.addEventListener("touchstart", wake);
    return () => {
      if (t !== null) window.clearTimeout(t);
      window.removeEventListener("mousemove", wake);
      window.removeEventListener("touchstart", wake);
    };
  }, []);

  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const key = e.key;
      // キーボードでボタン（操作バー・一覧のサムネイル）にフォーカスしているときの Enter/Space は
      // そのボタンの押下に譲る。マウスで押した後のフォーカス（:focus-visible でない）では送りのまま。
      if (
        (key === "Enter" || key === " ") &&
        !typed &&
        e.target instanceof HTMLElement &&
        e.target.closest("button,a[href],[role='button']") !== null &&
        e.target.matches(":focus-visible")
      ) {
        return;
      }
      if (/^[0-9]$/.test(key)) {
        setTyped((t) => (t + key).slice(-4));
        return;
      }
      if (key === "Enter" && typed) {
        e.preventDefault();
        // 打った番号はスライドに出ているページ番号（デッキ上の番号）として読む。
        goto(shownAtOrAfter(slidesRef.current, deckRef.current, Number(typed) - 1));
        setTyped("");
        return;
      }
      setTyped("");
      switch (key) {
        case "Escape":
          e.preventDefault();
          if (grid) setGrid(false);
          else if (blank) setBlank(null);
          else close();
          break;
        case "ArrowRight":
        case "ArrowDown":
        case "PageDown":
        case " ":
        case "Enter":
          e.preventDefault();
          if (grid) {
            if (key.startsWith("Arrow")) moveGridFocus(key);
            return;
          }
          step(1);
          break;
        case "ArrowLeft":
        case "ArrowUp":
        case "PageUp":
        case "Backspace":
          e.preventDefault();
          if (grid) {
            if (key.startsWith("Arrow")) moveGridFocus(key);
            return;
          }
          step(-1);
          break;
        case "Home":
        case "End":
          e.preventDefault();
          // 一覧では表示中のスライドを裏で切り替えず、矢印と同じくフォーカスを端へ動かす。
          if (grid) moveGridFocus(key);
          else goto(key === "Home" ? 0 : last);
          break;
        case "b":
        case "B":
        case ".":
          setBlank((b) => (b === "black" ? null : "black"));
          break;
        case "w":
        case "W":
        case ",":
          setBlank((b) => (b === "white" ? null : "white"));
          break;
        case "g":
        case "G":
          setGrid((g) => !g);
          break;
        case "p":
        case "P":
        case "s":
        case "S":
          setPresenter((p) => !p);
          break;
        case "f":
        case "F":
          toggleFullscreen();
          break;
        default:
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [blank, close, goto, grid, last, moveGridFocus, step, typed]);

  // 横スワイプ（タッチ）。縦方向が勝つ動き・短い動きはタップとして扱う。
  const swipe = React.useRef<{ x: number; y: number } | null>(null);
  const swiped = React.useRef(false);
  const onPointerDown = (e: React.PointerEvent) => {
    swiped.current = false;
    if (e.pointerType === "mouse") return;
    swipe.current = { x: e.clientX, y: e.clientY };
  };
  const onPointerUp = (e: React.PointerEvent) => {
    const start = swipe.current;
    swipe.current = null;
    if (!start) return;
    const dx = e.clientX - start.x;
    const dy = e.clientY - start.y;
    if (Math.abs(dx) > 48 && Math.abs(dx) > Math.abs(dy) * 1.5) {
      swiped.current = true;
      step(dx < 0 ? 1 : -1);
    }
  };
  const onStageClick = (e: React.MouseEvent<HTMLDivElement>) => {
    // スワイプ直後の click は無視（二重送り防止）。
    if (swiped.current) {
      swiped.current = false;
      return;
    }
    if (blank) {
      setBlank(null);
      return;
    }
    const rect = e.currentTarget.getBoundingClientRect();
    step(e.clientX - rect.left < rect.width / 3 ? -1 : 1);
  };

  const slide = slides[index];
  if (!slide) return null;
  const next = slides[index + 1];
  // 前後 1 枚を先に描画しておく（送った瞬間に読み込み画面を挟まない）。
  const mounted = [index - 1, index, index + 1].filter((i) => i >= 0 && i <= last);

  return (
    <div
      ref={rootRef}
      tabIndex={-1}
      role="dialog"
      aria-modal="true"
      aria-label={`プレゼンテーション: ${title}`}
      data-testid="present-mode"
      className={cn(
        "fixed inset-0 z-50 flex h-dvh select-none overscroll-none bg-black outline-none",
        "pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] pr-[env(safe-area-inset-right)] pt-[env(safe-area-inset-top)]",
        idle && !grid && "cursor-none",
      )}
    >
      {/* 舞台（スライド） */}
      <div ref={stageRef} className="relative flex min-w-0 flex-1 flex-col">
        <div
          className={cn(
            "flex min-h-0 flex-1 cursor-pointer touch-pan-y items-center justify-center",
            // 発表中は画面いっぱいに映す（余白は縦横比の差の帯だけ）。発表者ビューは隣の欄と離す。
            presenter ? "p-4 max-md:p-1" : "p-0",
          )}
          onClick={onStageClick}
          onPointerDown={onPointerDown}
          onPointerUp={onPointerUp}
          onPointerCancel={() => (swipe.current = null)}
        >
          <div
            ref={slideBoxRef}
            className="relative w-full"
            style={{ maxWidth: presenter ? "100%" : "min(100%, calc(100dvh * 16 / 9))" }}
          >
            {/* 寸法の基準（先読みのフレームはこの上に重ねる）。 */}
            <div className="aspect-video w-full" />
            {mounted.map((i) => (
              <div
                key={slides[i].id}
                className={cn(
                  "absolute inset-0 transition-opacity duration-300 ease-out",
                  i === index ? "opacity-100" : "pointer-events-none opacity-0",
                )}
                aria-hidden={i !== index}
              >
                <SlideFrame
                  slide={slides[i]}
                  theme={theme}
                  chrome={chrome ? { ...chrome, page: pageOf(slides[i]) } : undefined}
                  title={`スライド ${i + 1}`}
                  className="rounded-none border-0 shadow-none"
                />
              </div>
            ))}
          </div>
        </div>

        {blank ? (
          <div
            className={cn("absolute inset-0 z-10", blank === "black" ? "bg-black" : "bg-white")}
            onClick={() => setBlank(null)}
            data-testid="present-blank"
          />
        ) : null}

        {/* 進捗（スライドの上に重なるので、白い地でも暗い地でも見えるテーマのアクセント色で描く。
            章扉の色面はアクセントと同じ色のことがあるので、色面の上では色面の文字色にする）。 */}
        <div
          className="absolute inset-x-0 bottom-0 z-20 h-[3px] bg-neutral-500/20"
          style={
            variant === "panel" || variant === "cover"
              ? { background: `color-mix(in srgb, ${progressColor} 25%, transparent)` }
              : undefined
          }
          aria-hidden
        >
          <div
            className="h-full transition-[width] duration-300 ease-out"
            style={{ width: `${((index + 1) / slides.length) * 100}%`, background: progressColor }}
          />
        </div>

        {/* 操作バー（止まると隠れる） */}
        <div
          ref={barRef}
          style={{ bottom: barBottom }}
          className={cn(
            "absolute left-1/2 flex -translate-x-1/2 items-center gap-0.5 rounded-full bg-neutral-900/90 px-1.5 py-1 shadow-lg ring-1 ring-white/10 transition-opacity duration-300",
            // 一覧の上にも出す（一覧から戻る・終了する手段が Esc だけにならないように）。
            grid ? "z-40" : "z-20",
            idle && !grid ? "pointer-events-none opacity-0" : "opacity-100",
          )}
          onClick={(e) => e.stopPropagation()}
        >
          <ControlButton label="前のスライド" onClick={() => step(-1)}>
            <ChevronLeft className="size-5" aria-hidden />
          </ControlButton>
          <span className="min-w-[4.5rem] text-center text-sm tabular-nums text-white/80" data-testid="present-counter">
            {typed ? `${typed}…` : `${pageOf(slides[index])} / ${deck.length}`}
          </span>
          <ControlButton label="次のスライド" onClick={() => step(1)}>
            <ChevronRight className="size-5" aria-hidden />
          </ControlButton>
          <div className="mx-1 h-5 w-px bg-white/15" aria-hidden />
          <ControlButton label="スライド一覧 (G)" onClick={() => setGrid((g) => !g)} active={grid} testId="present-grid">
            <LayoutGrid className="size-[18px]" aria-hidden />
          </ControlButton>
          <ControlButton
            label="発表者ビュー (P)"
            onClick={() => setPresenter((p) => !p)}
            active={presenter}
            testId="present-presenter"
            // 発表者ビューは狭い画面では出さない（隣に欄を置く幅が無い）ので、押せる形にもしない。
            className="max-md:hidden"
          >
            <NotebookText className="size-[18px]" aria-hidden />
          </ControlButton>
          <ControlButton label={isFullscreen ? "全画面を解除 (F)" : "全画面 (F)"} onClick={toggleFullscreen}>
            {isFullscreen ? <Minimize className="size-[18px]" aria-hidden /> : <Maximize className="size-[18px]" aria-hidden />}
          </ControlButton>
          <ControlButton label="プレゼンテーションを終了 (Esc)" onClick={close} testId="present-close">
            <X className="size-5" aria-hidden />
          </ControlButton>
        </div>

        {/* 一覧 */}
        {grid ? (
          <div
            className="absolute inset-0 z-30 overflow-y-auto bg-neutral-950 px-8 pb-24 pt-8 max-md:px-4 max-md:pt-4"
            data-testid="present-grid-view"
          >
            {/* 文字が読める大きさのサムネイルにする（広い画面で 3 列）。下は操作バーの分を空ける。 */}
            <div
              ref={gridRef}
              className="mx-auto grid max-w-6xl grid-cols-[repeat(auto-fill,minmax(19rem,1fr))] gap-6 max-md:grid-cols-2 max-md:gap-3"
            >
              {slides.map((s, i) => (
                <button
                  key={s.id}
                  type="button"
                  data-grid-index={i}
                  aria-current={i === index ? "true" : undefined}
                  aria-label={`スライド ${pageOf(s)}`}
                  onClick={() => {
                    goto(i);
                    setGrid(false);
                  }}
                  className={cn(
                    "rounded-lg p-1 text-left ring-2 transition focus-visible:ring-offset-2 focus-visible:ring-offset-neutral-950",
                    // いまのスライドは色の枠で示し、フォーカス・ホバー（白）と見分けられるようにする。
                    // フォーカス中は色の枠の外に白い線を足す。
                    i === index
                      ? "ring-[#6b8cff] focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-[5px] focus-visible:outline-white"
                      : "ring-transparent hover:ring-white/25 focus-visible:outline-none focus-visible:ring-white",
                  )}
                >
                  <SlideFrame
                    slide={s}
                    theme={theme}
                    chrome={chrome ? { ...chrome, page: pageOf(s) } : undefined}
                    title={`スライド ${pageOf(s)}`}
                    className="rounded-md border-0 ring-1 ring-white/10"
                  />
                  <div
                    className={cn(
                      "mt-1.5 px-0.5 text-xs tabular-nums",
                      i === index ? "font-semibold text-[#8fa8ff]" : "text-white/70",
                    )}
                  >
                    {pageOf(s)}
                  </div>
                </button>
              ))}
            </div>
          </div>
        ) : null}
      </div>

      {/* 発表者ビュー（ノート・次のスライド・経過時間） */}
      {presenter ? (
        <aside
          className="flex w-[min(26rem,36vw)] shrink-0 flex-col gap-4 border-l border-white/10 bg-neutral-950 p-5 text-white max-md:hidden"
          data-testid="present-presenter-view"
        >
          {/* 発表者が手元で一番見るのは「いま何枚目か」と「何分経ったか」。操作バーは止まると隠れるので、
              位置はここに常に大きく出す。 */}
          <div className="flex items-start justify-between gap-4">
            <div className="min-w-0">
              <div className={PANEL_LABEL}>経過時間</div>
              <div className="flex items-center gap-0.5">
                <div
                  className={cn("text-3xl font-semibold tabular-nums", pausedAt !== null && "text-white/45")}
                  data-testid="present-elapsed"
                >
                  {formatElapsed((pausedAt ?? now) - startedAt)}
                </div>
                <button
                  type="button"
                  onClick={() => {
                    const t = Date.now();
                    if (pausedAt === null) {
                      setPausedAt(t);
                    } else {
                      setStartedAt((s) => s + (t - pausedAt));
                      setPausedAt(null);
                    }
                    setNow(t);
                  }}
                  aria-label={pausedAt === null ? "経過時間を止める" : "経過時間を再開"}
                  title={pausedAt === null ? "経過時間を止める" : "経過時間を再開"}
                  className={TIMER_BUTTON}
                  data-testid="present-timer-toggle"
                >
                  {pausedAt === null ? <Pause className="size-4" aria-hidden /> : <Play className="size-4" aria-hidden />}
                </button>
                <button
                  type="button"
                  onClick={() => {
                    const t = Date.now();
                    setStartedAt(t);
                    setNow(t);
                    if (pausedAt !== null) setPausedAt(t);
                  }}
                  aria-label="経過時間をリセット"
                  title="経過時間をリセット"
                  className={TIMER_BUTTON}
                >
                  <RotateCcw className="size-4" aria-hidden />
                </button>
              </div>
              {/* 手元の時計（発表の持ち時間を見る）。数字の形で分かるので見出しは付けない。 */}
              <div className="mt-1 flex items-center gap-1.5 text-sm tabular-nums text-white/60" data-testid="present-clock">
                <Clock3 className="size-3.5" aria-hidden />
                {formatClock(now)}
              </div>
            </div>
            <div className="text-right">
              <div className={PANEL_LABEL}>スライド</div>
              <div className="text-3xl font-semibold tabular-nums" data-testid="present-presenter-counter">
                {pageOf(slides[index])}
                <span className="text-xl font-medium text-white/50"> / {deck.length}</span>
              </div>
            </div>
          </div>
          <div>
            <div className={cn(PANEL_LABEL, "mb-1.5")}>
              {next ? `次のスライド（${pageOf(next)}）` : "最後のスライドです"}
            </div>
            {next ? (
              <SlideFrame
                slide={next}
                theme={theme}
                chrome={chrome ? { ...chrome, page: pageOf(next) } : undefined}
                title="次のスライド"
                className="rounded-md border-white/10"
              />
            ) : (
              <div className="flex aspect-video items-center justify-center rounded-md border border-dashed border-white/15 text-sm text-white/40">
                おわり
              </div>
            )}
          </div>
          <div className="flex min-h-0 flex-1 flex-col">
            <div className={cn(PANEL_LABEL, "mb-1.5")}>ノート</div>
            <div className="min-h-0 flex-1 overflow-y-auto whitespace-pre-wrap text-xl leading-relaxed text-white/90">
              {slide.notes.trim() || <span className="text-sm text-white/45">ノートなし</span>}
            </div>
          </div>
          {/* 手元の画面でもマウスで送れるようにする（操作バーは止まると隠れる）。 */}
          <div className="grid grid-cols-2 gap-2">
            <button
              type="button"
              // 端では押せない表示にする（押しても消灯を解くなどの副作用を起こさない）。
              onClick={() => index > 0 && step(-1)}
              aria-disabled={index === 0}
              className={PRESENTER_NAV}
              data-testid="present-presenter-prev"
            >
              <ChevronLeft className="size-5" aria-hidden />
              前へ
            </button>
            <button
              type="button"
              onClick={() => index < last && step(1)}
              aria-disabled={index === last}
              className={PRESENTER_NAV}
              data-testid="present-presenter-next"
            >
              次へ
              <ChevronRight className="size-5" aria-hidden />
            </button>
          </div>
        </aside>
      ) : null}
    </div>
  );
}
