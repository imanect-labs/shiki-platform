"use client";

/// スライド 1 枚の安全な描画フレーム（Task 11.1・design §4.8.3・PIT-40 第2/3層）。
///
/// - **DOMPurify**（第2層）: 共同編集の WS 直伝搬はサーバの書込サニタイズを通らないため、
///   描画直前にクライアントでも必ずサニタイズする。
/// - **srcdoc ＋ `sandbox=""`**（第3層): scripts を含む全能力を拒否した opaque origin で
///   描画する。仮に上流 2 層をすり抜けても実行コンテキストが無い。
/// - 論理キャンバスは 1280×720（16:9）。コンテナ幅に合わせて transform で等倍縮尺する。
/// - 描画 CSS はデザインシステム（lib/slides/design.ts）の単一定義を使う（エディタ・pptx と同一）。

import createDOMPurify from "dompurify";
import * as React from "react";

import type { SlideData } from "@/lib/slides-api";
import {
  SLIDE_HEIGHT,
  SLIDE_PURIFY_CONFIG,
  SLIDE_WIDTH,
  resolveTheme,
  safeBackground,
  slideChromeCss,
  slideChromeHtml,
  slideCss,
  type SlideChrome,
  type SlideTheme,
} from "@/lib/slides/design";
import { cn } from "@/lib/utils";

export { SLIDE_HEIGHT, SLIDE_WIDTH };

const purify = typeof window !== "undefined" ? createDOMPurify(window) : null;

/// スライド本文のサニタイズ（PIT-40 第2層）。描画する直前に必ず通す。
export function sanitizeSlideHtml(html: string): string {
  if (!purify) return "";
  return purify.sanitize(html, SLIDE_PURIFY_CONFIG) as unknown as string;
}

/// スライドの描画文書に付ける CSP。サニタイズを抜けた参照があっても外へ取りに行かせない（サーバの
/// 許可と同じく画像は data: のみ。共同編集の WebSocket 経由の編集はサーバのサニタイザを通らない・PIT-40）。
export const SLIDE_CSP = "default-src 'none'; img-src data: blob:; style-src 'unsafe-inline'; font-src data:";

/// srcdoc の全文（テーマ・背景・本文・デッキの枠）。同じ入力には同じ文字列を返す（iframe の再読込を避ける）。
export function slideSrcDoc(slide: SlideData, theme: SlideTheme, chrome?: SlideChrome): string {
  const html = sanitizeSlideHtml(slide.html);
  // 枠は自前で組んだ HTML（文言はエスケープ済み）なので、サニタイズの後ろに足す。
  const bg = safeBackground(slide.bg);
  const body = html + slideChromeHtml(html, chrome, Boolean(bg));
  const css = slideCss("body", theme, bg) + slideChromeCss("body > .slide-chrome", theme);
  return `<!doctype html><html lang="ja"><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${SLIDE_CSP}"><style>html{margin:0;overflow:hidden}${css}</style></head><body>${body}</body></html>`;
}

/// スライド 1 枚を 16:9 で描画する（親要素の幅に自動フィット）。
export function SlideFrame({
  slide,
  className,
  title,
  theme,
  chrome,
}: {
  slide: SlideData;
  className?: string;
  title: string;
  /// デッキのテーマ（`meta.theme_id` を解決したもの・省略時は既定）。
  theme?: SlideTheme;
  /// デッキの枠（ページ番号・フッター）。省略時は出さない。
  chrome?: SlideChrome;
}) {
  const containerRef = React.useRef<HTMLDivElement | null>(null);
  const [scale, setScale] = React.useState(0);

  React.useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    const observer = new ResizeObserver((entries) => {
      const width = entries[0]?.contentRect.width ?? 0;
      setScale(width / SLIDE_WIDTH);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const resolved = theme ?? resolveTheme(null);
  const srcDoc = React.useMemo(
    () => slideSrcDoc(slide, resolved, chrome),
    // slide の参照は Yjs 変更で毎回変わるため、実際に描画へ効く値だけで比較する。
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [slide.html, JSON.stringify(slide.bg), resolved, chrome?.page, chrome?.footer, chrome?.pageNumbers],
  );

  return (
    <div
      ref={containerRef}
      className={cn(
        "relative aspect-video w-full overflow-hidden rounded-lg border border-border/60 shadow-sm",
        className,
      )}
      style={{ background: safeBackground(slide.bg) ?? resolved.bg }}
      data-testid="slide-frame"
    >
      {scale > 0 ? (
        <iframe
          title={title}
          // 全能力拒否の sandbox（allow-scripts すら付けない・PIT-40 第3層）。
          sandbox=""
          srcDoc={srcDoc}
          tabIndex={-1}
          className="pointer-events-none absolute left-0 top-0 origin-top-left border-0"
          style={{ width: SLIDE_WIDTH, height: SLIDE_HEIGHT, transform: `scale(${scale})` }}
        />
      ) : null}
    </div>
  );
}
