/// ブラウザでの検索の受信時間の計測（ドライブの名前検索・本文検索）。
///
/// 送信 → 応答ヘッダ受信（`headers_ms`。サーバーが応答を返し始めた時刻）と、送信 → 本文の受信完了
/// （`received_ms`）を別々に測り、BFF が返した問い合わせ番号（`x-shiki-inquiry-id`）つきで Web 専用の受け口へ
/// `navigator.sendBeacon` で送る。送るのは操作の種類・番号・status・時間だけ（URL・検索語・結果は送らない）。
///
/// 計測・送信の失敗は握りつぶす（検索そのものは止めない・結果も変えない）。番号が無い応答（BFF を通らなかった・
/// ネットワークエラーで応答が無い）は送らない（突き合わせる先が無いため）。調べ方は docs/guides/tracing.md。
import {
  CLIENT_TIMING_PATH,
  INQUIRY_HEADER,
  isInquiryId,
  type ClientTiming,
  type ClientTimingKind,
  type ClientTimingOutcome,
} from "./inquiry";

function sendTiming(t: ClientTiming): void {
  try {
    if (typeof navigator === "undefined" || typeof navigator.sendBeacon !== "function") return;
    // 文字列で送る（text/plain。受け口は Content-Type を見ず本文の JSON だけを検査する）。
    navigator.sendBeacon(CLIENT_TIMING_PATH, JSON.stringify(t));
  } catch {
    /* 計測の送信失敗は検索に影響させない */
  }
}

/// `send()`（fetch）を測りながら実行し、本文を受け取り切ってから `read(res)`（本文の読み取り・検査）に渡す。
/// `received_ms` は本文のバイト列を受け取り終えた時点（JSON の解釈や画面の更新は含まない）。
/// 例外は `send`・`read` のものをそのまま投げ直す（呼び出し側の挙動は計測なしと同じ）。
export async function measureSearch<T>(
  kind: ClientTimingKind,
  send: () => Promise<Response>,
  read: (res: Response) => Promise<T>,
): Promise<T> {
  const start = performance.now();
  const res = await send();
  const headersMs = performance.now() - start;
  let body: ArrayBuffer;
  try {
    body = await res.arrayBuffer();
  } catch (e) {
    report(kind, res, "body_failed", headersMs, performance.now() - start);
    // エラーの status（403・503 など）は本文が読めなくても呼び出し側の分岐に渡す（本文なしで read させる）。
    if (!res.ok) return read(new Response(null, { status: res.status, statusText: res.statusText, headers: res.headers }));
    throw e;
  }
  report(kind, res, "received", headersMs, performance.now() - start);
  // 204/304 など本文を持てない status では空の本文で作る（Response の制約）。
  const nullBody = res.status === 204 || res.status === 205 || res.status === 304;
  return read(
    new Response(nullBody ? null : body, { status: res.status, statusText: res.statusText, headers: res.headers }),
  );
}

function report(
  kind: ClientTimingKind,
  res: Response,
  outcome: ClientTimingOutcome,
  headersMs: number,
  receivedMs: number,
): void {
  try {
    const inquiryId = res.headers.get(INQUIRY_HEADER);
    if (!isInquiryId(inquiryId)) return;
    const headers_ms = Math.round(headersMs);
    sendTiming({
      kind,
      inquiry_id: inquiryId,
      status: res.status,
      outcome,
      headers_ms,
      received_ms: Math.max(headers_ms, Math.round(receivedMs)),
    });
  } catch {
    /* 計測の失敗は検索に影響させない */
  }
}
