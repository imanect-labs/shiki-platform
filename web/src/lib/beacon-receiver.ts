/// ブラウザの `navigator.sendBeacon` を受ける Web 専用の受け口（`/api/client-timing`・`/api/client-error`）の共通の検査。
///
/// 通すのは次をすべて満たす要求だけ。それ以外は 400（理由は返さない）。
/// - セッション Cookie がある（有効性までは見ない。middleware と同じ一段目の関門）
/// - 同一オリジン（`Sec-Fetch-Site` か `Origin` の少なくとも一方があり、`Sec-Fetch-Site` は `same-origin`、`Origin` は自分と同じ）
/// - 本文が 2KB 以下の JSON で、受け口ごとの `parse`（キー・語彙・形式の検査）が受けるもの

import { writeLogLine } from "@/lib/inquiry";

/// セッション Cookie 名（middleware.ts と同じ契約）。
const SESSION_COOKIE = "shiki_session";
/// 本文の上限（バイト）。
const MAX_BODY_BYTES = 2048;

const reject = () => new Response(null, { status: 400, headers: { "cache-control": "no-store" } });

function hasSessionCookie(req: Request): boolean {
  const cookie = req.headers.get("cookie") ?? "";
  return cookie.split(";").some((c) => {
    const [name, ...rest] = c.trim().split("=");
    return name === SESSION_COOKIE && rest.join("=") !== "";
  });
}

/// 同一オリジンの要求か。ブラウザ（sendBeacon）は `Sec-Fetch-Site` と `Origin` を付けるので、どちらも無い要求
/// （ブラウザ以外・古いクライアント）は受けない。どちらかがあれば、あるものはすべて同一オリジンを示していること。
function isSameOrigin(req: Request): boolean {
  const site = req.headers.get("sec-fetch-site");
  const origin = req.headers.get("origin");
  if (site === null && origin === null) return false;
  if (site !== null && site !== "same-origin") return false;
  if (origin === null) return true;
  // 公開入口のリバースプロキシ越しでも比べられるよう、Host（転送されていれば X-Forwarded-Host）と比べる。
  const host = req.headers.get("x-forwarded-host") ?? req.headers.get("host");
  try {
    return host !== null && new URL(origin).host === host;
  } catch {
    return false;
  }
}

/// 上限まで読む。超えたら null（残りは読まずに切る）。
async function readLimited(req: Request): Promise<string | null> {
  const declared = Number(req.headers.get("content-length") ?? "0");
  if (Number.isFinite(declared) && declared > MAX_BODY_BYTES) return null;
  if (!req.body) return "";
  const reader = req.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > MAX_BODY_BYTES) {
      void reader.cancel().catch(() => {});
      return null;
    }
    chunks.push(value);
  }
  return Buffer.concat(chunks).toString("utf8");
}

/// 検査を通った本文を、JSON のログ行として 1 行書く。
export async function receiveBeacon(
  req: Request,
  event: string,
  parse: (body: unknown) => Record<string, unknown> | null | Promise<Record<string, unknown> | null>,
): Promise<Response> {
  if (!hasSessionCookie(req) || !isSameOrigin(req)) return reject();
  const text = await readLimited(req);
  if (text === null) return reject();
  let body: unknown;
  try {
    body = JSON.parse(text);
  } catch {
    return reject();
  }
  const fields = await parse(body);
  if (!fields) return reject();
  writeLogLine(event, fields);
  return new Response(null, { status: 204, headers: { "cache-control": "no-store" } });
}
