"use client";

/// GrapesJS 砂箱エディタのホスト（Task 11.2・design §4.8.3）。
///
/// - エディタは apps オリジン（アプリ本体と別オリジン）の iframe（PIT-40 第4層）。
///   認証情報は渡さない。Yjs doc・CollabProvider は本コンポーネント（アプリオリジン）が保持する。
/// - エディタからの `slide:changed` を Yjs へ**単一スプライス差分**で適用（origin=grapes-local）。
/// - リモート（他ユーザー/AI）の変更は origin タグで見分け、表示中スライドなら再ロードする。
/// - ツールバー（slide-toolbar.tsx）の操作は [`EditorController`] 経由でコマンドとして送り、
///   砂箱が返す書式状態（`state`）を `onState` で上へ渡す。
/// - バンドル未配備（/builtin 404）は ready が来ないことで検出し、閲覧フォールバックする。

import { Loader2 } from "lucide-react";
import * as React from "react";
import * as Y from "yjs";

import {
  EditorBridge,
  type EditorCommand,
  type EditorState,
  type FormatName,
  type HostMessage,
  type ImagePlace,
  type MilestoneState,
  type TableOp,
  type TextKind,
} from "@/components/slides/editor-bridge";
import { b1Origin } from "@/lib/miniapp-b1-api";
import type { ChartData, ChartRow } from "@/lib/slides/chart-data";
import { LOCAL_ORIGIN, readSlideHtml } from "@/lib/slides-doc";
import { updateSlideHtml } from "@/lib/slides-doc";
import { safeBackground, type SlideChrome } from "@/lib/slides/design";
import { DRIVE_IMAGE_ATTR, driveImageIds, stripDriveImageSrc, useDriveImages } from "@/lib/slides/drive-images";

/// ready 待ちのタイムアウト（未配備検出）。
const READY_TIMEOUT_MS = 8_000;
/// 表示中のスライドで読む画像の数の上限（砂箱が覚えておく数と同じ）。
const MAX_SLIDE_IMAGES = 64;

/// ツールバーから砂箱エディタを操作する口。
export interface EditorController {
  command: (name: EditorCommand) => void;
  insert: (block: string) => void;
  /// ドライブの画像（ファイルの id）を選択位置に入れる。
  insertImage: (node: string, alt: string, place?: ImagePlace) => void;
  /// いま選んでいる空の画像の枠を覚えさせ、その合札を返す（`insertImage` に `slot` で渡すとその枠に入る）。
  pinSlot: () => string;
  /// 選んでいる画像の代替テキストを書き換える。
  imageAlt: (alt: string) => void;
  /// 選んでいる画像を別のファイルに差し替える（画像を選んでいなければ、選択位置に入れる）。
  /// いま選んでいる画像を差し替えの対象として覚えさせ、その合札を返す。
  pinImage: () => string;
  /// `pinImage` で覚えさせた画像を `node` に差し替える（その画像がもう無ければ何もしない）。
  replaceImage: (node: string, token: string) => void;
  /// 表示中のスライドを、中身を保ったまま別のレイアウトに組み直す。
  relayout: (layout: string) => void;
  format: (name: FormatName) => void;
  style: (prop: "font-size" | "color" | "text-align" | "background-color", value: string | null) => void;
  textKind: (tag: TextKind) => void;
  /// 図の値（棒の長さ・工程表の帯の開始/期間）を変える。
  figure: (change: { bar?: number; from?: number; span?: number }) => void;
  /// グラフの棒の長さを各列の数値の比に合わせる。
  fitFigure: () => void;
  /// 選択中のタイムラインの節目の印（済み・いま・予定）を付け替える。
  milestone: (state: MilestoneState) => void;
  /// 選択中のグラフを、データシートの行どおりに組み直す。
  chartData: (rows: ChartRow[], base: ChartData) => void;
  /// 選択中のセルの位置で、表の行・列を足す・消す。
  table: (op: TableOp) => void;
  /// 編集中（RTE 未確定）の内容を確定して Yjs へ書き込み終えるまで待つ（複製・削除の前）。
  /// `keepSelection` は選択を外さずに保存待ちの本文だけを送る（元に戻す前）。
  flush: (opts?: { keepSelection?: boolean }) => Promise<void>;
}

/// flush の応答（slide:changed）を待つ上限。砂箱が応えなくても操作は止めない。
const FLUSH_TIMEOUT_MS = 400;

/// スライドの背景色（bg JSON 文字列の color）を読む。
function readSlideBg(doc: Y.Doc, id: string): string | null {
  for (const entry of doc.getArray("slides")) {
    if (!(entry instanceof Y.Map) || entry.get("id") !== id) continue;
    const raw = entry.get("bg");
    if (typeof raw !== "string") return null;
    try {
      return safeBackground(JSON.parse(raw) as Record<string, unknown>) ?? null;
    } catch {
      return null;
    }
  }
  return null;
}

function chromeMessage(chrome: SlideChrome): HostMessage {
  return { type: "deck:chrome", page: chrome.page, footer: chrome.footer ?? null, pageNumbers: chrome.pageNumbers };
}

export function SlideEditorHost({
  doc,
  slideId,
  themeId,
  chrome,
  onUnavailable,
  onSelection,
  onState,
  onCanvasDismiss,
  onCanvasPage,
  onHistory,
  onRelaidOut,
  onImageFile,
  onPickImage,
  controllerRef,
}: {
  doc: Y.Doc;
  /// 編集対象のスライド id（フィルムストリップの選択・null はデッキ空）。
  slideId: string | null;
  /// デッキのテーマ（キャンバスの描画 CSS に効く）。
  themeId: string;
  /// デッキの枠（キャンバスにもページ番号・フッターを出す）。
  chrome: SlideChrome;
  /// エディタバンドル未配備時に呼ぶ（親が閲覧フォールバックへ切り替える）。
  onUnavailable: () => void;
  /// キャンバスの要素選択の通知（選択→AI 指示・Task 11.10。null=選択解除）。
  onSelection?: (selection: { slideId: string; html: string } | null) => void;
  /// 選択・書式・元に戻すの状態（ツールバーの表示）。
  onState?: (state: EditorState) => void;
  /// キャンバスを押した・キャンバスで Escape を押した（iframe の中の操作は外側クリック・Escape として
  /// 届かない。開いているポップオーバーを閉じるのに使う）。
  onCanvasDismiss?: () => void;
  /// キャンバスで PageUp / PageDown を押した（前・次のスライドへ送る）。
  onCanvasPage?: (delta: -1 | 1) => void;
  /// キャンバスで ⌘Z / ⇧⌘Z を押した（デッキの操作と合わせて、どちらを戻すかは親が決める）。
  onHistory?: (op: "undo" | "redo") => void;
  /// レイアウトの組み直しが本文に入った。`before` は入る直前の本文、`after` は入った本文。
  onRelaidOut?: (change: { slideId: string; layout: string; before: string; after: string }) => void;
  /// キャンバスへ画像ファイルを貼り付けた・ドロップした（中身は未検証。受け手が確かめてから上げる）。
  /// `place` は砂箱が覚えた入れる位置・空の画像の枠の合札（insertImage にそのまま返す）。
  onImageFile?: (file: Blob, name: string, place: ImagePlace) => void;
  /// 空の画像の枠をダブルクリックした（画像を選ぶ入口を開く。`slot` はその枠の合札）。
  onPickImage?: (slot: string) => void;
  controllerRef?: React.MutableRefObject<EditorController | null>;
}) {
  const iframeRef = React.useRef<HTMLIFrameElement | null>(null);
  const bridgeRef = React.useRef<EditorBridge | null>(null);
  const [ready, setReady] = React.useState(false);
  // エディタに最後に渡した/エディタから最後に受けた HTML・背景（再ロード判定のエコー抑制）。
  const lastHtmlRef = React.useRef<Map<string, string>>(new Map());
  const lastBgRef = React.useRef<Map<string, string | null>>(new Map());
  const slideIdRef = React.useRef<string | null>(slideId);
  slideIdRef.current = slideId;
  const themeRef = React.useRef(themeId);
  themeRef.current = themeId;
  const chromeRef = React.useRef(chrome);
  chromeRef.current = chrome;
  // コールバックは ref 経由で最新を呼ぶ（ブリッジは doc ごとに 1 回だけ張る）。
  const onSelectionRef = React.useRef(onSelection);
  onSelectionRef.current = onSelection;
  const onStateRef = React.useRef(onState);
  onStateRef.current = onState;
  const onCanvasDismissRef = React.useRef(onCanvasDismiss);
  onCanvasDismissRef.current = onCanvasDismiss;
  const onCanvasPageRef = React.useRef(onCanvasPage);
  onCanvasPageRef.current = onCanvasPage;
  const onHistoryRef = React.useRef(onHistory);
  onHistoryRef.current = onHistory;
  const onRelaidOutRef = React.useRef(onRelaidOut);
  onRelaidOutRef.current = onRelaidOut;
  const onImageFileRef = React.useRef(onImageFile);
  onImageFileRef.current = onImageFile;
  const onPickImageRef = React.useRef(onPickImage);
  onPickImageRef.current = onPickImage;
  const onUnavailableRef = React.useRef(onUnavailable);
  onUnavailableRef.current = onUnavailable;

  const send = React.useCallback((msg: HostMessage) => bridgeRef.current?.send(msg), []);
  const flushWaitersRef = React.useRef<(() => void)[]>([]);
  // 表示中のスライドの画像の参照（画像の読み込みに使う。挿入したばかりの画像も足しておく）。
  // 参照だけの文字列にして持つ（中身が同じなら描き直さない・打鍵ごとの保存で再描画しない）。
  const [imageSource, setImageSource] = React.useState("");
  const images = useDriveImages(imageSource);
  const trackImages = React.useCallback((html: string) => {
    // 1 枚のスライドで読む画像は砂箱が覚えられる数まで（それを超える参照で読み込みを溢れさせない）。
    const ids = driveImageIds(html).slice(0, MAX_SLIDE_IMAGES);
    setImageSource(ids.map((id) => `<img ${DRIVE_IMAGE_ATTR}="${id}">`).join(""));
  }, []);
  const lastStateRef = React.useRef<string | null>(null);
  const settleFlushes = () => {
    const waiters = flushWaitersRef.current;
    flushWaitersRef.current = [];
    for (const done of waiters) done();
  };

  const loadCurrent = React.useCallback(() => {
    const bridge = bridgeRef.current;
    if (!bridge) return;
    const id = slideIdRef.current;
    if (!id) {
      bridge.send({ type: "deck:empty" });
      return;
    }
    const html = readSlideHtml(doc, id) ?? "";
    const bg = readSlideBg(doc, id);
    lastHtmlRef.current.set(id, html);
    lastBgRef.current.set(id, bg);
    trackImages(html);
    bridge.send({ type: "slide:load", id, html, editable: true, bg });
  }, [doc, trackImages]);

  // ブリッジの確立（iframe ロード後に port を移譲）。
  // src はリスナ登録**後**にここで設定する — マウント時に src を持たせると、キャッシュ命中や
  // 高速な 404 で load がリスナ登録前に発火し、ブリッジ未確立のまま固まるレースがある。
  React.useEffect(() => {
    const iframe = iframeRef.current;
    if (!iframe) return;
    let bridge: EditorBridge | null = null;
    let readyTimer: number | null = null;
    const onLoad = () => {
      bridge = new EditorBridge(iframe, (msg) => {
        switch (msg.type) {
          case "ready":
            if (readyTimer !== null) window.clearTimeout(readyTimer);
            bridge?.send({ type: "deck:theme", themeId: themeRef.current });
            bridge?.send(chromeMessage(chromeRef.current));
            setReady(true);
            loadCurrent();
            break;
          case "selection":
            onSelectionRef.current?.({ slideId: msg.id, html: msg.html });
            break;
          case "selection:clear":
            onSelectionRef.current?.(null);
            break;
          case "canvas:dismiss":
            onCanvasDismissRef.current?.();
            break;
          case "canvas:page":
            onCanvasPageRef.current?.(msg.delta);
            break;
          case "history":
            onHistoryRef.current?.(msg.op);
            break;
          case "state": {
            // 砂箱は編集中に数十 ms ごとに状態を送る。中身が同じなら親を描き直させない。
            const key = JSON.stringify(msg.state);
            if (key === lastStateRef.current) break;
            lastStateRef.current = key;
            onStateRef.current?.(msg.state);
            break;
          }
          case "slide:changed": {
            // スライド切替時は「前のスライドの確定分」が選択変更後に届く（正当）。
            // 実在しない id への書き込みは updateSlideHtml が no-op（fail-closed）。
            const before = readSlideHtml(doc, msg.id);
            if (before === null) return;
            // 画像に差し込んだ data URL は保存しない（砂箱も外して送るが、ここでも外す）。
            const html = stripDriveImageSrc(msg.html);
            lastHtmlRef.current.set(msg.id, html);
            updateSlideHtml(doc, msg.id, html);
            if (msg.relayout) {
              onRelaidOutRef.current?.({ slideId: msg.id, layout: msg.relayout, before, after: html });
            }
            if (msg.id === slideIdRef.current) trackImages(html);
            settleFlushes();
            break;
          }
          case "image:file":
            onImageFileRef.current?.(msg.file, msg.name, { at: msg.at, slot: msg.slot });
            break;
          case "image:pick":
            onPickImageRef.current?.(msg.slot);
            break;
          case "flushed":
            // 変更が無く slide:changed が来なかった flush も、タイムアウトを待たずに終える。
            settleFlushes();
            break;
          default:
        }
      });
      bridgeRef.current = bridge;
      readyTimer = window.setTimeout(() => {
        // ready が来ない＝バンドル未配備 or 読み込み失敗（fail-closed で閲覧へ）。
        onUnavailableRef.current();
      }, READY_TIMEOUT_MS);
    };
    iframe.addEventListener("load", onLoad);
    iframe.src = `${b1Origin()}/builtin/slide-editor`;
    return () => {
      iframe.removeEventListener("load", onLoad);
      if (readyTimer !== null) window.clearTimeout(readyTimer);
      bridge?.close();
      bridgeRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [doc]);

  // 選択スライドの切替 → エディタへロード。
  React.useEffect(() => {
    if (ready) loadCurrent();
  }, [ready, slideId, loadCurrent]);

  // 画像を読み終えたら（読めなかったら代わりの印を）キャンバスへ渡す。
  React.useEffect(() => {
    if (ready && images.size > 0) send({ type: "images", images: Object.fromEntries(images) });
  }, [ready, images, send]);

  // テーマの変更 → キャンバスの描画 CSS を差し替える。
  React.useEffect(() => {
    if (ready) send({ type: "deck:theme", themeId });
  }, [ready, themeId, send]);

  // 枠（ページ番号・フッター）の変更 → キャンバスの枠を描き直す。
  React.useEffect(() => {
    if (ready) send(chromeMessage({ page: chrome.page, footer: chrome.footer, pageNumbers: chrome.pageNumbers }));
  }, [ready, chrome.page, chrome.footer, chrome.pageNumbers, send]);

  // リモート変更（他ユーザー/AI/インポート）と背景の変更の反映。自分の本文書き込み
  // （grapes-local の html）は再ロードしない。
  React.useEffect(() => {
    const array = doc.getArray("slides");
    const onDeep = (_events: unknown, txn: Y.Transaction) => {
      const id = slideIdRef.current;
      if (!id || !ready) return;
      const bg = readSlideBg(doc, id);
      if (lastBgRef.current.get(id) !== bg) {
        lastBgRef.current.set(id, bg);
        send({ type: "slide:bg", id, bg });
      }
      if (txn.origin === LOCAL_ORIGIN) return;
      const current = readSlideHtml(doc, id);
      if (current === null) return;
      if (lastHtmlRef.current.get(id) !== current) loadCurrent();
    };
    array.observeDeep(onDeep);
    return () => array.unobserveDeep(onDeep);
  }, [doc, ready, loadCurrent, send]);

  // ツールバー向けの操作口。
  React.useEffect(() => {
    if (!controllerRef) return;
    controllerRef.current = {
      command: (name) => send({ type: "cmd", name }),
      insert: (block) => send({ type: "insert", block }),
      insertImage: (node, alt, place) => {
        // 挿入した画像はすぐ読み始める（保存が届く前にキャンバスへ出す）。
        setImageSource((h) => `${h}<img ${DRIVE_IMAGE_ATTR}="${node}">`);
        const { at, slot } = place ?? {};
        send({ type: "insert:image", node, alt, ...(at ? { at } : {}), ...(slot ? { slot } : {}) });
      },
      pinSlot: () => {
        const token = crypto.randomUUID();
        send({ type: "slot:pin", token });
        return token;
      },
      imageAlt: (alt) => send({ type: "image:alt", alt }),
      pinImage: () => {
        const token = crypto.randomUUID();
        send({ type: "image:pin", token });
        return token;
      },
      replaceImage: (node, token) => {
        setImageSource((h) => `${h}<img ${DRIVE_IMAGE_ATTR}="${node}">`);
        send({ type: "image:replace", node, token });
      },
      relayout: (layout) => send({ type: "relayout", layout }),
      format: (name) => send({ type: "format", name }),
      style: (prop, value) => send({ type: "style", prop, value }),
      textKind: (tag) => send({ type: "text-kind", tag }),
      figure: (change) => send({ type: "figure", ...change }),
      fitFigure: () => send({ type: "figure:fit" }),
      milestone: (state) => send({ type: "figure:milestone", state }),
      chartData: (rows, base) => send({ type: "figure:data", rows, base }),
      table: (op) => send({ type: "table", op }),
      flush: (opts) =>
        new Promise<void>((resolve) => {
          if (!bridgeRef.current || !ready) return resolve();
          flushWaitersRef.current.push(resolve);
          window.setTimeout(resolve, FLUSH_TIMEOUT_MS);
          send({ type: "flush", keepSelection: opts?.keepSelection });
        }),
    };
    return () => {
      controllerRef.current = null;
    };
  }, [controllerRef, send, ready]);

  return (
    <div className="relative h-full min-h-0 w-full overflow-hidden">
      {!ready ? (
        <div className="absolute inset-0 z-10 flex items-center justify-center gap-2 text-sm text-muted-foreground">
          <Loader2 className="size-4 animate-spin" aria-hidden />
          エディタを読み込んでいます…
        </div>
      ) : null}
      <iframe
        ref={iframeRef}
        title="スライドエディタ"
        // allow-same-origin は **apps オリジン（アプリ本体とは別オリジン）に対して**であり、
        // アプリの DOM/cookie には同一オリジンポリシーで到達できない。GrapesJS が自身の
        // キャンバス iframe に触るために必要（opaque origin では contentDocument が null）。
        // 通信は配信側 CSP（default-src 'none'）で全遮断（PIT-40 第4層・builtin.rs 参照）。
        sandbox="allow-scripts allow-same-origin"
        // 親がダークでも枠の外（キャンバスの余白）を透かす。iframe 要素と中の文書の color-scheme が
        // 違うとブラウザは不透明な地（白）を敷くため、砂箱の文書（既定 normal）に合わせる。
        className={`h-full w-full border-0 [color-scheme:normal] transition-opacity duration-200 ${ready ? "opacity-100" : "opacity-0"}`}
        data-testid="slide-editor-frame"
      />
    </div>
  );
}
