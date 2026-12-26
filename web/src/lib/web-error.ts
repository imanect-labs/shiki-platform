/// 画面で起きたエラーの記録の形（`event: "web.error.raised"`）。ブラウザの送信（`client-error.ts`）・受け口
/// （`app/api/client-error/route.ts`）・サーバー描画の失敗（`instrumentation.ts`）が同じ定義を使う。
///
/// 載せるのは固定語彙・整数・決まった形の識別子だけ（docs/design.md §4.9）。**例外の文言・生の URL・クエリは、
/// 伏せ字にした形でも載せない**（`JSON.parse` の失敗などは、文言に利用者の入力がそのまま入る）。
/// `error.name` も書き換えられるので、語彙に無い名前は `Other` に置き換える。
///
/// `schema_version`・`route`・`release`・`tab_id` は、今後 Web の記録（利用統計など）を足すときも同じ名前で使う。
/// 見方は docs/guides/tracing.md。

import { isInquiryId } from "./inquiry";

/// 記録のイベント名（「領域.対象.動作」の固定語。画面の文言は使わない）。
export const WEB_ERROR_EVENT = "web.error.raised";

/// 記録の形式の番号。項目の意味を変えたら上げる。
export const WEB_ERROR_SCHEMA_VERSION = 1;

/// ブラウザからの受け口（Web 専用。上流へは中継しない）。
export const CLIENT_ERROR_PATH = "/api/client-error";

/// ブラウザで拾った場所（固定語彙）。
/// - `render`: 描画中の例外（エラー画面が受けた）
/// - `uncaught`: 操作・タイマーなどの中の例外（`window` の `error`）
/// - `unhandled_rejection`: 未処理の Promise の失敗
export const CLIENT_ERROR_SOURCES = ["render", "uncaught", "unhandled_rejection"] as const;
export type ClientErrorSource = (typeof CLIENT_ERROR_SOURCES)[number];

/// API 呼び出し（`apiFetch`）の失敗（固定語彙）。
/// - `api_5xx`: サーバーが 5xx を返した
/// - `api_network`: 応答を受け取れなかった（通信の失敗）
export type ApiFailureSource = "api_5xx" | "api_network";

/// 記録に載せる HTTP のメソッド（固定語彙）。中継（`app/api/[...path]/route.ts`）が受けるもの。
const API_METHODS = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

/// 記録に載せてよいメソッドか（送信側と受け口の両方で確かめる）。
export function isApiMethod(v: unknown): v is string {
  return typeof v === "string" && API_METHODS.includes(v);
}

/// エラーの種類（固定語彙）。言語の標準・ブラウザの標準（DOMException）・webpack・shiki の `this.name`。
/// 無いものは `Other`（位置から追える）、Error ではない値を投げたものは `NonError`。
export const ERROR_TYPES = [
  "Error", "AggregateError", "EvalError", "RangeError", "ReferenceError", "SyntaxError", "TypeError", "URIError",
  "InternalError", "ChunkLoadError",
  "AbortError", "DataCloneError", "DataError", "EncodingError", "HierarchyRequestError", "IndexSizeError",
  "InvalidAccessError", "InvalidCharacterError", "InvalidStateError", "NetworkError", "NotAllowedError",
  "NotFoundError", "NotReadableError", "NotSupportedError", "OperationError", "QuotaExceededError",
  "SecurityError", "TimeoutError", "UnknownError", "VersionError",
  "ChartInsertError", "CsvFolderUnavailable", "CsvNameTaken", "DataApiError", "OfficeSessionError",
  "PurgeRefusedError", "RevertConflict", "RevertLocked", "RunStartError", "SearchApiError", "StorageApiError",
  "TabularConflict", "TabularLoadError", "ThreadNotFound", "UiActionAlreadyInvoked", "UiActionAppChanged",
  "UiActionForbidden", "UiActionNotFound", "UiActionServerError", "UiActionUnavailable", "UiActionUncertain",
  "WebhookApiError", "WorkflowValidationError",
  "Other", "NonError",
] as const;
export type ErrorType = (typeof ERROR_TYPES)[number];

/// 起きた位置。`file` は `/_next/static/` 以下のファイル名（ビルドのハッシュ付き）。
export type ErrorPosition = { file: string; line: number; column: number };

/// ブラウザから送る本文。分からない項目は付けない。
export type ClientErrorReport = {
  schema_version: typeof WEB_ERROR_SCHEMA_VERSION;
  source: ClientErrorSource;
  error_type: ErrorType;
  /// タブごとの使い捨ての番号（UUID v4）。利用者とは結び付けない。
  tab_id: string;
  /// 画面のひな形（`/drive/[id]` の形）。
  route?: string;
  /// ブラウザが読み込んだ Web のコミット（イメージのビルドで渡したとき）。
  release?: string;
} & Partial<ErrorPosition>;

/// API 呼び出しの失敗の本文。どの API かは載せず（URL には ID やクエリが混ざる）、問い合わせ番号で api のログを引く。
export type ApiFailureReport = {
  schema_version: typeof WEB_ERROR_SCHEMA_VERSION;
  source: ApiFailureSource;
  method: string;
  tab_id: string;
  /// 呼び出しを始めたときの画面のひな形。
  route?: string;
  release?: string;
  /// 5xx の status（`api_5xx` だけ）。
  status?: number;
  /// 応答ヘッダーの問い合わせ番号（`api_5xx` で、応答に付いていたとき）。
  inquiry_id?: string;
};

/// サーバー描画の失敗の記録（ブラウザの記録と同じ項目名）。
export type ServerErrorRecord = {
  schema_version: typeof WEB_ERROR_SCHEMA_VERSION;
  source: "server_render";
  error_type: ErrorType;
  route?: string;
  /// Next.js が付けた番号。同じ番号で Next.js 自身のエラーログ（標準エラー出力）を引ける。
  digest?: string;
  release?: string;
};

const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const RELEASE = /^[0-9a-f]{40}$/;
/// Next.js が作る digest は数字だけ（例外が自前の digest を持つと任意の文字列になりうるので、それは載せない）。
const DIGEST = /^\d{1,20}$/;
/// ビルドが出す JS の名前。末尾のハッシュを必須にして、任意の文字列が通らないようにする。
const FILE = /^chunks\/[A-Za-z0-9_\-./()[\]]{0,160}[-.][0-9a-f]{16}\.js$/;
/// スタックの 1 行から、URL・行・列をまるごと取り出す。Chromium は `at 名前 (url:行:列)` か `at url:行:列`、
/// Firefox・Safari は `名前@url:行:列`。URL の途中（クエリの中の `@` など）から読み始めない。
const CHROMIUM_FRAME = /^at (?:.* \((\S+):(\d{1,7}):(\d{1,7})\)|(?:async )?(\S+):(\d{1,7}):(\d{1,7}))$/;
const OTHER_FRAME = /^(?:[^@]*@)?(\S+):(\d{1,7}):(\d{1,7})$/;

/// このバンドルのコミット（next.config.mjs がビルド時に埋める。渡されていなければ undefined）。
export function currentRelease(): string | undefined {
  const v = process.env.SHIKI_BUILD_COMMIT;
  return v && RELEASE.test(v) ? v : undefined;
}

/// 例外の種類を語彙に当てはめる。
export function errorTypeOf(e: unknown): ErrorType {
  try {
    // 別の realm（iframe）の Error もあるので、instanceof だけで決めない。
    const name = typeof e === "object" && e !== null ? (e as { name?: unknown }).name : undefined;
    if ((ERROR_TYPES as readonly unknown[]).includes(name)) return name as ErrorType;
    return e instanceof Error ? "Other" : "NonError";
  } catch {
    return "Other";
  }
}

/// スタックやリソースの URL に出るファイル名を、ビルドの出力の名前に揃える（`[id]` は `%5Bid%5D` で来ることがある）。
export function chunkName(file: string): string {
  return file.replaceAll("%5B", "[").replaceAll("%5D", "]");
}

/// スタックの 1 行を、読み込んだ JS の URL（`loaded` と同じ形）と行・列に分ける。クエリの付いた URL などは対象にしない。
function parseFrame(raw: string): { url: string; file: string; line: number; column: number } | undefined {
  const text = raw.trim();
  const c = CHROMIUM_FRAME.exec(text);
  const [href, line, column] = c
    ? c.slice(c[1] !== undefined ? 1 : 4).slice(0, 3)
    : (OTHER_FRAME.exec(text)?.slice(1, 4) ?? []);
  // `<anonymous>` や `native` など、URL でないものは飛ばす。
  if (href === undefined || !/^https?:\/\//.test(href)) return undefined;
  const { origin, pathname, search, hash } = new URL(href);
  const prefix = "/_next/static/";
  const file = chunkName(pathname.slice(prefix.length));
  if (search || hash || !pathname.startsWith(prefix) || !FILE.test(file)) return undefined;
  return { url: `${origin}${prefix}${file}`, file, line: Number(line), column: Number(column) };
}

/// スタックから、ビルドした JS の中で最初に当たる位置を取る。Chromium は先頭に「名前: 文言」が入るので、先に外す
/// （Firefox・Safari には入らない。短い文言が URL の途中に当たって行を切らないよう、先頭の形のときだけ外す）。
/// `loaded`（実際に読み込んだ JS の URL。名前は `chunkName` で揃える）に無い行は使わない。
export function errorPositionOf(e: unknown, loaded: ReadonlySet<string>): ErrorPosition | undefined {
  try {
    if (typeof e !== "object" || e === null) return undefined;
    const { stack, message } = e as { stack?: unknown; message?: unknown };
    if (typeof stack !== "string") return undefined;
    const at = typeof message === "string" && message !== "" ? stack.indexOf(message) : -1;
    const hasHeader = at === 0 || (at > 0 && /^[^\n@/]*: $/.test(stack.slice(0, at)));
    const frames = hasHeader ? stack.slice(at + (message as string).length) : stack;
    for (const line of frames.split("\n", 60)) {
      const frame = parseFrame(line);
      if (frame && loaded.has(frame.url)) return { file: frame.file, line: frame.line, column: frame.column };
    }
  } catch {
    /* 読めないスタックは位置なしにする */
  }
  return undefined;
}

/// サーバー描画の失敗（またはフレームワークの制御用の例外）が付ける digest を持つか。
/// 持つものはサーバー側で記録済みなので、ブラウザからは送らない。
export function hasDigest(e: unknown): boolean {
  return typeof e === "object" && e !== null && typeof (e as { digest?: unknown }).digest === "string";
}

/// 今の画面のひな形を、Next.js のルートの区切り（`useSelectedLayoutSegments`）と可変部分の値（`useParams`）から求める。
/// 実在するひな形と位置ごとに照らすので、可変部分の値が固定の名前と同じ（`/store/skills/store`）でも取り違えない。
/// 当てはまるものが無ければ（存在しない画面など）、生の値を出さずに undefined にする。
export function routeTemplate(
  segments: readonly string[],
  params: Readonly<Record<string, string | string[] | undefined>>,
  routes: ReadonlySet<string>,
): string | undefined {
  const values = segments.filter((s) => !/^\(.+\)$/.test(s));
  const count = Object.keys(params).length;
  for (const route of routes) {
    const parts = route.split("/").filter(Boolean);
    if (parts.length !== values.length || parts.filter((p) => p.startsWith("[")).length !== count) continue;
    const matches = parts.every((part, i) =>
      part.startsWith("[") ? params[part.slice(1, -1)] === values[i] : part === values[i],
    );
    if (matches) return route;
  }
  return undefined;
}

/// 実在する画面のひな形（next.config.mjs がビルド時に `src/app` の `page.tsx` から作る）。
export function knownRoutes(): ReadonlySet<string> {
  return new Set((process.env.SHIKI_ROUTE_TEMPLATES ?? "").split(",").filter(Boolean));
}

const REQUIRED = ["schema_version", "source", "error_type", "tab_id"];
const OPTIONAL = ["route", "release", "file", "line", "column"];

function isPosition(v: unknown): v is number {
  return typeof v === "number" && Number.isInteger(v) && v >= 0 && v <= 9_999_999;
}

/// API 呼び出しの失敗の本文を検査する（決まりは `parseClientError` と同じ）。
function parseApiFailure(o: Record<string, unknown>, routes: ReadonlySet<string>): ApiFailureReport | null {
  const failed = o.source === "api_5xx";
  const required = ["schema_version", "source", "method", "tab_id", ...(failed ? ["status"] : [])];
  const allowed = [...required, "route", "release", ...(failed ? ["inquiry_id"] : [])];
  const keys = Object.keys(o);
  if (!required.every((k) => keys.includes(k)) || !keys.every((k) => allowed.includes(k))) return null;
  if (o.schema_version !== WEB_ERROR_SCHEMA_VERSION) return null;
  if (!isApiMethod(o.method)) return null;
  if (typeof o.tab_id !== "string" || !UUID_V4.test(o.tab_id)) return null;
  const report: ApiFailureReport = {
    schema_version: WEB_ERROR_SCHEMA_VERSION,
    source: failed ? "api_5xx" : "api_network",
    method: o.method,
    tab_id: o.tab_id,
  };
  if ("route" in o) {
    if (typeof o.route !== "string") return null;
    if (routes.has(o.route)) report.route = o.route;
  }
  if ("release" in o) {
    if (typeof o.release !== "string" || !RELEASE.test(o.release)) return null;
    report.release = o.release;
  }
  if (failed) {
    if (typeof o.status !== "number" || !Number.isInteger(o.status) || o.status < 500 || o.status > 599) return null;
    report.status = o.status;
    if ("inquiry_id" in o) {
      if (!isInquiryId(o.inquiry_id)) return null;
      report.inquiry_id = o.inquiry_id;
    }
  }
  return report;
}

/// 受け口の本文を検査する。キー・語彙・形が決まったとおりでなければ null（受けない）。
/// 画面のひな形は形だけでは固有名と区別できないので、実在する画面の一覧にあるものだけを載せる（無ければひな形だけを落とし、
/// エラーの記録は残す）。
/// 位置も同じで、`chunks`（このビルドの JS の一覧）に無い名前なら 3 つとも落とす。
export function parseClientError(
  v: unknown,
  routes: ReadonlySet<string>,
  chunks: ReadonlySet<string>,
): ClientErrorReport | ApiFailureReport | null {
  if (!v || typeof v !== "object" || Array.isArray(v)) return null;
  const o = v as Record<string, unknown>;
  if (o.source === "api_5xx" || o.source === "api_network") return parseApiFailure(o, routes);
  const keys = Object.keys(o);
  if (!REQUIRED.every((k) => keys.includes(k))) return null;
  if (!keys.every((k) => REQUIRED.includes(k) || OPTIONAL.includes(k))) return null;
  if (o.schema_version !== WEB_ERROR_SCHEMA_VERSION) return null;
  if (!(CLIENT_ERROR_SOURCES as readonly unknown[]).includes(o.source)) return null;
  if (!(ERROR_TYPES as readonly unknown[]).includes(o.error_type)) return null;
  if (typeof o.tab_id !== "string" || !UUID_V4.test(o.tab_id)) return null;
  const report: ClientErrorReport = {
    schema_version: WEB_ERROR_SCHEMA_VERSION,
    source: o.source as ClientErrorSource,
    error_type: o.error_type as ErrorType,
    tab_id: o.tab_id,
  };
  if ("route" in o) {
    if (typeof o.route !== "string") return null;
    if (routes.has(o.route)) report.route = o.route;
  }
  if ("release" in o) {
    if (typeof o.release !== "string" || !RELEASE.test(o.release)) return null;
    report.release = o.release;
  }
  // 位置は 3 つ揃ったときだけ意味を持つ。
  if ("file" in o || "line" in o || "column" in o) {
    if (typeof o.file !== "string" || !FILE.test(o.file)) return null;
    if (!isPosition(o.line) || !isPosition(o.column)) return null;
    if (chunks.has(o.file)) {
      report.file = o.file;
      report.line = o.line;
      report.column = o.column;
    }
  }
  return report;
}

/// `onRequestError` が渡すルート（`/(auth)/c/[id]/page`）を、ブラウザの記録と同じひな形（`/c/[id]`）に揃える。
/// 一緒に渡る `path` は生の URL（クエリ付き）なので使わない。
function serverRoute(routePath: string): string {
  const segments = routePath.split("/").filter((s) => s !== "" && !/^\(.*\)$/.test(s));
  if (segments.at(-1) === "page") segments.pop();
  return `/${segments.join("/")}`;
}

/// サーバー描画の失敗の記録を作る。
export function serverErrorRecord(
  error: unknown,
  routePath: string,
  routes: ReadonlySet<string>,
): ServerErrorRecord {
  const route = serverRoute(routePath);
  const digest = hasDigest(error) ? (error as { digest: string }).digest : "";
  const release = currentRelease();
  return {
    schema_version: WEB_ERROR_SCHEMA_VERSION,
    source: "server_render",
    error_type: errorTypeOf(error),
    ...(routes.has(route) ? { route } : {}),
    ...(DIGEST.test(digest) ? { digest } : {}),
    ...(release ? { release } : {}),
  };
}
