"use client";

/// スライドのフィルムストリップ（一覧・選択・並べ替え・追加/複製/削除）。
///
/// - PC は縦一列（番号＋サムネイル）、スマホは横スクロール。
/// - 編集可能なら: ドラッグで並べ替え（挿入位置に線を出す）・各サムネイルの ⋯ メニュー
///   （下に追加・複製・前後へ移動・削除）・下端の「新しいスライド」（レイアウトを選んで追加）。
/// - キーボード（サムネイルにフォーカス）: ↑↓ で選択、⌥↑↓（⌘↑↓）で移動、⌘D で複製、Delete で削除。
///   削除はトーストの「元に戻す」で戻せる。

import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  Copy,
  Eye,
  EyeOff,
  LayoutTemplate,
  MoreHorizontal,
  Plus,
  Trash2,
} from "lucide-react";
import * as React from "react";
import type * as Y from "yjs";

import { SlideFrame } from "@/components/slides/slide-frame";
import { keepCanvasFocus } from "@/components/slides/editor-bridge";
import type { DeckChrome } from "@/components/slides/use-slides";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { toast } from "@/components/ui/use-toast";
import { shortcutLabel, useModKeyLabel } from "@/hooks/use-mod-key";
import type { SlideData } from "@/lib/slides-api";
import { readSlideById } from "@/lib/slides-doc";
import { decodeSlidesClip, encodeSlidesClip, SLIDES_CLIP_MIME } from "@/lib/slides/clipboard";
import {
  addSlideStep,
  duplicateSlideStep,
  insertSlidesStep,
  moveSlideStep,
  removeSlideStep,
  setSlideHiddenStep,
} from "@/lib/slides/deck-steps";
import type { SlideTheme } from "@/lib/slides/design";
import type { DeckStep } from "@/lib/slides/history";
import { layoutPreviewHtml, SLIDE_LAYOUTS, type SlideLayout } from "@/lib/slides/layouts";
import { cn } from "@/lib/utils";

/// レイアウトの一覧（新しいスライドの追加・いまのスライドのレイアウト変更）。
export function LayoutGallery({
  theme,
  onPick,
  testId = "slide-layout",
  current = null,
}: {
  theme: SlideTheme;
  onPick: (layout: SlideLayout) => void;
  /// テストの目印の接頭辞（一覧は `<testId>-gallery`・各項目は `<testId>-<id>`）。
  testId?: string;
  /// いまのスライドのレイアウト（レイアウトの変更で印を付ける。新しいスライドの追加では無し）。
  current?: string | null;
}) {
  return (
    // 列の数は置き場所の幅で決める（ポップオーバーの広い作業面では 5 列にし、25 のレイアウトを 900px の高さでも
    // 1 画面に収める。4 列では 7 行になり、最後の行が画面の下端で切れてスクロールしないと見えなかった）。
    <div className="@container">
      <div className="grid grid-cols-3 gap-2 @lg:grid-cols-4 @2xl:grid-cols-5" data-testid={`${testId}-gallery`}>
        {SLIDE_LAYOUTS.map((l) => (
          <button
            key={l.id}
            type="button"
            onClick={() => onPick(l)}
            aria-current={l.id === current ? "true" : undefined}
            className="group rounded-lg p-1 text-left transition-colors hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            data-testid={`${testId}-${l.id}`}
          >
            {/* いまのレイアウトはテーマの一覧と同じ印（枠とチェック）で示す。 */}
            <div className="relative">
              <SlideFrame
                slide={{ id: l.id, html: layoutPreviewHtml(l), notes: "", bg: null, hidden: false }}
                title={`${l.label} のレイアウト`}
                theme={theme}
                className={cn(
                  "rounded-md shadow-none transition-shadow group-hover:shadow-sm",
                  l.id === current && "ring-2 ring-primary ring-offset-2 ring-offset-popover",
                )}
              />
              {l.id === current ? (
                <span className="absolute -right-1 -top-1 grid size-4 place-items-center rounded-full bg-primary text-primary-foreground shadow-sm">
                  <Check className="size-2.5" strokeWidth={3.5} aria-hidden />
                </span>
              ) : null}
            </div>
            <div
              className={cn(
                "mt-1 truncate px-0.5 text-xs",
                l.id === current ? "font-medium text-foreground" : "text-foreground/80",
              )}
            >
              {l.label}
            </div>
          </button>
        ))}
      </div>
    </div>
  );
}

/// スライドの一覧（サムネイル列）。エディタの書式状態の更新で作業面が描き直されても、
/// 一覧の props（slides・選択・テーマ）が変わらない限り描き直さない。
export const SlideFilmstrip = React.memo(SlideFilmstripImpl);

/// 作業面が 48rem より狭いときの細い形（スマホの横並びの形とは別。md 以上だけに効かせる）。
const COMPACT_STRIP = "md:@max-3xl/slides:w-[7.5rem]";

function SlideFilmstripImpl({
  doc,
  slides,
  selectedId,
  onSelect,
  editable,
  theme,
  chrome,
  onFlush,
  onStep,
  onUndoStep,
}: {
  doc: Y.Doc;
  slides: SlideData[];
  selectedId: string | null;
  onSelect: (id: string) => void;
  editable: boolean;
  theme: SlideTheme;
  /// デッキの枠（サムネイルにもページ番号・フッターを出す）。
  chrome?: DeckChrome;
  /// 編集中のスライドの未確定の編集を確定させる（複製・削除がその内容を写すため）。
  onFlush?: () => Promise<void>;
  /// 一覧での操作（追加・削除・複製・並べ替え・非表示・貼り付け）を、元に戻す履歴へ積む。
  onStep?: (step: DeckStep | null) => void;
  /// 指定の操作だけを戻す（削除の通知の「元に戻す」）。
  onUndoStep?: (step: DeckStep) => void;
}) {
  const modKey = useModKeyLabel();
  const stripRef = React.useRef<HTMLDivElement>(null);
  const [dragId, setDragId] = React.useState<string | null>(null);
  /// ドロップ先（移動後の index ではなく「この index の手前」）。
  const [dropBefore, setDropBefore] = React.useState<number | null>(null);
  const [layoutOpen, setLayoutOpen] = React.useState(false);
  // 細い形では追加ボタンが記号だけになるので、そのときだけ名前を吹き出しで出す
  // （文字が見えている幅では同じ言葉を重ねない）。文字が sr-only（1px）かどうかで見分ける。
  const addLabelRef = React.useRef<HTMLSpanElement>(null);
  const [addTip, setAddTip] = React.useState(false);

  const selectedIndex = slides.findIndex((s) => s.id === selectedId);

  // 選択中のサムネイルをストリップ内に見せる。scrollIntoView は外側（スマホの縦スクロール）
  // まで動かすため、ストリップだけを動かす。
  React.useEffect(() => {
    const strip = stripRef.current;
    const el = strip?.querySelector<HTMLElement>('[aria-current="true"]');
    if (!strip || !el) return;
    const s = strip.getBoundingClientRect();
    const r = el.getBoundingClientRect();
    if (r.left < s.left) strip.scrollLeft += r.left - s.left - 8;
    else if (r.right > s.right) strip.scrollLeft += r.right - s.right + 8;
    if (r.top < s.top) strip.scrollTop += r.top - s.top - 8;
    else if (r.bottom > s.bottom) strip.scrollTop += r.bottom - s.bottom + 8;
  }, [selectedId]);

  /// サムネイルへフォーカスを移す。足したばかりのスライドはまだ描かれていないことがあるので、
  /// 現れるまで数フレーム待つ。
  const focusThumb = (id: string, frames = 6) => {
    requestAnimationFrame(() => {
      const el = stripRef.current?.querySelector<HTMLElement>(`[data-slide-id="${CSS.escape(id)}"]`);
      if (el) el.focus();
      else if (frames > 0) focusThumb(id, frames - 1);
    });
  };

  const add = (afterId: string | null, html?: string) => {
    const { id, step } = addSlideStep(doc, afterId, html, selectedId);
    onStep?.(step);
    onSelect(id);
    return id;
  };

  /// 編集中のスライドに触る操作の前に、エディタの未確定分を Yjs へ確定させる。続けて押した操作は
  /// 前の描画の値を持つことがあるので、選択は最新の値で見る。
  const selectedRef = React.useRef(selectedId);
  React.useLayoutEffect(() => {
    selectedRef.current = selectedId;
  });
  const settle = async (id: string) => {
    if (id === selectedRef.current) await onFlush?.();
  };

  // 削除の通知は 1 つだけ出す（続けて消すと同じ文言の通知が積み上がるため、前のものは閉じる。
  // 元に戻せるのは直近の削除）。
  const removeToastRef = React.useRef<{ dismiss: () => void } | null>(null);
  // 削除は押した順に 1 件ずつ行う（確定を待つ間に次の削除が先に済むと、通知と「元に戻す」が
  // 最後に消したものとずれる）。
  const removing = React.useRef<Promise<void>>(Promise.resolve());
  /// 削除を待っているスライド（続けて押したキーの対象・フォーカスの移り先から外す）。
  const pendingRemoval = React.useRef(new Set<string>());

  /// `copied` は切り取り用: クリップボードに最新の中身を書けたか。書けなければ消さない（消すと、
  /// 書いている途中の文字がどこにも残らない）。
  const remove = (id: string, copied?: Promise<boolean>) => {
    pendingRemoval.current.add(id);
    const run = removing.current
      .then(async () => {
        if (copied && !(await copied)) {
          toast({ description: "書いている途中の文字をコピーできなかったため、スライドは切り取っていません" });
          focusThumb(id);
          return;
        }
        await removeNow(id);
      })
      .finally(() => pendingRemoval.current.delete(id));
    removing.current = run.catch(() => undefined);
    return run;
  };

  const removeNow = async (id: string) => {
    await settle(id);
    // 位置・元に戻す用の控え（確定後の本文）・隣は、消す瞬間の文書から取る。
    const removed = removeSlideStep(doc, id);
    if (!removed) return;
    const { index, neighbor, step } = removed;
    onStep?.(step);
    // 消したら隣（次、無ければ前）を選ぶ。
    if (neighbor) onSelect(neighbor);
    removeToastRef.current?.dismiss();
    const t = toast({
      description: (
        <span className="flex items-center gap-3">
          <span>スライド {index + 1} を削除しました</span>
          <button
            type="button"
            className="-my-1 ml-auto shrink-0 rounded-md px-2 py-1 text-sm font-semibold text-primary hover:bg-accent"
            onClick={() => {
              onUndoStep?.(step);
              t.dismiss();
            }}
            data-testid="slide-undo-remove"
          >
            元に戻す
          </button>
        </span>
      ),
    });
    removeToastRef.current = t;
  };

  const duplicate = async (id: string) => {
    await settle(id);
    const done = duplicateSlideStep(doc, id);
    if (!done) return null;
    onStep?.(done.step);
    onSelect(done.id);
    return done.id;
  };

  const toggleHidden = (slide: SlideData) => {
    onStep?.(setSlideHiddenStep(doc, slide.id, !slide.hidden));
    focusThumb(slide.id);
  };

  const move = (id: string, to: number) => {
    onStep?.(moveSlideStep(doc, id, to));
    focusThumb(id);
  };

  const onKeyDown = (e: React.KeyboardEvent, slide: SlideData, index: number) => {
    const mod = e.metaKey || e.ctrlKey;
    const prevKey = e.key === "ArrowUp" || e.key === "ArrowLeft";
    const nextKey = e.key === "ArrowDown" || e.key === "ArrowRight";
    // ⌥↑↓ と ⌘↑↓（Google スライドと同じ）で並べ替える。修飾キー付きの矢印で選択だけ動かすと、
    // 続く Delete が別のスライドに掛かる。
    if ((prevKey || nextKey) && (e.altKey || mod) && editable) {
      e.preventDefault();
      move(slide.id, index + (prevKey ? -1 : 1));
      return;
    }
    if (prevKey || nextKey) {
      e.preventDefault();
      const target = slides[index + (prevKey ? -1 : 1)];
      if (target) {
        onSelect(target.id);
        focusThumb(target.id);
      }
      return;
    }
    if (e.key === "Home" || e.key === "End") {
      e.preventDefault();
      const target = e.key === "Home" ? slides[0] : slides[slides.length - 1];
      if (target) {
        onSelect(target.id);
        focusThumb(target.id);
      }
      return;
    }
    if (!editable) return;
    if ((e.key === "Delete" || e.key === "Backspace") && slides.length > 0) {
      e.preventDefault();
      // 続けて押すと、一覧はまだ消す前の並びのことがある。消すのを待っているものは除いて隣を決める。
      const alive = slides.filter((s) => !pendingRemoval.current.has(s.id));
      const at = alive.findIndex((s) => s.id === slide.id);
      if (at < 0) return;
      void remove(slide.id);
      const neighbor = alive[at + 1] ?? alive[at - 1];
      if (neighbor) focusThumb(neighbor.id);
      return;
    }
    if (mod && e.key.toLowerCase() === "d") {
      e.preventDefault();
      // 選んだ側（足したスライド）へフォーカスも移す（続く Delete・矢印がそのスライドに掛かるように）。
      void duplicate(slide.id).then((next) => next && focusThumb(next));
      return;
    }
    if (e.key === "Enter" && mod) {
      e.preventDefault();
      focusThumb(add(slide.id));
    }
  };

  // ── コピー・切り取り・貼り付け（サムネイルにフォーカスがあるとき。別のデッキへも写せる） ──
  const thumbIdOf = (el: Element) => el.closest("[data-slide-id]")?.getAttribute("data-slide-id") ?? null;
  /// クリップボードの操作が向かう一覧の中の要素。選択範囲が無いと Chrome は copy / paste を body に
  /// 送るので、そのときはフォーカスのある要素で決める。一覧の外なら null（ほかの入力欄の操作は奪わない）。
  const clipTargetOf = (e: Event): Element | null => {
    const strip = stripRef.current;
    if (!strip) return null;
    const target = e.target instanceof Element ? e.target : null;
    if (target && strip.contains(target)) return target;
    if (target && target !== document.body && target !== document.documentElement) return null;
    const active = document.activeElement;
    return active && strip.contains(active) ? active : null;
  };
  // ページ内のコピー・切り取りの回数。書き直しは、その間にほかのコピーが起きていたら行わない（後から
  // コピーしたものを、古いスライドで上書きしない）。
  const clipSeq = React.useRef(0);
  const copyPending = React.useRef<object | null>(null);
  React.useEffect(() => {
    const bump = () => {
      clipSeq.current += 1;
    };
    document.addEventListener("copy", bump, true);
    document.addEventListener("cut", bump, true);
    return () => {
      document.removeEventListener("copy", bump, true);
      document.removeEventListener("cut", bump, true);
    };
  }, []);
  // Safari は、選択範囲の無いボタンにフォーカスがあるとコピー・貼り付けを無効にする。サムネイルの上では
  // before* を止めて、copy / cut / paste が届くようにする。
  React.useEffect(() => {
    const enable = (e: Event) => {
      if (clipTargetOf(e)) e.preventDefault();
    };
    const kinds = ["beforecopy", "beforecut", "beforepaste"] as const;
    for (const k of kinds) document.addEventListener(k, enable);
    return () => {
      for (const k of kinds) document.removeEventListener(k, enable);
    };
  }, []);
  /// サムネイルのスライドをクリップボードへ書く。`copied` は最新の中身（書いている途中の文字を含む）を
  /// 書けたかで決まる。
  const copyThumb = (e: ClipboardEvent, el: Element): { slide: SlideData; copied: Promise<boolean> } | null => {
    const id = thumbIdOf(el);
    const slide = id ? readSlideById(doc, id) : null;
    if (!slide) return null;
    e.preventDefault();
    const data = encodeSlidesClip([slide]);
    if (!data) {
      toast({ description: "スライドが大きすぎるため、コピーできません" });
      return null;
    }
    e.clipboardData?.setData(SLIDES_CLIP_MIME, data);
    // copy イベントの中でしか同期で書けないので、まずいまの文書の中身で書く。キャンバスで書いている
    // 途中の文字がまだ文書に届いていなければ、確定を待ってから同じ操作の続きとして書き直す。
    if (id === selectedRef.current && onFlush) {
      const seq = clipSeq.current;
      // 書き直しを待っている間は一覧に印を付ける（書き直しの途中で画面を離れると、ブラウザによっては
      // クリップボードへの書き込みが失われる。E2E はこの印が消えてから移る）。
      const strip = stripRef.current;
      const token = {};
      copyPending.current = token;
      strip?.setAttribute("data-copy-pending", "");
      const copied = onFlush().then(() => {
        // 後から別のコピーが起きていたら、そちらが今のクリップボード（この中身の書き直しは要らない）。
        if (clipSeq.current !== seq) return true;
        const fresh = readSlideById(doc, slide.id);
        if (!fresh || fresh.html === slide.html) return true;
        const freshData = encodeSlidesClip([fresh]);
        if (!freshData) {
          toast({ description: "スライドが大きすぎるため、コピーできません" });
          return false;
        }
        const rewrite = (ev: ClipboardEvent) => {
          ev.preventDefault();
          ev.stopImmediatePropagation();
          ev.clipboardData?.setData(SLIDES_CLIP_MIME, freshData);
        };
        document.addEventListener("copy", rewrite, { capture: true, once: true });
        let ok = false;
        try {
          ok = document.execCommand("copy");
        } finally {
          document.removeEventListener("copy", rewrite, { capture: true });
        }
        // 操作から時間が経つとブラウザが書き直しを許さない（Safari など）。黙って古い中身にしない。
        if (!ok) toast({ description: "書いている途中の文字は、コピーに含まれていません" });
        return ok;
      }).catch(() => false);
      void copied.finally(() => {
        // 書き直し自身もコピーなので、回数ではなく自分が最後の待ちかで見る。
        if (copyPending.current === token) strip?.removeAttribute("data-copy-pending");
      });
      return { slide, copied };
    }
    return { slide, copied: Promise.resolve(true) };
  };
  const onCut = (e: ClipboardEvent, el: Element) => {
    if (!editable) return;
    // 続けて押すと、一覧はまだ消す前の並びのことがある。消すのを待っているものは除いて隣を決める。
    const alive = slides.filter((s) => !pendingRemoval.current.has(s.id));
    const at = alive.findIndex((s) => s.id === thumbIdOf(el));
    if (at < 0) return;
    const clip = copyThumb(e, el);
    if (!clip) return;
    void remove(clip.slide.id, clip.copied);
    const neighbor = alive[at + 1] ?? alive[at - 1];
    // 最後の 1 枚を切り取ったら一覧そのものにフォーカスを残す（続く ⌘V で戻せるように）。
    if (neighbor) focusThumb(neighbor.id);
    else stripRef.current?.focus();
  };
  const onPaste = (e: ClipboardEvent, el: Element) => {
    if (!editable) return;
    const raw = e.clipboardData?.getData(SLIDES_CLIP_MIME);
    if (!raw) return;
    e.preventDefault();
    const items = decodeSlidesClip(raw);
    if (!items) {
      toast({ description: "スライドを貼り付けられませんでした" });
      return;
    }
    const { ids, step } = insertSlidesStep(doc, thumbIdOf(el) ?? selectedId, items, selectedId);
    onStep?.(step);
    const first = ids[0];
    if (first) {
      onSelect(first);
      focusThumb(first);
    }
  };
  // document で受ける（body に送られた操作も拾うため）。描画ごとの最新の処理を ref から呼ぶ。
  const clipHandlers = React.useRef({ copy: copyThumb, cut: onCut, paste: onPaste });
  clipHandlers.current = { copy: copyThumb, cut: onCut, paste: onPaste };
  React.useEffect(() => {
    const on = (kind: "copy" | "cut" | "paste") => (e: Event) => {
      if (e.defaultPrevented || !(e instanceof ClipboardEvent)) return;
      const el = clipTargetOf(e);
      if (!el) return;
      const h = clipHandlers.current;
      if (kind === "copy") void h.copy(e, el);
      else h[kind](e, el);
    };
    const handlers = { copy: on("copy"), cut: on("cut"), paste: on("paste") };
    for (const [k, fn] of Object.entries(handlers)) document.addEventListener(k, fn);
    return () => {
      for (const [k, fn] of Object.entries(handlers)) document.removeEventListener(k, fn);
    };
  }, []);

  // ── ドラッグで並べ替え（HTML5 DnD・サムネイルの上下半分で挿入位置を決める） ──
  const onDragOver = (e: React.DragEvent, index: number) => {
    if (!dragId) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const vertical = rect.height > rect.width * 0.4 && window.matchMedia("(min-width: 768px)").matches;
    const after = vertical ? e.clientY > rect.top + rect.height / 2 : e.clientX > rect.left + rect.width / 2;
    setDropBefore(after ? index + 1 : index);
  };
  const onDrop = (e: React.DragEvent) => {
    // 一覧の並べ替え以外（外から落としたファイルなど）は受けない（ワークスペースがスライドに入れる）。
    if (dragId === null) return;
    e.preventDefault();
    if (dropBefore !== null) {
      const from = slides.findIndex((s) => s.id === dragId);
      // 「before 位置」→ 移動後の index（自分より後ろへ動かす時は自分が抜けた分 1 つ詰める）。
      const to = dropBefore > from ? dropBefore - 1 : dropBefore;
      if (from >= 0 && to !== from) move(dragId, to);
    }
    setDragId(null);
    setDropBefore(null);
  };

  return (
    <div
      className={cn(
        "flex w-[13.5rem] shrink-0 flex-col border-r border-border/60 bg-sidebar/40",
        // 作業面が狭い（アシスタントを開いた・窓が小さい）ときは細くして、スライドを広く取る。
        // 番号はサムネイルの上に重ね、追加ボタンは記号だけにする。
        COMPACT_STRIP,
        "max-md:order-last max-md:mt-auto max-md:w-full max-md:border-r-0 max-md:border-t",
      )}
      data-testid="slide-filmstrip"
    >
      <div
        ref={stripRef}
        role="listbox"
        aria-label="スライド一覧"
        aria-orientation="vertical"
        // 矢印・Tab の移動はサムネイル（roving tabindex）で行う。一覧そのものは、最後の 1 枚を切り取った後の
        // 貼り付け先としてだけフォーカスを受ける。
        tabIndex={-1}
        className={cn(
          "min-h-0 flex-1 overflow-y-auto overscroll-y-contain py-3 pl-1.5 pr-3 md:@max-3xl/slides:px-2",
          "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/50",
          "max-md:flex max-md:flex-none max-md:gap-2 max-md:overflow-x-auto max-md:overflow-y-hidden max-md:overscroll-x-contain max-md:px-3 max-md:py-2",
        )}
        onDragLeave={(e) => {
          if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setDropBefore(null);
        }}
      >
        {slides.map((slide, i) => {
          const selected = slide.id === selectedId;
          return (
            <div
              key={slide.id}
              className="relative max-md:shrink-0"
              onDragOver={(e) => onDragOver(e, i)}
              onDrop={onDrop}
            >
              {dropBefore === i ? <DropLine /> : null}
              <div
                className={cn(
                  "group relative flex items-start gap-1.5 py-1.5 max-md:w-28 max-md:py-0",
                  dragId === slide.id && "opacity-40",
                )}
              >
                <span
                  className={cn(
                    "w-5 shrink-0 pt-0.5 text-right text-[11px] font-medium tabular-nums text-muted-foreground max-md:hidden",
                    "md:@max-3xl/slides:hidden",
                    selected && "text-foreground",
                  )}
                  aria-hidden
                >
                  {i + 1}
                </span>
                <button
                  type="button"
                  role="option"
                  aria-selected={selected}
                  onClick={() => onSelect(slide.id)}
                  onKeyDown={(e) => onKeyDown(e, slide, i)}
                  draggable={editable}
                  onDragStart={(e) => {
                    setDragId(slide.id);
                    e.dataTransfer.effectAllowed = "move";
                    e.dataTransfer.setData("text/plain", slide.id);
                  }}
                  onDragEnd={() => {
                    setDragId(null);
                    setDropBefore(null);
                  }}
                  tabIndex={selected || (selectedIndex < 0 && i === 0) ? 0 : -1}
                  data-slide-id={slide.id}
                  aria-label={slide.hidden ? `スライド ${i + 1}（発表でスキップ）` : `スライド ${i + 1}`}
                  aria-current={selected ? "true" : undefined}
                  className={cn(
                    "relative block min-w-0 flex-1 rounded-[9px] p-[3px] text-left outline-none transition-[box-shadow,background-color]",
                    "focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background",
                    // 操作メニューを開いている間は、そのスライドが対象だと分かるようにホバーと同じ地を残す。
                    selected ? "bg-[#3b6cf6] shadow-sm" : "hover:bg-foreground/10 group-has-[[data-state=open]]:bg-foreground/10",
                    editable && "cursor-grab active:cursor-grabbing",
                  )}
                >
                  <SlideFrame
                    slide={slide}
                    theme={theme}
                    chrome={chrome ? { ...chrome, page: i + 1 } : undefined}
                    title={`スライド ${i + 1} サムネイル`}
                    className={cn("rounded-[6px] border-black/[0.08] shadow-none", slide.hidden && "opacity-40")}
                  />
                  {slide.hidden ? (
                    <span
                      className="absolute bottom-1.5 right-1.5 flex size-5 items-center justify-center rounded bg-background/95 text-foreground/75 shadow-sm ring-1 ring-black/5"
                      data-testid="slide-thumb-hidden"
                      aria-hidden
                    >
                      <EyeOff className="size-3.5" />
                    </span>
                  ) : null}
                  <span
                    className="absolute bottom-1.5 left-1.5 rounded bg-background/90 px-1 text-[10.5px] font-medium tabular-nums text-muted-foreground md:hidden md:@max-3xl/slides:block"
                    data-testid="slide-thumb-number"
                  >
                    {i + 1}
                  </span>
                </button>
                {editable ? (
                  <DropdownMenu>
                    <DropdownMenuTrigger asChild>
                      <button
                        type="button"
                        aria-label={`スライド ${i + 1} の操作`}
                        className={cn(
                          "absolute right-1.5 top-[0.6rem] flex size-6 items-center justify-center rounded-md bg-background/95 text-foreground/70 opacity-0 shadow-sm ring-1 ring-black/5 transition-opacity hover:text-foreground focus-visible:opacity-100 group-hover:opacity-100 data-[state=open]:opacity-100",
                          "max-md:hidden",
                        )}
                        data-testid="slide-thumb-menu"
                      >
                        <MoreHorizontal className="size-4" aria-hidden />
                      </button>
                    </DropdownMenuTrigger>
                    <DropdownMenuContent align="start" className="w-max min-w-56" onCloseAutoFocus={keepCanvasFocus}>
                      <DropdownMenuItem onSelect={() => add(slide.id)} aria-keyshortcuts="Meta+Enter Control+Enter">
                        <Plus aria-hidden />
                        下に新しいスライド
                        <KeyHint>{modKey === "⌘" ? "⌘↵" : "Ctrl+Enter"}</KeyHint>
                      </DropdownMenuItem>
                      <DropdownMenuItem
                        onSelect={() => void duplicate(slide.id)}
                        aria-keyshortcuts="Meta+D Control+D"
                        data-testid="slide-duplicate"
                      >
                        <Copy aria-hidden />
                        複製
                        <KeyHint>{shortcutLabel("⌘D", modKey)}</KeyHint>
                      </DropdownMenuItem>
                      <DropdownMenuItem onSelect={() => toggleHidden(slide)} data-testid="slide-toggle-hidden">
                        {slide.hidden ? <Eye aria-hidden /> : <EyeOff aria-hidden />}
                        {slide.hidden ? "発表で表示する" : "発表でスキップ"}
                      </DropdownMenuItem>
                      <DropdownMenuSeparator />
                      <DropdownMenuItem
                        disabled={i === 0}
                        onSelect={() => move(slide.id, i - 1)}
                        aria-keyshortcuts="Alt+ArrowUp"
                      >
                        <ArrowUp aria-hidden />
                        前へ移動
                        <KeyHint>{modKey === "⌘" ? "⌥↑" : "Alt+↑"}</KeyHint>
                      </DropdownMenuItem>
                      <DropdownMenuItem
                        disabled={i === slides.length - 1}
                        onSelect={() => move(slide.id, i + 1)}
                        aria-keyshortcuts="Alt+ArrowDown"
                      >
                        <ArrowDown aria-hidden />
                        後ろへ移動
                        <KeyHint>{modKey === "⌘" ? "⌥↓" : "Alt+↓"}</KeyHint>
                      </DropdownMenuItem>
                      <DropdownMenuSeparator />
                      <DropdownMenuItem
                        variant="destructive"
                        onSelect={() => void remove(slide.id)}
                        aria-keyshortcuts="Delete"
                        data-testid="slide-remove"
                      >
                        <Trash2 aria-hidden />
                        削除
                        <KeyHint>Delete</KeyHint>
                      </DropdownMenuItem>
                    </DropdownMenuContent>
                  </DropdownMenu>
                ) : null}
              </div>
              {dropBefore === slides.length && i === slides.length - 1 ? <DropLine after /> : null}
            </div>
          );
        })}
      </div>
      {editable ? (
        <div className="flex items-center gap-1 border-t border-border/60 p-2 max-md:pb-[max(0.5rem,env(safe-area-inset-bottom))]">
          <Tooltip
            open={addTip}
            onOpenChange={(open) => setAddTip(open && (addLabelRef.current?.offsetWidth ?? 0) <= 1)}
          >
            <TooltipTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-9 flex-1 justify-start gap-2 px-2.5 text-[13px] font-medium max-md:h-10 md:@max-3xl/slides:justify-center"
                onClick={() => add(selectedId)}
                data-testid="slide-add"
              >
                <Plus className="size-4" aria-hidden />
                <span ref={addLabelRef} className="md:@max-3xl/slides:sr-only">
                  新しいスライド
                </span>
              </Button>
            </TooltipTrigger>
            <TooltipContent side="top">新しいスライド</TooltipContent>
          </Tooltip>
          <Popover open={layoutOpen} onOpenChange={setLayoutOpen}>
            <PopoverTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="size-9 max-md:size-10"
                aria-label="レイアウトを選んで追加"
                data-testid="slide-add-layout"
              >
                <LayoutTemplate className="size-4" aria-hidden />
                <ChevronDown className="-ml-1.5 size-3 opacity-60" aria-hidden />
              </Button>
            </PopoverTrigger>
            <PopoverContent
              side="right"
              align="end"
              collisionPadding={12}
              // 一覧の右に開くので、幅はボタンの右に空いている幅までにする（サイドバーを開いたときや 1024px 以下の画面で、
              // 決まった幅のままでは右端が画面の外に出た）。列の数は幅に合わせて 3〜5 列に変わる。
              className="max-h-(--radix-popover-content-available-height) w-[min(38rem,var(--radix-popover-content-available-width))] overflow-y-auto p-3 max-md:w-[calc(100vw-1.5rem)] lg:w-[min(46rem,var(--radix-popover-content-available-width))]"
              // 選んですぐキャンバスの文字を押したとき、閉じる動きの後でボタンへフォーカスを戻して奪わない。
              onCloseAutoFocus={keepCanvasFocus}
            >
              <div className="mb-2 text-sm font-medium">レイアウトを選んで追加</div>
              <LayoutGallery
                theme={theme}
                onPick={(l) => {
                  add(selectedId, l.html);
                  setLayoutOpen(false);
                }}
              />
            </PopoverContent>
          </Popover>
        </div>
      ) : null}
    </div>
  );
}

function DropLine({ after }: { after?: boolean }) {
  return (
    <div
      className={cn(
        "pointer-events-none absolute left-6 right-0 z-10 h-[3px] rounded-full bg-[#3b6cf6] md:@max-3xl/slides:left-0 max-md:bottom-0 max-md:left-auto max-md:top-0 max-md:h-auto max-md:w-[3px]",
        after ? "-bottom-[2px] max-md:-right-[5px]" : "-top-[2px] max-md:-left-[5px]",
      )}
      aria-hidden
    />
  );
}

/// メニュー項目の右端に出すキー操作の手がかり。読み上げには項目の aria-keyshortcuts で伝え、
/// 項目名に記号を混ぜない。
function KeyHint({ children }: { children: React.ReactNode }) {
  return (
    <span className="ml-auto pl-6 text-xs text-muted-foreground" aria-hidden>
      {children}
    </span>
  );
}
