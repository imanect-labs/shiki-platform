/// 問い合わせ番号（BFF が 1 リクエストごとに発行する ID）と、BFF・受け口のログ行。
///
/// - 番号は Web 中継（`app/api/[...path]/route.ts`）が UUID v4 で発行する。ブラウザが送ってきた同名ヘッダは
///   捨てて付け直し、上流（shiki-server）へは同じ名前の内部ヘッダで渡す。応答ヘッダでブラウザへ返す。
/// - api は形式を検査したうえでリクエスト span（`shiki.inquiry_id`）と完了ログ（`inquiry_id`）に載せる。
///   監査ログの突合には使わない（鍵は api 発行の trace_id。docs/design.md §4.9）。
/// - ログ行には生 URL・クエリ・検索語・ファイル名を書かない（固定語彙・数値・番号だけ）。
///
/// 調べ方は docs/guides/tracing.md。

/// 問い合わせ番号のヘッダ名（api の `telemetry::INQUIRY_ID_HEADER` と同じ）。
export const INQUIRY_HEADER = "x-shiki-inquiry-id";

/// UUID v4 の小文字ハイフン区切り（api の `is_lower_uuid_v4` と同じ形）。
const INQUIRY_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

export function isInquiryId(v: unknown): v is string {
  return typeof v === "string" && INQUIRY_RE.test(v);
}

/// 新しい問い合わせ番号（`crypto.randomUUID` は小文字の UUID v4）。
export function newInquiryId(): string {
  return crypto.randomUUID();
}

/// 記録する操作の種類（固定語彙）。
export type InquiryOperation = "drive_name_search" | "content_search" | "other";

/// 中継の結果（固定語彙）。
/// - `upstream`: 上流が応答した（status は上流のもの）
/// - `upstream_unavailable`: 上流に繋がらなかった（503 に置き換え）
/// - `gateway_failure`: 上流の手前の経路が 502/504 を返した（503 に置き換え）
/// - `upstream_disconnected`: 上流との接続が応答ヘッダの前に切れた（送信後の切断・時間切れ。上流に届いている場合がある）
/// - `client_aborted`: 応答ヘッダを受ける前にブラウザが離れた
export type RelayOutcome =
  | "upstream"
  | "upstream_unavailable"
  | "upstream_disconnected"
  | "gateway_failure"
  | "client_aborted";

/// 接続を確立する前に失敗したことを示すエラーコード（要求は上流へ送られていない）。
const NOT_CONNECTED_CODES = new Set([
  "ECONNREFUSED",
  "ENOTFOUND",
  "EAI_AGAIN",
  "EHOSTUNREACH",
  "ENETUNREACH",
  "EADDRNOTAVAIL",
  "UND_ERR_CONNECT_TIMEOUT",
]);

function errorCodes(e: unknown, depth = 0): string[] {
  if (!e || typeof e !== "object" || depth > 3) return [];
  const o = e as { code?: unknown; cause?: unknown; errors?: unknown };
  const own = typeof o.code === "string" ? [o.code] : [];
  const nested = Array.isArray(o.errors) ? o.errors.flatMap((x) => errorCodes(x, depth + 1)) : [];
  return [...own, ...nested, ...errorCodes(o.cause, depth + 1)];
}

/// 上流への fetch が投げた例外を分類する。接続の確立に失敗したと分かるときだけ `upstream_unavailable`
/// （上流に届いていない）。それ以外（送信後の切断など、届いたかが分からない）は `upstream_disconnected`。
export function classifyFetchFailure(e: unknown): "upstream_unavailable" | "upstream_disconnected" {
  const codes = errorCodes(e);
  return codes.length > 0 && codes.some((c) => NOT_CONNECTED_CODES.has(c)) && !codes.includes("ECONNRESET")
    ? "upstream_unavailable"
    : "upstream_disconnected";
}

/// 中継先のパス（`/api` を外したもの）とメソッドから、記録する操作の種類を決める。
/// 名前検索は `GET /nodes` の `q` 指定時だけ（一覧表示と同じルート）。
export function classifyOperation(method: string, path: string, search: URLSearchParams): InquiryOperation {
  const p = path.replace(/\/+$/, "");
  if (method === "GET" && p === "/nodes" && (search.get("q") ?? "").trim() !== "") return "drive_name_search";
  if (method === "POST" && p === "/search") return "content_search";
  return "other";
}

/// BFF の中継 1 回分のログ行（`event: "bff.relay"`）。
export type RelayRecord = {
  inquiry_id: string;
  operation: InquiryOperation;
  status: number;
  outcome: RelayOutcome;
  /// 送信から、上流が応答ヘッダを返す（または失敗が分かる）までの ms。
  upstream_ms: number;
  /// Next.js のリクエスト span の trace_id（計装が有効なときだけ）。
  trace_id?: string;
};

/// 記録するか（検索の操作は常に・それ以外は中継エラーだけ）。
export function shouldRecord(operation: InquiryOperation, outcome: RelayOutcome): boolean {
  return operation !== "other" || outcome !== "upstream";
}

/// JSON の 1 行として標準出力へ書く（コンテナのログ収集がそのまま拾う）。
export function writeLogLine(event: string, fields: Record<string, unknown>): void {
  console.log(JSON.stringify({ ts: new Date().toISOString(), event, ...fields }));
}

/// ブラウザ計測の操作（固定語彙。送るのは名前検索・本文検索の 2 種だけ）。
export const CLIENT_TIMING_KINDS = ["drive_name_search", "content_search"] as const;
export type ClientTimingKind = (typeof CLIENT_TIMING_KINDS)[number];

/// ブラウザ計測の本文の結果（固定語彙）。`received`: 本文を読み終えた／`body_failed`: 読む途中で失敗した。
export const CLIENT_TIMING_OUTCOMES = ["received", "body_failed"] as const;
export type ClientTimingOutcome = (typeof CLIENT_TIMING_OUTCOMES)[number];

/// ブラウザ計測の受け口（Web 専用。上流へは中継しない）。
export const CLIENT_TIMING_PATH = "/api/client-timing";

/// ブラウザ計測 1 件（受け口へ送る本文）。
export type ClientTiming = {
  kind: ClientTimingKind;
  inquiry_id: string;
  status: number;
  outcome: ClientTimingOutcome;
  /// 送信 → 応答ヘッダ受信の ms。
  headers_ms: number;
  /// 送信 → 本文の受信完了（または失敗）の ms。
  received_ms: number;
};

/// 計測値の上限（10 分）。これを超える値・負の値・非整数は受けない。
const MAX_MS = 600_000;

function isMs(v: unknown): v is number {
  return typeof v === "number" && Number.isInteger(v) && v >= 0 && v <= MAX_MS;
}

/// 受け口の本文を検査する。キーは固定で、余計なキー・形式違いは null（受けない）。
export function parseClientTiming(v: unknown): ClientTiming | null {
  if (!v || typeof v !== "object" || Array.isArray(v)) return null;
  const o = v as Record<string, unknown>;
  const keys = ["kind", "inquiry_id", "status", "outcome", "headers_ms", "received_ms"];
  if (Object.keys(o).length !== keys.length || !keys.every((k) => k in o)) return null;
  if (!(CLIENT_TIMING_KINDS as readonly unknown[]).includes(o.kind)) return null;
  if (!(CLIENT_TIMING_OUTCOMES as readonly unknown[]).includes(o.outcome)) return null;
  if (!isInquiryId(o.inquiry_id)) return null;
  if (typeof o.status !== "number" || !Number.isInteger(o.status) || o.status < 100 || o.status > 599) return null;
  if (!isMs(o.headers_ms) || !isMs(o.received_ms) || o.received_ms < o.headers_ms) return null;
  return {
    kind: o.kind as ClientTimingKind,
    inquiry_id: o.inquiry_id,
    status: o.status,
    outcome: o.outcome as ClientTimingOutcome,
    headers_ms: o.headers_ms,
    received_ms: o.received_ms,
  };
}
