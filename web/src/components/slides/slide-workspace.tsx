"use client";

/// スライドワークスペース（Task 11.1/11.2）。フィルムストリップ＋作業面を一元ホストし、
/// editor 権限なら GrapesJS 砂箱エディタ＋ツールバー、viewer なら安全な閲覧フレームを出す。
/// スライドの追加/削除/並べ替え・ノート・背景・テーマは親（ここ）が Yjs へ書く。
///
/// - PC（md 以上）: 左に縦のフィルムストリップ、右に ツールバー / キャンバス / スピーカーノート。
/// - スマホ（md 未満）: メインを全幅にし、ストリップはスライドの下に横スクロール（‹ › で前後）。
///   タッチかつ狭い画面では GrapesJS 編集を既定にせず閲覧表示にする（「それでも編集する」で切替）。
/// - エクスポート・プレゼンの開始はページのクローム（⋯ / PC のバー）が持ち、状態だけ受け取る。

import { ChevronLeft, ChevronRight, Eye, Pencil, Play, TriangleAlert } from "lucide-react";
import * as React from "react";
import type * as Y from "yjs";

import { CANVAS_DRAG_TYPE, type EditorState, type ImagePlace } from "@/components/slides/editor-bridge";
import { ExportDialog } from "@/components/slides/export-dialog";
import { PresentMode } from "@/components/slides/present-mode";
import { SlideEditorHost, type EditorController } from "@/components/slides/slide-editor-host";
import { LayoutGallery, SlideFilmstrip } from "@/components/slides/slide-filmstrip";
import { readSlidesForExport } from "@/components/slides/slide-export";
import { SlideFrame } from "@/components/slides/slide-frame";
import { printDeck } from "@/components/slides/slide-print";
import { SlideToolbar } from "@/components/slides/slide-toolbar";
import { SpeakerNotes } from "@/components/slides/speaker-notes";
import { useDeckChrome, useSlides, useSlideTheme } from "@/components/slides/use-slides";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/ui/empty-state";
import { toast } from "@/components/ui/use-toast";
import { useSlideImageInsert } from "@/components/slides/slide-image-insert";
import { useMediaQuery } from "@/hooks/use-media-query";
import { useDeckHistory } from "@/components/slides/use-deck-history";
import { readSlideHtml } from "@/lib/slides-doc";
import {
  addSlideStep,
  setDeckFooterStep,
  setDeckPageNumbersStep,
  setDeckThemeStep,
  setSlideBackgroundStep,
} from "@/lib/slides/deck-steps";
import { safeBackground, SLIDE_HEIGHT, SLIDE_WIDTH, slideSurface } from "@/lib/slides/design";
import { layoutOf } from "@/lib/slides/layouts";
import { cn } from "@/lib/utils";

/// プレゼン・エクスポートの開閉（クロームから開くため親が持つ）。
export function useSlideOverlays() {
  const [presenting, setPresenting] = React.useState(false);
  const [exporting, setExporting] = React.useState(false);
  const onPresent = React.useCallback(() => setPresenting(true), []);
  const [printing, setPrinting] = React.useState(false);
  const onExport = React.useCallback(() => setExporting(true), []);
  const onPrint = React.useCallback(() => setPrinting(true), []);
  return { presenting, setPresenting, exporting, setExporting, printing, setPrinting, onPresent, onExport, onPrint };
}

/// 親要素に収まる最大の 16:9 の幅（px）。要素は後から現れる（エディタ不可への切替・
/// 0 → 1 枚・モバイルの編集/閲覧切替）ため、ref オブジェクトではなく要素そのものを見る。
function useFitWidth(el: HTMLElement | null, padding: number): number {
  const [width, setWidth] = React.useState(0);
  React.useEffect(() => {
    if (!el) return;
    const observer = new ResizeObserver(([entry]) => {
      const w = entry.contentRect.width - padding * 2;
      const h = entry.contentRect.height - padding * 2;
      setWidth(Math.max(Math.min(w, (h * SLIDE_WIDTH) / SLIDE_HEIGHT), 0));
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [el, padding]);
  return width;
}

/// 入力欄・編集面にフォーカスがあるか（作業面のキー操作を横取りしない）。
function isTypingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return (
    target.isContentEditable ||
    ["INPUT", "TEXTAREA", "SELECT", "IFRAME"].includes(target.tagName) ||
    target.closest('[role="menu"],[role="dialog"],[role="listbox"]') !== null
  );
}

export function SlideWorkspace({
  doc,
  editable,
  name = "スライド",
  onSelectionChange,
  presenting,
  onPresentingChange,
  exporting,
  onExportingChange,
  printing = false,
  onPrintingChange,
  imageFolder,
}: {
  doc: Y.Doc;
  editable: boolean;
  /// ファイル名（拡張子なし・pptx エクスポート名に使う）。
  name?: string;
  /// 要素選択の変化（Task 11.10）。アシスタントパネルが開いていれば自動挿入する。
  onSelectionChange?: (selection: { slideId: string; html: string } | null) => void;
  /// プレゼンモードの表示（[`useSlideOverlays`]）。
  presenting: boolean;
  onPresentingChange: (open: boolean) => void;
  /// エクスポートダイアログの表示。
  exporting: boolean;
  onExportingChange: (open: boolean) => void;
  /// PDF の書き出し（印刷ダイアログ）を始める合図。始めたら `onPrintingChange(false)` で戻す。
  printing?: boolean;
  onPrintingChange?: (printing: boolean) => void;
  /// 画像をアップロードするフォルダ（スライドと同じフォルダ）。分からなければドライブの最上位に置く。
  imageFolder?: () => Promise<string | undefined>;
}) {
  const slides = useSlides(doc);
  const theme = useSlideTheme(doc);
  const chrome = useDeckChrome(doc);
  const [selectedId, setSelectedId] = React.useState<string | null>(null);
  // エディタバンドル未配備（/builtin 404）時の閲覧フォールバック。
  const [editorUnavailable, setEditorUnavailable] = React.useState(false);
  // タッチかつ狭い画面では GrapesJS（マウス前提の砂箱エディタ）を既定にしない。
  const narrowTouch = useMediaQuery("(pointer: coarse) and (max-width: 767.98px)");
  const [forceEdit, setForceEdit] = React.useState(false);
  const [editorState, setEditorState] = React.useState<EditorState | null>(null);
  /// キャンバスを押した・Escape を押した回数（ツールバーのポップオーバーを閉じる合図）。
  const [canvasDismiss, setCanvasDismiss] = React.useState(0);
  const controllerRef = React.useRef<EditorController | null>(null);
  const [viewerEl, setViewerEl] = React.useState<HTMLDivElement | null>(null);
  const narrow = useMediaQuery("(max-width: 767.98px)");
  const fitWidth = useFitWidth(viewerEl, narrow ? 12 : 32);
  const flushEditor = React.useCallback(() => controllerRef.current?.flush() ?? Promise.resolve(), []);
  // 選択の解決: 未選択/消滅時は先頭スライドへ寄せる。
  const selected = slides.find((s) => s.id === selectedId) ?? slides[0] ?? null;
  const selectedRef = React.useRef<string | null>(null);
  selectedRef.current = selected?.id ?? null;
  const imageInsert = useSlideImageInsert({
    insert: React.useCallback(
      (node: string, alt: string, place?: ImagePlace) => controllerRef.current?.insertImage(node, alt, place),
      [],
    ),
    replace: React.useCallback(
      (node: string, target: string, token: string) => {
        // 選んでいる間に元の画像が消されていたら差し替えない（ほかの画像や新しい画像にしない）。
        const id = selectedRef.current;
        const html = id ? readSlideHtml(doc, id) : null;
        if (!html?.toLowerCase().includes(target)) {
          toast({ title: "画像を差し替えませんでした", description: "差し替える画像がスライドから消えていました。" });
          return;
        }
        controllerRef.current?.replaceImage(node, token);
      },
      [doc],
    ),
    folder: imageFolder,
    currentSlide: React.useCallback(() => selectedRef.current, []),
  });
  const deckHistory = useDeckHistory({
    editorState,
    controllerRef,
    flush: flushEditor,
    select: setSelectedId,
    resetKey: doc,
  });
  const onEditorState = deckHistory.onEditorState;
  const onState = React.useCallback(
    (state: EditorState) => {
      onEditorState(state);
      setEditorState(state);
    },
    [onEditorState],
  );
  const selectedIndex = selected ? slides.findIndex((s) => s.id === selected.id) : -1;
  // レイアウトの一覧の印。選んだ直後は選んだものに付ける。組み直しは図表・表をそのまま持ち越すので、
  // HTML からの推定（layoutOf）では 表と内訳表・白紙と見出しと箇条書き などを見分けられない。
  // 選んだ後の HTML の推定が変わらない間だけ、選んだものを優先する（取り消し・編集で形が変われば推定に戻る）。
  const [picked, setPicked] = React.useState<{
    id: string;
    layout: string;
    /// 組み直す直前と直後の HTML（届くまでは undefined で、選んだものを印にする）。
    result?: { before: string; after: string };
    /// 取り消し・編集で、組み直した形から離れた（印は推定に戻す。やり直しで直後の HTML に戻れば選んだものに戻る）。
    left?: boolean;
  } | null>(null);
  // 選んだ直後には、選ぶ前の編集・組み直しの保存が届くことがある。HTML が変わっただけでは今回の結果と
  // みなさず、砂箱が添えたレイアウトで見分ける。
  const onRelaidOut = React.useCallback(
    (change: { slideId: string; layout: string; before: string; after: string }) =>
      setPicked((p) =>
        p && !p.result && p.id === change.slideId && p.layout === change.layout
          ? { ...p, result: { before: change.before, after: change.after } }
          : p,
      ),
    [],
  );
  const detectedLayout = selected ? layoutOf(selected.html) : null;
  if (picked?.result && selected?.id === picked.id) {
    const { before, after } = picked.result;
    // 組み直しても HTML が変わらないことがある（直前と直後が同じ）ので、直後と同じかを先に見る。
    const left =
      selected.html !== after &&
      (picked.left || selected.html === before || detectedLayout !== layoutOf(after));
    if (left !== (picked.left ?? false)) setPicked({ ...picked, left });
  }
  const currentLayout = picked && selected?.id === picked.id && !picked.left ? picked.layout : detectedLayout;

  const canEdit = editable && !editorUnavailable;
  const editing = canEdit && (!narrowTouch || forceEdit);
  // 画像ファイルをキャンバスの外（一覧・ツールバーなど）へ落としても、表示中のスライドに入れる
  // （受けないとブラウザがタブでファイルを開き、編集画面から離れてしまう）。キャンバスの中は砂箱が受ける。
  const uploadDropped = imageInsert.uploadDropped;
  React.useEffect(() => {
    if (!editing) return;
    const carries = (e: DragEvent) => {
      const types = Array.from(e.dataTransfer?.types ?? []);
      return types.includes("Files") && !types.includes(CANVAS_DRAG_TYPE);
    };
    const over = (e: DragEvent) => {
      if (!carries(e) || e.defaultPrevented) return;
      e.preventDefault();
      if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
    };
    const drop = (e: DragEvent) => {
      if (!carries(e) || e.defaultPrevented) return;
      e.preventDefault();
      const files = Array.from(e.dataTransfer?.files ?? []).slice(0, 5);
      for (const f of files) void uploadDropped(f, f.name);
    };
    window.addEventListener("dragover", over);
    window.addEventListener("drop", drop);
    return () => {
      window.removeEventListener("dragover", over);
      window.removeEventListener("drop", drop);
    };
  }, [editing, uploadDropped]);

  // PDF の書き出し: 編集中の文字を確定させてから、Yjs の最新を砂箱へ送って印刷ダイアログを開く。
  const printSource = React.useRef({ theme, chrome, name, flushEditor });
  React.useLayoutEffect(() => {
    printSource.current = { theme, chrome, name, flushEditor };
  });
  React.useEffect(() => {
    if (!printing) return;
    const src = printSource.current;
    const abort = new AbortController();
    src
      .flushEditor()
      .then(() =>
        printDeck(
          readSlidesForExport(doc),
          src.name,
          src.theme.id,
          { footer: src.chrome.footer ?? null, pageNumbers: src.chrome.pageNumbers },
          abort.signal,
        ),
      )
      .catch((e: unknown) => {
        if (abort.signal.aborted || (e instanceof DOMException && e.name === "AbortError")) return;
        toast({
          variant: "destructive",
          title: "PDF を書き出せませんでした",
          description: e instanceof Error ? e.message : String(e),
        });
      })
      .finally(() => {
        if (!abort.signal.aborted) onPrintingChange?.(false);
      });
    // 開く前に画面を離れたら取りやめる。
    return () => abort.abort();
  }, [printing, doc, onPrintingChange]);

  // 発表を始めたら、エディタで書きかけの文字を確定させる（発表の画面は Yjs の最新を映す）。
  React.useEffect(() => {
    if (presenting) void flushEditor();
  }, [presenting, flushEditor]);

  // スライドが無いのにプレゼンを開いた場合は閉じる（空表示で固まらない）。
  React.useEffect(() => {
    if (slides.length === 0 && presenting) onPresentingChange(false);
  }, [slides.length, presenting, onPresentingChange]);

  const go = React.useCallback(
    (delta: number) => {
      const next = slides[selectedIndex + delta];
      if (next) setSelectedId(next.id);
    },
    [slides, selectedIndex],
  );

  // ⌘Z・⇧⌘Z（⌃Y）: 一覧・ツールバーなど入力欄の外では、エディタとデッキの操作の履歴で戻す
  // （キャンバスの中の ⌘Z は砂箱から届く）。入力欄・ダイアログ・メニューの中はそれぞれに任せる。
  const historyKeys = React.useRef(deckHistory);
  historyKeys.current = deckHistory;
  React.useEffect(() => {
    if (presenting || !editing) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || !(e.metaKey || e.ctrlKey) || e.altKey) return;
      // ラテン文字以外の配列でも効くよう、物理キーでも見る。
      const z = e.key.toLowerCase() === "z" || e.code === "KeyZ";
      const y = e.key.toLowerCase() === "y" || e.code === "KeyY";
      const redo = (z && e.shiftKey) || (y && e.ctrlKey && !e.shiftKey);
      if (!z && !redo) return;
      // スライドの一覧（listbox）の上では戻す。ほかの入力欄・一覧・ダイアログ・メニューはそれぞれに任せる。
      const t = e.target;
      const inStrip = t instanceof HTMLElement && t.closest('[data-testid="slide-filmstrip"]') !== null;
      if (!inStrip && isTypingTarget(t)) return;
      e.preventDefault();
      if (redo) historyKeys.current.redo();
      else historyKeys.current.undo();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [editing, presenting]);

  // エディタが外れたら（スライドが 0 枚・閲覧に切り替えた）、前のエディタの状態を捨てる（押しても何も
  // 起きない「元に戻す」を出さない・古い履歴の位置で戻す先を決めない）。
  const hostShown = editing && slides.length > 0;
  const resetEditor = deckHistory.resetEditor;
  React.useEffect(() => {
    if (hostShown) return;
    resetEditor();
    setEditorState(null);
    setPicked(null);
  }, [hostShown, resetEditor]);

  // 作業面のキー操作: 閲覧中は ←/→、編集中も PageUp/PageDown でスライドを送る。
  React.useEffect(() => {
    if (presenting) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || isTypingTarget(e.target)) return;
      const back = e.key === "PageUp" || (!editing && e.key === "ArrowLeft");
      const fwd = e.key === "PageDown" || (!editing && e.key === "ArrowRight");
      if (back || fwd) {
        e.preventDefault();
        go(back ? -1 : 1);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [editing, go, presenting]);

  const slideBg = selected ? (safeBackground(selected.bg) ?? null) : null;
  // ツールバーの背景の見本は、いま見えている地（色面ならグラデーション）を映す。
  const bgSwatch = slideBg ?? (selected ? slideSurface(selected.html, theme) : theme.bg);

  if (slides.length === 0 && !editing) {
    return (
      <EmptyState
        title="スライドがありません"
        description="このドキュメントにはまだスライドがありません。"
        className="m-4"
      />
    );
  }

  return (
    // スマホは全体を 1 本の縦スクロールにする（アシスタントのシートで高さが縮んでも、
    // スライドが潰れずにスクロールで見られる）。ストリップは余白があれば下端に寄せる。
    // 作業面の幅（アシスタントを開くと細くなる）で、フィルムストリップを細い形に切り替える（@container/slides）。
    // コンテナは fixed の子孫の基準にもなるため、全面に出す発表画面はコンテナの外に置く。
    <>
      <div className="@container/slides flex h-full min-h-0 max-md:flex-col max-md:overflow-y-auto max-md:overscroll-y-contain">
        <SlideFilmstrip
          doc={doc}
          slides={slides}
          selectedId={selected?.id ?? null}
          onSelect={setSelectedId}
          editable={editing}
          theme={theme}
          chrome={chrome}
          onFlush={flushEditor}
          onStep={deckHistory.record}
          onUndoStep={deckHistory.undoStep}
        />

        {/* 作業面 */}
        <div className="flex min-h-0 min-w-0 flex-1 flex-col max-md:flex-none">
          {editorUnavailable ? (
            <p className="px-4 pt-3 text-xs text-muted-foreground">
              エディタバンドルが未配備のため閲覧表示です（管理者に確認してください）
            </p>
          ) : null}
          {canEdit && narrowTouch ? (
            <div className="flex items-center gap-2 px-4 pt-2 text-[13px] text-muted-foreground">
              <span className="min-w-0 flex-1">
                {forceEdit ? "編集中（細かい操作は PC が向いています）" : "この画面幅では閲覧のみです"}
              </span>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-9 shrink-0 gap-1.5"
                onClick={() => setForceEdit((v) => !v)}
                data-testid="slide-force-edit"
              >
                {forceEdit ? <Eye aria-hidden /> : <Pencil aria-hidden />}
                {forceEdit ? "閲覧に戻す" : "それでも編集する"}
              </Button>
            </div>
          ) : null}

          {editing ? (
            <SlideToolbar
              state={editorState}
              dismiss={canvasDismiss}
              controller={controllerRef}
              theme={theme}
              onThemeChange={(id) => deckHistory.record(setDeckThemeStep(doc, id))}
              chrome={chrome}
              onChromeChange={(patch) => {
                if (patch.footer !== undefined) deckHistory.record(setDeckFooterStep(doc, patch.footer));
                if (patch.pageNumbers !== undefined) deckHistory.record(setDeckPageNumbersStep(doc, patch.pageNumbers));
              }}
              undoRedo={{ canUndo: deckHistory.canUndo, canRedo: deckHistory.canRedo, undo: deckHistory.undo, redo: deckHistory.redo }}
              bgSwatch={bgSwatch}
              slideBg={slideBg}
              onSlideBgChange={(color) => selected && deckHistory.record(setSlideBackgroundStep(doc, selected.id, color))}
              hasSlide={Boolean(selected)}
              currentLayout={currentLayout}
              onRelayout={(layout) => selected && setPicked({ id: selected.id, layout })}
              image={{
                fromDrive: () => imageInsert.pickFromDrive(),
                fromComputer: () => imageInsert.pickFromComputer(),
                replaceFromDrive: (target) => {
                  const token = controllerRef.current?.pinImage();
                  if (token) imageInsert.pickFromDrive({ kind: "replace", target, token });
                },
                replaceFromComputer: (target) => {
                  const token = controllerRef.current?.pinImage();
                  if (token) imageInsert.pickFromComputer({ kind: "replace", target, token });
                },
                fillFromDrive: () => {
                  const token = controllerRef.current?.pinSlot();
                  if (token) imageInsert.pickFromDrive({ kind: "slot", token });
                },
                fillFromComputer: () => {
                  const token = controllerRef.current?.pinSlot();
                  if (token) imageInsert.pickFromComputer({ kind: "slot", token });
                },
                busy: imageInsert.uploading,
              }}
            />
          ) : null}
          {imageInsert.elements}

          <div
            className={cn(
              "relative min-h-0 flex-1 bg-muted/60",
              "max-md:flex-none",
              editing ? "max-md:h-[min(60dvh,26rem)]" : "max-md:aspect-video max-md:bg-transparent",
            )}
          >
            {editing && slides.length === 0 ? (
              <div className="flex h-full flex-col items-center justify-center gap-4 overflow-y-auto p-6">
                <div className="text-center text-base font-medium">最初のスライドを追加</div>
                <div className="w-full max-w-xl">
                  <LayoutGallery
                    theme={theme}
                    onPick={(l) => {
                      const { id, step } = addSlideStep(doc, null, l.html, null);
                      deckHistory.record(step);
                      setSelectedId(id);
                    }}
                  />
                </div>
              </div>
            ) : editing ? (
              <SlideEditorHost
                doc={doc}
                slideId={selected?.id ?? null}
                themeId={theme.id}
                chrome={{ ...chrome, page: selectedIndex + 1 }}
                onUnavailable={() => setEditorUnavailable(true)}
                onSelection={onSelectionChange}
                onState={onState}
                onHistory={(op) => (op === "undo" ? deckHistory.undo() : deckHistory.redo())}
                onRelaidOut={onRelaidOut}
                onCanvasDismiss={() => setCanvasDismiss((n) => n + 1)}
                onImageFile={(file, name, place) => void imageInsert.uploadDropped(file, name, place)}
                onPickImage={(slot) => imageInsert.pickForSlot(slot)}
                onCanvasPage={go}
                controllerRef={controllerRef}
              />
            ) : (
              <div ref={setViewerEl} className="absolute inset-0 flex items-center justify-center max-md:static max-md:h-full">
                {selected && fitWidth > 0 ? (
                  <div style={{ width: fitWidth }}>
                    <SlideFrame
                      slide={selected}
                      theme={theme}
                      chrome={{ ...chrome, page: selectedIndex + 1 }}
                      title={`スライド ${selectedIndex + 1}`}
                      className="rounded-md border-black/[0.06] shadow-[0_0_0_1px_rgba(15,23,42,0.04),0_12px_32px_-8px_rgba(15,23,42,0.18)]"
                    />
                  </div>
                ) : null}
              </div>
            )}
          </div>

          {/* スマホ（閲覧）: ストリップを指で送らなくても前後へ移れるように。閲覧の次にすることは
              見せること（発表）なので、⋯ を開かなくても始められるよう右端に置く。送りは中央のまま、
              両脇を同じ幅の列にして重ならないようにする（幅の狭い端末では文字を畳んでアイコンだけにする）。 */}
          {!editing ? (
            <div className="grid grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] items-center px-2 py-1 md:hidden">
              <span aria-hidden />
              <div className="flex items-center gap-3">
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  className="size-11"
                  disabled={selectedIndex <= 0}
                  onClick={() => go(-1)}
                  aria-label="前のスライド"
                >
                  <ChevronLeft className="size-5" aria-hidden />
                </Button>
                <span className="min-w-14 text-center text-sm tabular-nums text-muted-foreground">
                  {selectedIndex + 1} / {slides.length}
                </span>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  className="size-11"
                  disabled={selectedIndex >= slides.length - 1}
                  onClick={() => go(1)}
                  aria-label="次のスライド"
                >
                  <ChevronRight className="size-5" aria-hidden />
                </Button>
              </div>
              {slides.length > 0 ? (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-11 min-w-11 gap-1.5 justify-self-end px-3 text-foreground/80 max-[389.98px]:px-0"
                  onClick={() => onPresentingChange(true)}
                  data-testid="slide-present-mobile"
                >
                  <Play className="size-4 fill-current" aria-hidden />
                  <span className="max-[389.98px]:sr-only">プレゼン</span>
                </Button>
              ) : null}
            </div>
          ) : null}

          {/* はみ出した分は閲覧・発表・pptx のどれでも切れて見えないので、編集中に知らせる。 */}
          {editing && selected && editorState?.overflow ? (
            <div
              role="status"
              className="flex shrink-0 items-center gap-2 border-t border-amber-200 bg-amber-50 px-4 py-2 text-[13px] text-amber-900 dark:border-amber-900/60 dark:bg-amber-950/40 dark:text-amber-200"
              data-testid="slide-overflow-warning"
            >
              <TriangleAlert className="size-4 shrink-0" aria-hidden />
              <span>
                <span className="font-medium">スライドの外にはみ出しています。</span>
                はみ出した部分は発表や書き出しで切れるので、文を削るかスライドを分けてください。
              </span>
            </div>
          ) : null}

          {selected && (editing || selected.notes.trim()) ? (
            <SpeakerNotes doc={doc} slideId={selected.id} notes={selected.notes} editable={editing} />
          ) : null}
        </div>
      </div>

      {presenting && slides.length > 0 ? (
        <PresentMode
          slides={slides}
          theme={theme}
          chrome={chrome}
          title={name}
          initialIndex={Math.max(selectedIndex, 0)}
          onClose={(index) => {
            const s = slides[index];
            if (s) setSelectedId(s.id);
            onPresentingChange(false);
          }}
        />
      ) : null}
      {exporting ? (
        <ExportDialog
          doc={doc}
          name={name}
          themeId={theme.id}
          open={exporting}
          onClose={() => onExportingChange(false)}
          prepare={flushEditor}
        />
      ) : null}
    </>
  );
}

