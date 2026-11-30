/// ブラウザ計測の受け口（Web 専用。上流の shiki-server へは中継しない）。
///
/// ドライブの名前検索・本文検索で、ブラウザが測った「応答ヘッダ受信まで」「本文の受信完了まで」の時間を
/// 問い合わせ番号つきで受け、JSON のログ行（`event: "web.client_timing"`）を 1 行書く（`lib/client-timing.ts` が
/// `navigator.sendBeacon` で送る）。catch-all の中継（`api/[...path]`）より具体的なルートとして先に解決される。
///
/// 受けるのは次をすべて満たす要求だけ。それ以外は 400（理由は返さない）。
/// - セッション Cookie がある（有効性までは見ない。middleware と同じ一段目の関門）
/// - 同一オリジン（`Sec-Fetch-Site` か `Origin` の少なくとも一方があり、`Sec-Fetch-Site` は `same-origin`、`Origin` は自分と同じ）
/// - 本文が 2KB 以下の JSON で、キー・語彙・数値・番号の形式が決まったとおり（`parseClientTiming`）
///
/// 生 URL・検索語・ファイル名は受けない・書かない（キーが固定で、値は固定語彙・整数・UUID だけ）。

import { parseClientTiming, writeLogLine } from "@/lib/inquiry";

export const dynamic = "force-dynamic";
export const runtime = "nodejs";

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

export async function POST(req: Request): Promise<Response> {
  if (!hasSessionCookie(req) || !isSameOrigin(req)) return reject();
  const text = await readLimited(req);
  if (text === null) return reject();
  let body: unknown;
  try {
    body = JSON.parse(text);
  } catch {
    return reject();
  }
  const timing = parseClientTiming(body);
  if (!timing) return reject();
  writeLogLine("web.client_timing", timing);
  return new Response(null, { status: 204, headers: { "cache-control": "no-store" } });
}
