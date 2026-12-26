/// 画面で起きたエラーの受け口（Web 専用。上流の shiki-server へは中継しない）。
///
/// ブラウザ（`lib/client-error.ts`）が `navigator.sendBeacon` で送る 1 件を検査し、JSON のログ行
/// （`event: "web.error.raised"`）を 1 行書く。受ける条件（セッション Cookie・同一オリジン・本文の上限）は
/// `lib/beacon-receiver.ts`、項目の検査は `parseClientError`（例外の文言・URL は受けない）。
/// 検査を通った位置は、ビルドの対応表で `src/` 以下のファイルと行に戻せれば、それも載せる（`lib/source-position.ts`）。

import { receiveBeacon } from "@/lib/beacon-receiver";
import { builtChunks } from "@/lib/build-chunks";
import { sourcePositionOf } from "@/lib/source-position";
import { WEB_ERROR_EVENT, knownRoutes, parseClientError } from "@/lib/web-error";

export const dynamic = "force-dynamic";
export const runtime = "nodejs";

const routes = knownRoutes();

export function POST(req: Request): Promise<Response> {
  return receiveBeacon(req, WEB_ERROR_EVENT, async (body) => {
    const report = parseClientError(body, routes, await builtChunks());
    if (report?.file === undefined || report.line === undefined || report.column === undefined) return report;
    const { file, line, column } = report;
    return { ...report, ...(await sourcePositionOf({ file, line, column })) };
  });
}
