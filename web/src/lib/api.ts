import type { components } from "@/generated/api";
import { currentRoute, markReported, reportApiFailure } from "@/lib/client-error";
import { setStorageScope, storageScopeGeneration } from "@/lib/user-storage";

/// OpenAPI(utoipa) から生成した型。手書きの API 型は持たない。
export type MeResponse = components["schemas"]["MeResponse"];

/// 同一オリジンの BFF プロキシ経由で shiki-server を叩く（Next rewrites で /api/* → server）。
const API_BASE = "/api";

/// CSRF Cookie 名。サーバの定数 `crate::session::CSRF_COOKIE`（"shiki_csrf"）と一致させる契約。
/// サーバ側も設定不可の固定値にしてあるため、ここをハードコードしてもドリフトしない。
const CSRF_COOKIE = "shiki_csrf";

/// double-submit CSRF 用に CSRF Cookie の値を読む（httpOnly ではないので JS から読める）。
export function csrfToken(): string | undefined {
  if (typeof document === "undefined") return undefined;
  const match = document.cookie.match(new RegExp(`(?:^|;\\s*)${CSRF_COOKIE}=([^;]+)`));
  return match ? decodeURIComponent(match[1]) : undefined;
}

/// BFF 経由の API の URL（`<img src>` のように fetch を通さず読ませるときに使う）。
export function apiUrl(path: string): string {
  return `${API_BASE}${path}`;
}

/// サーバーに届かなかった（通信が切れた等）ときに画面へ出す決まった文（#1225）。読み取り（GET・HEAD）用。
export const NETWORK_ERROR_MESSAGE =
  "サーバーにつながりませんでした。通信の状態を確かめて、もう一度お試しください。";

/// 更新の操作（GET・HEAD 以外）で通信が切れたときの文（#1225）。
///
/// サーバーが要求を受け取った後、応答が返る前に切れても fetch は同じ TypeError になり、
/// 反映されたかどうかが分からない。冪等でない作成 API もあるため、押し直しで二重に登録しないよう、
/// やり直す前に反映を確かめるよう伝える。
export const NETWORK_ERROR_MESSAGE_UNCERTAIN =
  "サーバーとの通信が切れたため、操作が反映されたか確かめられませんでした。反映を確かめてから、もう一度お試しください。";

/// fetch 自体の失敗（`TypeError`）を決まった日本語の文の Error に置き換える（#1225）。
///
/// fetch の TypeError の文は「Failed to fetch」（Chrome）「NetworkError when attempting to fetch
/// resource.」（Firefox）のようにブラウザーごとに違う英語で、画面は `e.message` をそのまま出すため
/// 利用者に意味が通じない。データを変えない呼び出し（`readOnly`）は [`NETWORK_ERROR_MESSAGE`]、
/// 変える呼び出しは [`NETWORK_ERROR_MESSAGE_UNCERTAIN`] にする。元の例外は `cause` に残す。
/// 中断（`AbortError`）などそれ以外はそのまま返す。
export function toNetworkError(e: unknown, readOnly: boolean): unknown {
  if (!(e instanceof TypeError)) return e;
  return new Error(readOnly ? NETWORK_ERROR_MESSAGE : NETWORK_ERROR_MESSAGE_UNCERTAIN, { cause: e });
}

/// [`apiFetch`] の引数。`RequestInit` に加えて、通信の失敗の文を選ぶ `readOnly` を取る。
export type ApiFetchInit = RequestInit & {
  /// データを変えない呼び出しか（通信の失敗の文の選び分けだけに使う・CSRF ヘッダの判定は method のまま）。
  /// 省略時は GET・HEAD なら true、それ以外は false。検索・照会・検証・変換のように POST で
  /// 読むだけの呼び出しは true を渡す（反映を確かめる対象が無いのに確かめるよう案内しないため）。
  readOnly?: boolean;
};

/// セッション Cookie を送る fetch ラッパ（Authorization ヘッダは使わない）。
/// 状態変更系メソッドには CSRF ヘッダを自動付与する。
/// 文字列の本文で Content-Type 未指定なら application/json を既定にする（fetch の既定
/// text/plain だと JSON を受けるハンドラが 415 を返す・#1135）。CSV などは呼び出し側で明示する。
/// 通信の失敗は [`toNetworkError`] で決まった日本語の文の Error にして投げる（#1225）。
/// 5xx の応答と通信の失敗は、画面の記録に 1 行残す（`client-error.ts`。返り値と例外は記録の有無で変わらない）。
export async function apiFetch(path: string, init?: ApiFetchInit): Promise<Response> {
  const { readOnly, ...requestInit } = init ?? {};
  const headers = new Headers(requestInit.headers);
  const method = (requestInit.method ?? "GET").toUpperCase();
  const safeMethod = method === "GET" || method === "HEAD";
  if (typeof requestInit.body === "string" && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }
  if (!safeMethod) {
    // 呼び出し側がトークンを固定しているときは、読み直さない（送り直しを最初のログインに縛る・save-destination.ts）。
    const token = headers.has("X-CSRF-Token") ? undefined : csrfToken();
    if (token) headers.set("X-CSRF-Token", token);
  }
  const route = currentRoute();
  try {
    const res = await fetch(apiUrl(path), { ...requestInit, headers, credentials: "include" });
    if (res.status >= 500) reportApiFailure(route, method, res);
    return res;
  } catch (e) {
    // 中断で拒否された回は、理由（`abort(reason)` の値・TypeError のこともある）をそのまま返し、呼び出し側が中断を
    // 見分けられるようにする。通信の失敗で拒否された直後に中断された回（e が理由と別）は、通信の失敗として包む。
    const signal = requestInit.signal;
    if (signal?.aborted && e === signal.reason) {
      markReported(e);
      throw e;
    }
    const error = toNetworkError(e, readOnly ?? safeMethod);
    // 記録するのは通信の失敗（包み直したもの）だけ。例外が受け止められずに画面のエラーとして届いても、二重に送らない。
    if (error !== e) {
      reportApiFailure(route, method);
      markReported(error);
    }
    throw error;
  }
}

/// 現在のユーザー情報を取得する（未ログインなら 401）。
///
/// 応答でユーザー単位の localStorage 名前空間を確定する（未ログインなら解く・#817）。
export async function fetchMe(): Promise<MeResponse> {
  const startedAt = storageScopeGeneration();
  const res = await apiFetch("/me");
  if (!res.ok) {
    if (res.status === 401) setStorageScope(null, startedAt);
    throw new Error(`/me が ${res.status} を返しました`);
  }
  const me = (await res.json()) as MeResponse;
  setStorageScope(me, startedAt);
  return me;
}
