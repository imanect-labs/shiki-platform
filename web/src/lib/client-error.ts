/// 画面で起きたエラーを、Web 専用の受け口へ 1 件ずつ送る（記録の形は `web-error.ts`、見方は docs/guides/tracing.md）。
///
/// - 同じエラー（種類・位置・画面のひな形が同じ）は、タブごとに 1 回だけ送る。位置が分からないものは同じかどうかを
///   決められないので、同じ例外の値が 2 度届いたときだけ省く。どちらも 1 つのタブから送るのは `MAX_PER_TAB` 件まで。
///   読み込み直しを繰り返しても増えないよう、送った印と番号はタブの中（sessionStorage）に置く。タブを閉じれば消える。
/// - API 呼び出しの失敗（5xx・通信の失敗）は `apiFetch` が `reportApiFailure` で送る。上限は画面のエラーと同じ枠の内数。
/// - サーバー描画の失敗（digest 付き）は、サーバー側で記録済みなので送らない。
/// - 送信の失敗・`sendBeacon` が無い環境では何もしない（画面の動きは変えない）。
import { INQUIRY_HEADER, isInquiryId } from "./inquiry";
import {
  CLIENT_ERROR_PATH,
  chunkName,
  WEB_ERROR_SCHEMA_VERSION,
  currentRelease,
  errorPositionOf,
  errorTypeOf,
  hasDigest,
  isApiMethod,
  type ApiFailureReport,
  type ClientErrorReport,
  type ClientErrorSource,
} from "./web-error";

/// 1 つのタブから送る上限。
export const MAX_PER_TAB = 20;
/// そのうち API 呼び出しの失敗の分（5xx と通信の失敗のそれぞれ）。止まった API を画面が呼び続けても、画面のエラーを送る
/// 枠を残す。通信の失敗は記録も届いていないことがある（`sendBeacon` は受け付けただけで true を返す）ので、5xx と枠を分ける。
export const MAX_API_PER_SOURCE = 5;
/// 同じ画面・同じ失敗（種類・メソッド・status）の分。番号は 1 回ごとに違うので数件は残すが、定期的な取り直しの失敗だけで
/// 枠を使い切らない。
export const MAX_SAME_API_FAILURE = 3;
const STORAGE_KEY = "shiki.web-error";
/// ログイン前の画面。セッションが無く受け口が受けないので送らない。
const LOGIN_ROUTE = "/login";

/// `sent` は送った印（位置が分からないものは空文字。件数だけ数える。API 呼び出しの失敗は `api|` で始まる）。
type TabState = { id: string; sent: string[] };

let route: string | undefined;
let tab: TabState | null = null;
/// 送った例外の値（同じものが描画と `window` の両方に届くことがある）。
const reported = new WeakSet<object>();
/// このページが実際に読み込んだ JS の URL（`https://…/_next/static/chunks/….js`）。スタックの行がここに無ければ、
/// 位置として送らない。
const loaded = new Set<string>();
let resources: PerformanceObserver | null = null;
/// 画面を離れている最中か（`pagehide` から、戻る操作で同じページが復元される `pageshow` まで）。
let leaving = false;

function addLoaded(entries: PerformanceEntryList): void {
  for (const entry of entries as PerformanceResourceTiming[]) {
    // `link` は先読み（読み込み済みの分をそのまま実行するので、`script` の記録は別に出ない）。fetch などは対象にしない。
    if (entry.initiatorType !== "script" && entry.initiatorType !== "link") continue;
    // 取得の成功を確かめられたものだけを使う。404 などのほか、通信断（0）と、値を持たないブラウザ（undefined）も外す
    // （そのブラウザでは位置が付かないだけで、エラーの記録は残る）。
    if (!(entry.responseStatus >= 200 && entry.responseStatus < 400)) continue;
    // クエリなどに名前が現れただけのものを拾わないよう、URL のパスで見る。
    const { origin, pathname } = new URL(entry.name, location.href);
    if (origin !== location.origin || !/^\/_next\/static\/chunks\/.+\.js$/.test(pathname)) continue;
    loaded.add(origin + chunkName(pathname));
  }
}

function loadedChunks(): ReadonlySet<string> {
  try {
    // 監視を始める前（土台のレイアウトが最初の描画で落ちたとき）や、まだ通知されていない分も入れる。
    addLoaded(performance.getEntriesByType("resource"));
    if (resources) addLoaded(resources.takeRecords());
  } catch {
    /* 読めなければ、分かっている分だけで照らす */
  }
  return loaded;
}

/// 今の画面のひな形を控える（`ErrorReporter` が画面の切り替えごとに呼ぶ）。
export function setCurrentRoute(next: string | undefined): void {
  route = next;
}

/// 今の画面のひな形。
export function currentRoute(): string | undefined {
  return route;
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

function savedTabState(): TabState | null {
  try {
    const saved = JSON.parse(sessionStorage.getItem(STORAGE_KEY) ?? "null") as Partial<TabState> | null;
    if (saved && typeof saved.id === "string" && Array.isArray(saved.sent)) return { id: saved.id, sent: saved.sent };
  } catch {
    /* 読めなければ無いものとして扱う */
  }
  return null;
}

function tabState(): TabState {
  tab ??= savedTabState() ?? { id: newTabId(), sent: [] };
  return tab;
}

/// 1 件を送り、送れたら印を残す。ブラウザが受け付けなかった（false・例外）ものは印を付けず、次に起きたときにまた試す。
function send(state: TabState, key: string, report: ClientErrorReport | ApiFailureReport): boolean {
  report.tab_id = state.id;
  const release = currentRelease();
  if (release) report.release = release;
  // 文字列で送る（text/plain。受け口は Content-Type を見ず本文の JSON だけを検査する）。
  if (!navigator.sendBeacon(CLIENT_ERROR_PATH, JSON.stringify(report))) return false;
  state.sent.push(key);
  try {
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify(state));
  } catch {
    /* 保存できなければ、このページを開いている間だけ覚える */
  }
  return true;
}

/// 例外の値を、送らなくてよいもの（記録済み・中断）として扱う。受け止められずに画面のエラーとして届いても送らない。
export function markReported(error: unknown): void {
  if (typeof error === "object" && error !== null) reported.add(error);
}

/// API 呼び出しの失敗 1 件を送る（`res` は 5xx の応答。応答を受け取れなかったときは渡さない）。`from` は呼び出しを始めた
/// ときの画面。呼び出し側へは何も投げない。
export function reportApiFailure(from: string | undefined, method: string, res?: Response): void {
  try {
    if (typeof navigator.sendBeacon !== "function" || from === LOGIN_ROUTE) return;
    // メソッドは呼び出し側の文字列なので、語彙に無いものは送らない。
    if (!isApiMethod(method)) return;
    // 画面を移ると、ブラウザは応答待ちの通信を切る。Chromium では通信の失敗と同じ TypeError になるが、失敗ではない。
    if (!res && leaving) return;
    // 端末が通信できない間は送っても届かないので、枠を使わない。
    if (navigator.onLine === false) return;
    const source = res ? "api_5xx" : "api_network";
    const state = tabState();
    const key = ["api", source, method, res?.status ?? "", from ?? ""].join("|");
    if (state.sent.length >= MAX_PER_TAB) return;
    if (state.sent.filter((k) => k.startsWith(`api|${source}|`)).length >= MAX_API_PER_SOURCE) return;
    if (state.sent.filter((k) => k === key).length >= MAX_SAME_API_FAILURE) return;
    const inquiryId = res?.headers.get(INQUIRY_HEADER);
    send(state, key, {
      schema_version: WEB_ERROR_SCHEMA_VERSION,
      source,
      method,
      tab_id: "",
      ...(from ? { route: from } : {}),
      ...(res ? { status: res.status } : {}),
      ...(isInquiryId(inquiryId) ? { inquiry_id: inquiryId } : {}),
    });
  } catch {
    /* 記録の失敗は画面に影響させない */
  }
}

/// 例外 1 件を送る。呼び出し側へは何も投げない。
export function reportClientError(source: ClientErrorSource, error: unknown): void {
  try {
    if (typeof navigator.sendBeacon !== "function") return;
    if (route === LOGIN_ROUTE || hasDigest(error)) return;
    const thrown = typeof error === "object" && error !== null ? error : null;
    if (thrown && reported.has(thrown)) return;
    // 上限に達したタブでは、位置を調べる前にやめる。
    const state = tabState();
    if (state.sent.length >= MAX_PER_TAB) return;
    const position = errorPositionOf(error, loadedChunks());
    const report: ClientErrorReport = {
      schema_version: WEB_ERROR_SCHEMA_VERSION,
      source,
      error_type: errorTypeOf(error),
      tab_id: "",
      ...(route ? { route } : {}),
      ...position,
    };
    // 位置が分かれば、拾った場所が違っても同じエラー（描画のやり直しで `error` にも届くことがある）。
    const key = position
      ? [report.error_type, route ?? "", `${position.file}:${position.line}:${position.column}`].join("|")
      : "";
    if (key && state.sent.includes(key)) return;
    if (send(state, key, report)) markReported(thrown);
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
  const onLeave = () => (leaving = true);
  const onReturn = (e: PageTransitionEvent) => {
    leaving = false;
    // 戻る操作で復元されたページは、離れる前の控えを持ったまま。その間に同じタブの別のページが送った分を読み直す
    // （読み直さないと、上限を超えて送り、控えも巻き戻す）。
    if (e.persisted) tab = savedTabState() ?? tab;
  };
  try {
    // ブラウザが残す読み込みの履歴は件数に上限があるので、溢れる前に控えておく。
    resources = new PerformanceObserver((list) => addLoaded(list.getEntries()));
    resources.observe({ type: "resource", buffered: true });
  } catch {
    /* 使えない環境では、位置を付けずに送る */
  }
  window.addEventListener("error", onError);
  window.addEventListener("unhandledrejection", onRejection);
  window.addEventListener("pagehide", onLeave);
  window.addEventListener("pageshow", onReturn);
  return () => {
    resources?.disconnect();
    resources = null;
    window.removeEventListener("error", onError);
    window.removeEventListener("unhandledrejection", onRejection);
    window.removeEventListener("pagehide", onLeave);
    window.removeEventListener("pageshow", onReturn);
  };
}
