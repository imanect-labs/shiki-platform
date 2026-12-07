"use client";

/// 発表者ビューを出す別ウィンドウ。発表画面と同じ React の木から portal で描く（状態を 1 つに保つ）。
///
/// - 開いたウィンドウには、このページのスタイル（link・style）と html/body のクラス（フォントの
///   変数など）を写す。
/// - 発表を終えたらウィンドウも閉じる。ページを離れたときも閉じる（中身が止まったまま残らないように）。
/// - ウィンドウが閉じられたら `onClosed` を呼ぶ（発表画面にノートを出し直さない。映している画面に
///   手元のメモが出ないように）。

import * as React from "react";

const NAME = "shiki-presenter";
const FEATURES = "popup,width=1120,height=720";

const STYLES = 'link[rel="stylesheet"], style';

/// 写したスタイル（元の要素 → 写し）。開き直したウィンドウでは作り直す。
type Copies = Map<Element, Element>;

/// ページのスタイルとクラスを、開いたウィンドウへ写す。写し直しでは差分だけを反映する（全部を
/// 入れ替えると読み込み直しの間に表示が崩れる）。
function copyDocument(from: Document, to: Document, copies: Copies) {
  to.documentElement.lang = from.documentElement.lang || "ja";
  to.documentElement.className = from.documentElement.className;
  to.documentElement.style.colorScheme = from.documentElement.style.colorScheme;
  to.body.className = from.body.className;
  to.body.style.margin = "0";
  const current = new Set(from.head.querySelectorAll(STYLES));
  for (const [original, copy] of copies) {
    if (!current.has(original)) {
      copy.remove();
      copies.delete(original);
    }
  }
  for (const original of current) {
    const copy = copies.get(original);
    if (!copy) {
      const made = original.cloneNode(true) as Element;
      to.head.appendChild(made);
      copies.set(original, made);
    } else if (original.tagName === "STYLE" && copy.textContent !== original.textContent) {
      copy.textContent = original.textContent;
    } else if (original.tagName === "LINK" && copy.getAttribute("href") !== original.getAttribute("href")) {
      copy.setAttribute("href", original.getAttribute("href") ?? "");
    }
  }
}

export function usePresenterWindow({ title, onClosed }: { title: string; onClosed: () => void }) {
  const [popup, setPopup] = React.useState<{ win: Window; root: HTMLElement; copies: Copies } | null>(null);
  const winRef = React.useRef<Window | null>(null);
  const onClosedRef = React.useRef(onClosed);
  onClosedRef.current = onClosed;

  const close = React.useCallback(() => {
    const win = winRef.current;
    winRef.current = null;
    setPopup(null);
    if (win && !win.closed) win.close();
  }, []);

  /// 開く（既に開いていれば前に出す）。ポップアップが止められたら false。
  const open = React.useCallback((): boolean => {
    const current = winRef.current;
    if (current && !current.closed) {
      current.focus();
      return true;
    }
    const win = window.open("", NAME, FEATURES);
    if (!win) return false;
    // 前の発表で開いたまま残っていた同名のウィンドウは、中身を空けて使い直す。
    win.document.body.replaceChildren();
    win.document.head.replaceChildren();
    win.document.title = title;
    const copies: Copies = new Map();
    copyDocument(document, win.document, copies);
    const root = win.document.createElement("div");
    win.document.body.appendChild(root);
    winRef.current = win;
    setPopup({ win, root, copies });
    // 手元の人が閉じた（ページの読み込み直しも含む）。
    win.addEventListener("pagehide", () => {
      if (winRef.current !== win) return;
      winRef.current = null;
      setPopup(null);
      onClosedRef.current();
    });
    win.focus();
    return true;
  }, [title]);

  // ページのスタイル・クラスが後から変わったら（読み込みの追加・テーマの切替・開発中の差し替え）写し直す。
  React.useEffect(() => {
    if (!popup) return;
    let frame = 0;
    const sync = () => {
      if (frame) return;
      frame = window.requestAnimationFrame(() => {
        frame = 0;
        if (!popup.win.closed) copyDocument(document, popup.win.document, popup.copies);
      });
    };
    const observer = new MutationObserver(sync);
    observer.observe(document.head, { childList: true, subtree: true, characterData: true, attributes: true });
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class", "style", "lang"] });
    observer.observe(document.body, { attributes: true, attributeFilter: ["class"] });
    return () => {
      observer.disconnect();
      if (frame) window.cancelAnimationFrame(frame);
    };
  }, [popup]);

  // 発表を終えたら閉じる。ページを離れるときも閉じる（React の片付けは走らない）。
  React.useEffect(() => {
    window.addEventListener("pagehide", close);
    return () => {
      window.removeEventListener("pagehide", close);
      close();
    };
  }, [close]);

  return { container: popup?.root ?? null, window: popup?.win ?? null, open, close };
}
