"use client";

import * as React from "react";

import { reportClientError } from "@/lib/client-error";

/// ルートのレイアウトごと落ちたときの最後のエラー画面。`<html>` から自前で出す。
///
/// 共通の部品・スタイル・テーマが壊れていても出せるよう、依存を持たず、色は OS の明暗だけに合わせる
/// （値は globals.css の背景・文字・枠・プライマリと同じ）。例外の文言は出さない。
export default function GlobalError({ error }: { error: Error & { digest?: string } }) {
  React.useEffect(() => reportClientError("render", error), [error]);

  return (
    <html lang="ja">
      <head>
        <title>画面を表示できませんでした · Shiki</title>
        <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
        <style>{STYLE}</style>
      </head>
      <body className="shiki-global-error">
        <main role="alert">
          <h1>画面を表示できませんでした</h1>
          <p>問題が起きて、画面を表示できませんでした。もう一度お試しください。直らないときは、時間をおいて開き直してください。</p>
          {/* 土台から壊れているので、部分的な描き直しではなく読み込み直す。 */}
          <button type="button" onClick={() => window.location.reload()}>
            再試行
          </button>
        </main>
      </body>
    </html>
  );
}

const STYLE = `
.shiki-global-error { color-scheme: light dark; --bg: oklch(0.99 0 0); --fg: oklch(0.21 0.006 285.9); --sub: oklch(0.552 0.014 285.9);
  --line: oklch(0.92 0.004 286.3); --btn: oklch(0.28 0.055 264); --btn-fg: oklch(0.98 0.005 264);
  margin: 0; min-height: 100dvh; display: flex; align-items: center; justify-content: center; padding: 16px; box-sizing: border-box;
  background: var(--bg); color: var(--fg);
  font-family: ui-sans-serif, system-ui, -apple-system, "Hiragino Sans", "Noto Sans JP", "Yu Gothic", "Meiryo", sans-serif; }
@media (prefers-color-scheme: dark) { .shiki-global-error { --bg: oklch(0.16 0.004 285.8); --fg: oklch(0.96 0.001 286.4);
  --sub: oklch(0.71 0.01 286); --line: oklch(1 0 0 / 0.1); --btn: oklch(0.7 0.14 262); --btn-fg: oklch(0.22 0.03 264); } }
.shiki-global-error main { width: 100%; max-width: 32rem; box-sizing: border-box; padding: 64px 24px; text-align: center;
  border: 1px dashed var(--line); border-radius: 14px; }
.shiki-global-error h1 { margin: 0; font-size: 14px; line-height: 20px; font-weight: 600; }
.shiki-global-error p { margin: 4px auto 20px; max-width: 24rem; font-size: 14px; line-height: 20px; color: var(--sub); }
.shiki-global-error button { height: 36px; padding: 0 16px; border: 0; border-radius: 8px; font-family: inherit; font-size: 14px; font-weight: 500;
  background: var(--btn); color: var(--btn-fg); cursor: pointer; }
.shiki-global-error button:focus-visible { outline: 2px solid var(--btn); outline-offset: 2px; }
`;
