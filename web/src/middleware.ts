import { NextResponse, type NextRequest } from "next/server";

import { dropTraceHeaders } from "@/lib/trace-headers";

/// セッション Cookie 名。サーバ定数 `crate::session::SESSION_COOKIE`（"shiki_session"）と
/// 一致させる契約。サーバ側も固定値のためドリフトしない（api.ts の CSRF_COOKIE と同方針）。
const SESSION_COOKIE = "shiki_session";

/// 保護ルートの第一関門（サーバ側）。セッション Cookie が無ければログイン画面へ誘導する。
/// Cookie は httpOnly のため JS からは読めないが、middleware はサーバで動くので存在を確認できる。
/// Cookie の「有効性」までは検証しない（失効済みは後段で /me が 401 → client が /login へ誘導）。
/// 二段構え（cookie 有無 ＝ middleware / 実効性 ＝ /me）で UX と厳密性を両立する。
export function middleware(req: NextRequest) {
  if (isPassThrough(req.nextUrl.pathname)) return passThrough(req);
  if (req.cookies.has(SESSION_COOKIE)) return NextResponse.next();

  const url = req.nextUrl.clone();
  const next = req.nextUrl.pathname + req.nextUrl.search;
  url.pathname = "/login";
  url.search = "";
  if (next && next !== "/") url.searchParams.set("next", next);
  return NextResponse.redirect(url);
}

/// rewrites で shiki-server へ素通しする経路（next.config.mjs）。route handler を通らないので、外部のトレース文脈
/// ヘッダはここで落とす（中継の route handler は自前で落とす）。`/api/*` の他の経路は route handler の中継なので
/// matcher に入れない（全 API 呼び出しに middleware を挟まない）。
function isPassThrough(pathname: string): boolean {
  return pathname === "/auth" || pathname.startsWith("/auth/") || pathname.startsWith("/api/");
}

/// 素通しの経路はログイン誘導をせず、外部の `traceparent` / `tracestate` / `baggage` だけを落として上流へ渡す。
function passThrough(req: NextRequest): NextResponse {
  const headers = new Headers(req.headers);
  if (!dropTraceHeaders(headers)) return NextResponse.next();
  return NextResponse.next({ request: { headers } });
}

export const config = {
  // 保護対象から除外: /login・/auth/*（BFF）・/api/*（プロキシ）・/reference（デザイン確認）・
  // Next 内部アセット・拡張子付き静的ファイル。それ以外（/・/c/*・/drive*・/settings）を保護する。
  // 加えて、rewrites の素通し（/auth/*・共同編集の WebSocket）はトレース文脈ヘッダを落とすためだけに通す。
  matcher: [
    "/((?!login|auth|api|reference|_next/static|_next/image|favicon.ico|.*\\..*).*)",
    "/auth/:path*",
    "/api/collab/docs/:id/ws",
  ],
};
