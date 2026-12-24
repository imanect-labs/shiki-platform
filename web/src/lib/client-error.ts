/// 画面で起きたエラーを、Web 専用の受け口へ 1 件ずつ送る（記録の形は `web-error.ts`、見方は docs/guides/tracing.md）。
///
/// - 同じエラー（種類・位置・画面のひな形が同じ）は、タブごとに 1 回だけ送る。1 つのタブから送るのは `MAX_PER_TAB` 件まで。
///   読み込み直しを繰り返しても増えないよう、送った印と番号はタブの中（sessionStorage）に置く。タブを閉じれば消える。
/// - サーバー描画の失敗（digest 付き）は、サーバー側で記録済みなので送らない。
/// - 送信の失敗・`sendBeacon` が無い環境では何もしない（画面の動きは変えない）。
import {
  CLIENT_ERROR_PATH,
  WEB_ERROR_SCHEMA_VERSION,
  currentRelease,
  errorPositionOf,
  errorTypeOf,
  hasDigest,
  type ClientErrorReport,
  type ClientErrorSource,
} from "./web-error";

/// 1 つのタブから送る上限。
export const MAX_PER_TAB = 20;
const STORAGE_KEY = "shiki.web-error";
/// ログイン前の画面。セッションが無く受け口が受けないので送らない。
const LOGIN_ROUTE = "/login";

type TabState = { id: string; sent: string[] };

let route: string | undefined;
let tab: TabState | null = null;

/// 今の画面のひな形を控える（`ErrorReporter` が画面の切り替えごとに呼ぶ）。
export function setCurrentRoute(next: string | undefined): void {
  route = next;
}

/// UUID v4。`crypto.randomUUID` は https か localhost でしか使えないので、社内の http で開いたときは自分で組み立てる。
function newTabId(): string {
  if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
  const b = crypto.getRandomValues(new Uint8Array(16));
  b[6] = (b[6] & 0x0f) | 0x40;
  b[8] = (b[8] & 0x3f) | 0x80;
  const hex = Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join("-");
}

function tabState(): TabState {
  if (tab) return tab;
  try {
    const saved = JSON.parse(sessionStorage.getItem(STORAGE_KEY) ?? "null") as Partial<TabState> | null;
    if (saved && typeof saved.id === "string" && Array.isArray(saved.sent)) {
      tab = { id: saved.id, sent: saved.sent };
      return tab;
    }
  } catch {
    /* 読めなければ新しく始める */
  }
  tab = { id: newTabId(), sent: [] };
  return tab;
}

/// 例外 1 件を送る。呼び出し側へは何も投げない。
export function reportClientError(source: ClientErrorSource, error: unknown): void {
  try {
    if (typeof navigator.sendBeacon !== "function") return;
    if (route === LOGIN_ROUTE || hasDigest(error)) return;
    const position = errorPositionOf(error);
    const report: ClientErrorReport = {
      schema_version: WEB_ERROR_SCHEMA_VERSION,
      source,
      error_type: errorTypeOf(error),
      tab_id: "",
      ...(route ? { route } : {}),
      ...position,
    };
    // 位置が分かれば、拾った場所が違っても同じエラー（描画のやり直しで `error` にも届くことがある）。
    const key = [
      report.error_type,
      route ?? "",
      position ? `${position.file}:${position.line}:${position.column}` : source,
    ].join("|");
    const state = tabState();
    if (state.sent.length >= MAX_PER_TAB || state.sent.includes(key)) return;
    state.sent.push(key);
    try {
      sessionStorage.setItem(STORAGE_KEY, JSON.stringify(state));
    } catch {
      /* 保存できなければ、このページを開いている間だけ覚える */
    }
    report.tab_id = state.id;
    const release = currentRelease();
    if (release) report.release = release;
    // 文字列で送る（text/plain。受け口は Content-Type を見ず本文の JSON だけを検査する）。
    navigator.sendBeacon(CLIENT_ERROR_PATH, JSON.stringify(report));
  } catch {
    /* 記録の失敗は画面に影響させない */
  }
}

/// `window` に届く例外と未処理の Promise の失敗を拾い始める。戻り値で止める。
export function listenForErrors(): () => void {
  const onError = (e: ErrorEvent) => {
    // 例外の値が無いもの（ResizeObserver の通知・別オリジンのスクリプト）は、画面のエラーではないので拾わない。
    if (e.error === null || e.error === undefined) return;
    reportClientError("uncaught", e.error);
  };
  const onRejection = (e: PromiseRejectionEvent) => reportClientError("unhandled_rejection", e.reason);
  window.addEventListener("error", onError);
  window.addEventListener("unhandledrejection", onRejection);
  return () => {
    window.removeEventListener("error", onError);
    window.removeEventListener("unhandledrejection", onRejection);
  };
}
