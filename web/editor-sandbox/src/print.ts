/// PDF の書き出し（砂箱側・design §4.8.3）。
///
/// 全スライドを 1 枚 = 1 ページの印刷文書に組み、この砂箱（apps オリジン）の中の iframe で印刷ダイアログを
/// 開く。印刷文書の iframe には scripts を与えない（`allow-same-origin` は読み込み完了を待って印刷を呼ぶため。
/// 同じオリジンでもここは apps オリジンで、アプリの DOM・cookie には届かない）。

import { deckPrintDoc, type PrintSlide } from "../../src/lib/slides/print";
import { SLIDE_CSP, SLIDE_HEIGHT, SLIDE_WIDTH, type SlideChrome, type SlideTheme } from "../../src/lib/slides/design";

/// 画像・書体の読み込みを待つ上限（壊れた画像で印刷が始まらないことを避ける）。
const READY_TIMEOUT_MS = 10_000;

/// 画像と書体の読み込みを待つ（上限あり・失敗した画像は待たない）。
async function whenReady(doc: Document): Promise<void> {
  const images = Array.from(doc.images, (img) => img.decode().catch(() => undefined));
  const loaded = Promise.all([doc.fonts.ready, ...images]).then(() => undefined);
  await Promise.race([loaded, new Promise<void>((r) => window.setTimeout(r, READY_TIMEOUT_MS))]);
}

/// 印刷ダイアログを開き、閉じられたら解決する。開く直前に `onOpen` を呼ぶ。
export async function printDeck(
  slides: PrintSlide[],
  title: string,
  theme: SlideTheme,
  sanitize: (html: string) => string,
  chrome: Omit<SlideChrome, "page">,
  onOpen: () => void,
): Promise<void> {
  if (slides.length === 0) throw new Error("書き出すスライドがありません");
  const html = deckPrintDoc(slides, theme, chrome, title, sanitize, SLIDE_CSP);
  const iframe = document.createElement("iframe");
  iframe.setAttribute("sandbox", "allow-same-origin allow-modals");
  iframe.title = title;
  iframe.style.cssText = `position:fixed;left:0;top:0;width:${SLIDE_WIDTH}px;height:${SLIDE_HEIGHT}px;border:0;`;
  try {
    await new Promise<void>((resolve) => {
      iframe.addEventListener("load", () => resolve(), { once: true });
      iframe.srcdoc = html;
      document.body.appendChild(iframe);
    });
    const win = iframe.contentWindow;
    const doc = iframe.contentDocument;
    if (!win || !doc) throw new Error("印刷の準備ができませんでした");
    await whenReady(doc);
    const closed = new Promise<void>((resolve) => win.addEventListener("afterprint", () => resolve(), { once: true }));
    onOpen();
    // フォーカスは移さない（操作の直後でない呼び出しでは権限ポリシーで拒まれる。印刷されるのは
    // print() を呼んだ文書）。
    win.print();
    await closed;
  } finally {
    iframe.remove();
  }
}
