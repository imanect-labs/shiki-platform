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
  SLIDE_CSP,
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
import { applyDriveImages, useDriveImages, type DriveImageMap } from "@/lib/slides/drive-images";
import { centerAttr, colsChartAttr, colsChartFit, fitAttr, hbarAttr, hbarFit, narrowAttr, slideFit, statAttr, statFit, tableCenter, tableNarrow } from "@/lib/slides/fit";
import { keepNumberPrefixes } from "@/lib/slides/nobr";
import { cn } from "@/lib/utils";

export { SLIDE_HEIGHT, SLIDE_WIDTH };

const purify = typeof window !== "undefined" ? createDOMPurify(window) : null;

function sanitize(html: string): string {
  if (!purify) return "";
  return purify.sanitize(html, SLIDE_PURIFY_CONFIG) as unknown as string;
}

/// srcdoc の全文（テーマ・背景・本文・デッキの枠）。同じ入力には同じ文字列を返す（iframe の再読込を避ける）。
/// 画像（ドライブ参照）は閲覧者本人の権限で読んだ data URL を、サニタイズの後に差し込む。
export function slideSrcDoc(
  slide: SlideData,
  theme: SlideTheme,
  chrome?: SlideChrome,
  images: DriveImageMap = new Map(),
): string {
  const html = applyDriveImages(sanitize(slide.html), images);
  // 枠は自前で組んだ HTML（文言はエスケープ済み）なので、サニタイズの後ろに足す。
  const bg = safeBackground(slide.bg);
  // 接頭語と数字を包む span は表示用（段の見積もりと枠の選び方は元の HTML で決める）。
  const body = keepNumberPrefixes(html) + slideChromeHtml(html, chrome, Boolean(bg));
  const css = slideCss("body", theme, bg) + slideChromeCss("body > .slide-chrome", theme, bg);
  // 短い文を大きく見せる段（文字数からの見積もり・全描画面で同じ段）と、長い数値を縮める段（端末の書体で測る・同じ端末の描画面で同じ段）。
  const fit = fitAttr(slideFit(html)) + statAttr(statFit(html)) + narrowAttr(tableNarrow(html)) + centerAttr(tableCenter(html)) + hbarAttr(hbarFit(html)) + colsChartAttr(colsChartFit(html));
  return `<!doctype html><html lang="ja"><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${SLIDE_CSP}"><style>html{margin:0;overflow:hidden}${css}</style></head><body${fit}>${body}</body></html>`;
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
    // 別ウィンドウ（発表者ビュー）に描くときは、そのウィンドウの ResizeObserver で見る。
    const Observer = el.ownerDocument.defaultView?.ResizeObserver ?? ResizeObserver;
    const observer = new Observer((entries) => {
      const width = entries[0]?.contentRect.width ?? 0;
      setScale(width / SLIDE_WIDTH);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const resolved = theme ?? resolveTheme(null);
  // 一覧のサムネイルのような小さい枠には小さい画像で足りる（メモリと描き直しを軽くする）。
  const dpr = typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1;
  const images = useDriveImages(slide.html, scale > 0 && scale * SLIDE_WIDTH * dpr > 960 ? "full" : "thumb");
  const srcDoc = React.useMemo(
    () => slideSrcDoc(slide, resolved, chrome, images),
    // slide の参照は Yjs 変更で毎回変わるため、実際に描画へ効く値だけで比較する。
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [slide.html, JSON.stringify(slide.bg), resolved, chrome?.page, chrome?.footer, chrome?.pageNumbers, images],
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
