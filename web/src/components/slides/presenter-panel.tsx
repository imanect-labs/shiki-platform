"use client";

/// 発表者ビューの中身（経過時間・いまの位置・次のスライド・ノート・前後の送り）。
/// 発表画面の隣の欄（`side`）と、手元の画面に置く別ウィンドウ（`window`）で同じものを使う。
/// 別ウィンドウではいま映しているスライドも大きく出す（映している画面が手元から見えないため）。

import { ChevronLeft, ChevronRight, Clock3, ExternalLink, Pause, Play, RotateCcw } from "lucide-react";
import * as React from "react";

import { SlideFrame } from "@/components/slides/slide-frame";
import type { DeckChrome } from "@/components/slides/use-slides";
import type { SlideData } from "@/lib/slides-api";
import type { SlideTheme } from "@/lib/slides/design";
import { cn } from "@/lib/utils";

/// 欄見出し（黒地で読める濃さにする）。
const PANEL_LABEL = "text-xs font-medium tracking-wider text-white/60";
/// 前へ・次へ。端で押せない間も disabled にはしない（押した直後に押せなくなるとフォーカスが外れる）。
const PRESENTER_NAV =
  "flex h-12 items-center justify-center gap-1.5 rounded-lg bg-white/[0.07] text-base font-medium text-white/85 transition-colors hover:bg-white/[0.12] hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60 aria-disabled:cursor-default aria-disabled:opacity-35 aria-disabled:hover:bg-white/[0.07]";
/// 経過時間の横などの小さな操作。
const SMALL_BUTTON =
  "rounded-md p-1.5 text-white/55 hover:bg-white/10 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60";

/// いまの時刻（時:分）。発表の残り時間を手元の時計で見るため。
function formatClock(ms: number): string {
  const d = new Date(ms);
  return `${d.getHours()}:${String(d.getMinutes()).padStart(2, "0")}`;
}

function formatElapsed(ms: number): string {
  const total = Math.max(Math.floor(ms / 1000), 0);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const mm = String(m).padStart(2, "0");
  const ss = String(s).padStart(2, "0");
  return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
}

export type PresenterTimer = {
  startedAt: number;
  /// 止めた時刻（null=計測中）。
  pausedAt: number | null;
  now: number;
  toggle: () => void;
  reset: () => void;
};

export function PresenterPanel({
  layout,
  slide,
  next,
  page,
  nextPage,
  total,
  theme,
  chrome,
  timer,
  atStart,
  atEnd,
  onPrev,
  onNext,
  onPopOut,
  notice,
}: {
  layout: "side" | "window";
  slide: SlideData;
  next: SlideData | undefined;
  /// 表示中・次のスライドのページ番号（デッキ上の番号）と全枚数。
  page: number;
  nextPage: number;
  total: number;
  theme: SlideTheme;
  chrome?: DeckChrome;
  timer: PresenterTimer;
  atStart: boolean;
  atEnd: boolean;
  onPrev: () => void;
  onNext: () => void;
  /// 別ウィンドウに出す（隣の欄のときだけ）。
  onPopOut?: () => void;
  /// 欄の上に出すお知らせ（別ウィンドウを開けなかった等）。
  notice?: string;
}) {
  const paused = timer.pausedAt !== null;
  const status = (
    // 発表者が手元で一番見るのは「いま何枚目か」と「何分経ったか」。操作バーは止まると隠れるので、
    // 位置はここに常に大きく出す。
    <div className="flex items-start justify-between gap-4">
      <div className="min-w-0">
        <div className={PANEL_LABEL}>経過時間</div>
        <div className="flex items-center gap-0.5">
          <div
            className={cn(
              "font-semibold tabular-nums",
              layout === "window" ? "text-4xl" : "text-3xl",
              paused && "text-white/45",
            )}
            data-testid="present-elapsed"
          >
            {formatElapsed((timer.pausedAt ?? timer.now) - timer.startedAt)}
          </div>
          <button
            type="button"
            onClick={timer.toggle}
            aria-label={paused ? "経過時間を再開" : "経過時間を止める"}
            title={paused ? "経過時間を再開" : "経過時間を止める"}
            className={SMALL_BUTTON}
            data-testid="present-timer-toggle"
          >
            {paused ? <Play className="size-4" aria-hidden /> : <Pause className="size-4" aria-hidden />}
          </button>
          <button
            type="button"
            onClick={timer.reset}
            aria-label="経過時間をリセット"
            title="経過時間をリセット"
            className={SMALL_BUTTON}
          >
            <RotateCcw className="size-4" aria-hidden />
          </button>
        </div>
        {/* 手元の時計（発表の持ち時間を見る）。数字の形で分かるので見出しは付けない。 */}
        <div className="mt-1 flex items-center gap-1.5 text-sm tabular-nums text-white/60" data-testid="present-clock">
          <Clock3 className="size-3.5" aria-hidden />
          {formatClock(timer.now)}
        </div>
      </div>
      <div className="flex items-start gap-1">
        <div className="text-right">
          <div className={PANEL_LABEL}>スライド</div>
          <div
            className={cn("font-semibold tabular-nums", layout === "window" ? "text-4xl" : "text-3xl")}
            data-testid="present-presenter-counter"
          >
            {page}
            <span className={cn("font-medium text-white/50", layout === "window" ? "text-2xl" : "text-xl")}>
              {" "}
              / {total}
            </span>
          </div>
        </div>
        {onPopOut ? (
          <button
            type="button"
            onClick={onPopOut}
            aria-label="別のウィンドウで開く"
            title="別のウィンドウで開く（スライドを映す画面と手元の画面を分ける）"
            className={cn(SMALL_BUTTON, "-mr-1.5 -mt-1")}
            data-testid="present-presenter-popout"
          >
            <ExternalLink className="size-4" aria-hidden />
          </button>
        ) : null}
      </div>
    </div>
  );

  const nextView = (
    // 別ウィンドウでは映しているスライドより小さくする（どちらが今かを大きさで分ける）。
    <div className={cn("min-w-0", layout === "window" && "w-[72%]")}>
      <div className={cn(PANEL_LABEL, "mb-1.5")}>{next ? `次のスライド（${nextPage}）` : "最後のスライドです"}</div>
      {next ? (
        <SlideFrame
          slide={next}
          theme={theme}
          chrome={chrome ? { ...chrome, page: nextPage } : undefined}
          title="次のスライド"
          className="rounded-md border-white/10"
        />
      ) : (
        <div className="flex aspect-video items-center justify-center rounded-md border border-dashed border-white/15 text-sm text-white/40">
          おわり
        </div>
      )}
    </div>
  );

  const notes = (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className={cn(PANEL_LABEL, "mb-1.5")}>ノート</div>
      <div
        className={cn(
          "min-h-0 flex-1 overflow-y-auto whitespace-pre-wrap leading-relaxed text-white/90",
          layout === "window" ? "text-2xl" : "text-xl",
        )}
        data-testid="present-presenter-notes"
      >
        {slide.notes.trim() || <span className="text-sm text-white/45">ノートなし</span>}
      </div>
    </div>
  );

  // 手元の画面でもマウスで送れるようにする（操作バーは止まると隠れる）。
  const nav = (
    <div className="grid grid-cols-2 gap-2">
      <button
        type="button"
        // 端では押せない表示にする（押しても消灯を解くなどの副作用を起こさない）。
        onClick={() => !atStart && onPrev()}
        aria-disabled={atStart}
        className={PRESENTER_NAV}
        data-testid="present-presenter-prev"
      >
        <ChevronLeft className="size-5" aria-hidden />
        前へ
      </button>
      <button
        type="button"
        onClick={() => !atEnd && onNext()}
        aria-disabled={atEnd}
        className={PRESENTER_NAV}
        data-testid="present-presenter-next"
      >
        次へ
        <ChevronRight className="size-5" aria-hidden />
      </button>
    </div>
  );

  if (layout === "side") {
    return (
      <aside
        className="flex w-[min(26rem,36vw)] shrink-0 flex-col gap-4 border-l border-white/10 bg-neutral-950 p-5 text-white max-md:hidden"
        data-testid="present-presenter-view"
      >
        {status}
        {notice ? (
          <p role="alert" className="-mt-1 rounded-md bg-red-500/15 px-3 py-2 text-sm text-red-200" data-testid="present-presenter-notice">
            {notice}
          </p>
        ) : null}
        {nextView}
        {notes}
        {nav}
      </aside>
    );
  }

  // 別ウィンドウ: 左に映しているスライドと次のスライド、右に時間と位置・ノート（読む量が一番多いので
  // 高さを全部使う）。前後の送りは左の下（スライドを見ながら押す）。
  return (
    <div
      className="grid h-dvh grid-cols-[minmax(0,2fr)_minmax(0,3fr)] gap-6 bg-neutral-950 p-6 text-white"
      data-testid="present-presenter-window"
    >
      <div className="flex min-h-0 flex-col gap-4 overflow-y-auto">
        <div className="min-w-0">
          <div className={cn(PANEL_LABEL, "mb-1.5")}>映しているスライド</div>
          <SlideFrame
            slide={slide}
            theme={theme}
            chrome={chrome ? { ...chrome, page } : undefined}
            title="映しているスライド"
            className="rounded-md border-white/10"
          />
        </div>
        {nextView}
        <div className="mt-auto">{nav}</div>
      </div>
      <div className="flex min-h-0 flex-col gap-5">
        {status}
        {notes}
      </div>
    </div>
  );
}
