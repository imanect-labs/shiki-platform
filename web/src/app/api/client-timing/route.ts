/// ブラウザ計測の受け口（Web 専用。上流の shiki-server へは中継しない）。
///
/// ドライブの名前検索・本文検索で、ブラウザが測った「応答ヘッダ受信まで」「本文の受信完了まで」の時間を
/// 問い合わせ番号つきで受け、JSON のログ行（`event: "web.client_timing"`）を 1 行書く（`lib/client-timing.ts` が
/// `navigator.sendBeacon` で送る）。catch-all の中継（`api/[...path]`）より具体的なルートとして先に解決される。
/// 受ける条件（セッション Cookie・同一オリジン・本文の上限）は `lib/beacon-receiver.ts`。
///
/// 生 URL・検索語・ファイル名は受けない・書かない（キーが固定で、値は固定語彙・整数・UUID だけ）。

import { receiveBeacon } from "@/lib/beacon-receiver";
import { parseClientTiming } from "@/lib/inquiry";

export const dynamic = "force-dynamic";
export const runtime = "nodejs";

export function POST(req: Request): Promise<Response> {
  return receiveBeacon(req, "web.client_timing", parseClientTiming);
}
