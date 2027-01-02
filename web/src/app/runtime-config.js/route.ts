/// 画面が使う接続先を、起動時の環境変数から作ってブラウザへ渡す（`lib/runtime-config.ts`）。
/// 環境ごとに中身が変わるので、ビルド時に固定せず、ブラウザにも中継にも溜めさせない。

import { publicConfigFromEnv } from "@/lib/runtime-config";

export const dynamic = "force-dynamic";
export const runtime = "nodejs";

export function GET(): Response {
  return new Response(`window.__SHIKI_PUBLIC_CONFIG__=${JSON.stringify(publicConfigFromEnv(process.env))};`, {
    headers: {
      "content-type": "text/javascript; charset=utf-8",
      "cache-control": "no-store",
      "x-content-type-options": "nosniff",
    },
  });
}
