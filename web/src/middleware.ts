import { NextResponse, type NextRequest } from "next/server";

import { DEFAULT_BACKEND_ORIGIN } from "@/lib/runtime-config";
import { dropTraceHeaders } from "@/lib/trace-headers";

/// セッション Cookie 名。サーバ定数 `crate::session::SESSION_COOKIE`（"shiki_session"）と
/// 一致させる契約。サーバ側も固定値のためドリフトしない（api.ts の CSRF_COOKIE と同方針）。
const SESSION_COOKIE = "shiki_session";

const COLLAB_WS = /^\/api\/collab\/docs\/[^/]+\/ws$/;

/// 保護ルートの第一関門（サーバ側）。セッション Cookie が無ければログイン画面へ誘導する。
/// Cookie は httpOnly のため JS からは読めないが、middleware はサーバで動くので存在を確認できる。
/// Cookie の「有効性」までは検証しない（失効済みは後段で /me が 401 → client が /login へ誘導）。
/// 二段構え（cookie 有無 ＝ middleware / 実効性 ＝ /me）で UX と厳密性を両立する。
export function middleware(req: NextRequest) {
  if (isCollabUpgrade(req)) return relayUpgrade(req);
  // 同じパスの普通の HTTP は、ほかの `/api/*` と同じく中継の route handler へ渡す（ログイン誘導をしない）。
  if (COLLAB_WS.test(req.nextUrl.pathname)) return NextResponse.next();
  if (req.cookies.has(SESSION_COOKIE)) return NextResponse.next();

  const url = req.nextUrl.clone();
  const next = req.nextUrl.pathname + req.nextUrl.search;
  url.pathname = "/login";
  url.search = "";
  if (next && next !== "/") url.searchParams.set("next", next);
  return NextResponse.redirect(url);
}

/// 共同編集の WebSocket の upgrade か。route handler では受けられないので、ここで shiki-server へ中継する
/// （普通の HTTP は `/api/[...path]` の中継に任せる。rewrite の応答には宛先が `x-middleware-rewrite` で載るため）。
function isCollabUpgrade(req: NextRequest): boolean {
  return COLLAB_WS.test(req.nextUrl.pathname) && req.headers.get("upgrade")?.toLowerCase() === "websocket";
}

/// 外部の `traceparent` / `tracestate` / `baggage` を落として上流へ渡す。宛先は起動時の `BACKEND_ORIGIN`
/// （next.config.mjs の rewrites はビルド時に固定されるので使わない）。
function relayUpgrade(req: NextRequest): NextResponse {
  const target = new URL(process.env.BACKEND_ORIGIN ?? DEFAULT_BACKEND_ORIGIN);
  // `/api` は BFF の接頭辞なので外す。
  target.pathname = req.nextUrl.pathname.slice("/api".length);
  target.search = req.nextUrl.search;
  const headers = new Headers(req.headers);
  dropTraceHeaders(headers);
  return NextResponse.rewrite(target, { request: { headers } });
}

export const config = {
  // 保護対象から除外: /login・/auth/*（BFF）・/api/*（プロキシ）・/reference（デザイン確認）・
  // Next 内部アセット・拡張子付き静的ファイル。それ以外（/・/c/*・/drive*・/settings）を保護する。
  // 加えて、共同編集の WebSocket を shiki-server へ中継する。
  matcher: [
    "/((?!login|auth|api|reference|_next/static|_next/image|favicon.ico|.*\\..*).*)",
    "/api/collab/docs/:id/ws",
  ],
};
