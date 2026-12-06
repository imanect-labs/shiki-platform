"use client";

/// PDF の書き出し（親側・design §4.8.3）。
///
/// 印刷文書の組み立てと描画・印刷はスライド砂箱（apps オリジン・builtin バンドル）で行う。本文は生 HTML
/// なので、アプリオリジンでは描画しない（PIT-40 の配置原則・pptx の計測と同じ）。本モジュールは隠し iframe を
/// 一時マウントしてスライドを送り、印刷ダイアログが閉じたら片付ける。保存先に「PDF に保存」を選べば、
/// 文字が選べるベクタの PDF になる（サーバ側の変換は持たない）。

import { EditorBridge } from "@/components/slides/editor-bridge";
import { b1Origin } from "@/lib/miniapp-b1-api";
import type { SlideData } from "@/lib/slides-api";
import { withDriveImages } from "@/lib/slides/drive-images";

/// 印刷ダイアログが開くまでの上限（大きいデッキの組み立て・画像の読み込みを含む）。
const OPEN_TIMEOUT_MS = 60_000;

/// 開いている印刷（続けて押されたら前のものを片付ける）。
let active: { cancel: () => void } | null = null;

/// 印刷ダイアログを開く。開いたら解決する（以後の片付けは閉じた時に自分で行う）。
/// `signal` で開く前に取りやめられる（画面を離れた等）。
export function printDeck(
  slides: SlideData[],
  title: string,
  themeId: string,
  chrome: { footer: string | null; pageNumbers: boolean },
  signal?: AbortSignal,
): Promise<void> {
  active?.cancel();
  return new Promise((resolve, reject) => {
    // 確定待ちの間に画面を離れていたら始めない（abort は済んでいて、後から付けたリスナーには届かない）。
    if (signal?.aborted) {
      reject(new DOMException("取りやめました", "AbortError"));
      return;
    }
    if (slides.length === 0) {
      reject(new Error("書き出すスライドがありません"));
      return;
    }
    const prepared = withDriveImages(slides);
    const iframe = document.createElement("iframe");
    // 印刷ダイアログは iframe の中から開くので allow-modals が要る（入れ子の印刷文書にも引き継がれる）。
    iframe.setAttribute("sandbox", "allow-scripts allow-same-origin allow-modals");
    iframe.setAttribute("aria-hidden", "true");
    iframe.setAttribute("data-testid", "slide-print-frame");
    iframe.tabIndex = -1;
    iframe.title = "PDF の書き出し";
    iframe.style.cssText = "position:fixed;left:-99999px;top:0;width:1400px;height:900px;border:0;";
    // 印刷ダイアログを閉じた後、フォーカスを元の場所へ戻す（iframe を消すと body に落ちる）。開いた時点で
    // 控える（押したメニューは閉じてフォーカスを開いたボタンへ戻し終えている）。
    let focused: HTMLElement | null = null;
    let bridge: EditorBridge | null = null;
    let opened = false;
    let settled = false;

    const remove = () => {
      window.clearTimeout(timer);
      signal?.removeEventListener("abort", abort);
      bridge?.close();
      iframe.remove();
      if (active === entry) active = null;
    };
    const fail = (e: Error) => {
      remove();
      if (!settled) {
        settled = true;
        reject(e);
      }
    };
    const entry = { cancel: () => fail(new DOMException("取りやめました", "AbortError")) };
    // 開く前に画面を離れたら取りやめる（開いた後は、閉じた時に片付く）。
    const abort = () => {
      if (!opened) entry.cancel();
    };
    const timer = window.setTimeout(() => {
      if (!opened) fail(new Error("印刷の準備がタイムアウトしました"));
    }, OPEN_TIMEOUT_MS);
    signal?.addEventListener("abort", abort, { once: true });
    active = entry;

    iframe.addEventListener("load", () => {
      bridge = new EditorBridge(iframe, (msg) => {
        switch (msg.type) {
          case "ready":
            // 画像（ドライブ参照）は閲覧者本人の権限で読んで差し込んでから送る。
            void prepared.then(
              (withImages) => bridge?.send({ type: "print:run", slides: withImages, title, themeId, chrome }),
              () => fail(new Error("画像を読み込めませんでした")),
            );
            break;
          case "print:open":
            opened = true;
            if (document.activeElement instanceof HTMLElement && document.activeElement !== iframe) {
              focused = document.activeElement;
            }
            window.clearTimeout(timer);
            if (!settled) {
              settled = true;
              resolve();
            }
            break;
          case "print:done":
            remove();
            if (focused?.isConnected && document.activeElement === document.body) focused.focus();
            break;
          case "print:error":
            fail(new Error(msg.message));
            break;
          default:
        }
      });
    });
    document.body.appendChild(iframe);
    iframe.src = `${b1Origin()}/builtin/slide-editor`;
  });
}
