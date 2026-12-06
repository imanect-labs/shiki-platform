import { test, expect } from "@playwright/test";
import { apiFetch, toNetworkError } from "../src/lib/api";
import { createRecord, runSql } from "../src/lib/data-api";
import { runQuery as runCsvQuery } from "../src/lib/tabular-api";

// 通信の失敗の文（#1225・純粋関数／fetch の差し替えだけ・ブラウザは使わない）。
// サーバーに届かなかったとき、画面の誤りの文にブラウザーの英語（Failed to fetch など）を
// 出さず、決まった日本語の文にすることを確かめる。期待値は実装の定数ではなく、ここに文で固定する
// （定数を誤って書き換えてもテストが追従しないように）。

/// 読み取り（GET・HEAD）で出す文。
const READ_MESSAGE = "サーバーにつながりませんでした。通信の状態を確かめて、もう一度お試しください。";
/// 更新（GET・HEAD 以外）で出す文。応答の前に切れると反映されたか分からないため、確かめてからやり直すよう伝える。
const UPDATE_MESSAGE =
  "サーバーとの通信が切れたため、操作が反映されたか確かめられませんでした。反映を確かめてから、もう一度お試しください。";

const BROWSER_TEXTS = ["Failed to fetch", "NetworkError when attempting to fetch resource.", "Load failed"];

const realFetch = globalThis.fetch;

function stubFetch(impl: () => Promise<Response>) {
  globalThis.fetch = impl as typeof fetch;
}

test.afterEach(() => {
  globalThis.fetch = realFetch;
});

async function failWith(browserText: string, method?: string, readOnly?: boolean) {
  const original = new TypeError(browserText);
  stubFetch(() => Promise.reject(original));
  const init = { ...(method ? { method } : {}), ...(readOnly === undefined ? {} : { readOnly }) };
  const err = await apiFetch("/apps/x", init).catch((e: unknown) => e);
  return { err, original };
}

for (const browserText of BROWSER_TEXTS) {
  test(`読み取りで fetch の TypeError（${browserText}）は決まった日本語の文の Error になり、元の例外は cause に残る`, async () => {
    const { err, original } = await failWith(browserText);
    expect(err).toBeInstanceOf(Error);
    expect(err).not.toBeInstanceOf(TypeError);
    expect((err as Error).message).toBe(READ_MESSAGE);
    expect((err as Error).cause).toBe(original);
  });

  test(`更新（POST）で fetch の TypeError（${browserText}）は反映を確かめるよう伝える文の Error になる`, async () => {
    const { err, original } = await failWith(browserText, "POST");
    expect(err).toBeInstanceOf(Error);
    expect(err).not.toBeInstanceOf(TypeError);
    expect((err as Error).message).toBe(UPDATE_MESSAGE);
    expect((err as Error).cause).toBe(original);
  });
}

test("HEAD は読み取り、PUT・PATCH・DELETE（小文字の指定を含む）は更新の文になる", async () => {
  expect(((await failWith("Failed to fetch", "HEAD")).err as Error).message).toBe(READ_MESSAGE);
  for (const method of ["PUT", "PATCH", "DELETE", "post"]) {
    expect(((await failWith("Failed to fetch", method)).err as Error).message).toBe(UPDATE_MESSAGE);
  }
});

test("中断（AbortError）は置き換えずにそのまま投げる（呼び出し側の中断の判定を壊さない）", async () => {
  const abort = new DOMException("The operation was aborted.", "AbortError");
  stubFetch(() => Promise.reject(abort));
  const err = await apiFetch("/me").catch((e: unknown) => e);
  expect(err).toBe(abort);
});

test("中断の理由が TypeError でも、中断された回は置き換えずに理由をそのまま投げる", async () => {
  const controller = new AbortController();
  const reason = new TypeError("呼び出し側の中断の理由");
  controller.abort(reason);
  stubFetch(() => Promise.reject(reason));
  const err = await apiFetch("/search", { method: "POST", signal: controller.signal, readOnly: true }).catch(
    (e: unknown) => e,
  );
  expect(err).toBe(reason);
});

test("通信の失敗で拒否された直後に中断されても、ブラウザーの英語を出さず通信の失敗の文にする", async () => {
  const controller = new AbortController();
  globalThis.fetch = (() => {
    const failed = Promise.reject(new TypeError("Failed to fetch"));
    // 拒否が呼び出し元の catch に届く前に中断する（同じターンで通信の失敗と中断が重なる）。
    controller.abort();
    return failed;
  }) as typeof fetch;
  const err = await apiFetch("/search", { method: "POST", signal: controller.signal, readOnly: true }).catch(
    (e: unknown) => e,
  );
  expect(controller.signal.aborted).toBe(true);
  expect((err as Error).message).toBe(READ_MESSAGE);
});

test("応答が返れば（エラーの状態でも）そのまま返す", async () => {
  stubFetch(() => Promise.resolve(new Response("nope", { status: 503 })));
  const res = await apiFetch("/me");
  expect(res.status).toBe(503);
});

test("データを変えない POST（readOnly: true）は読み取りの文、変える POST（readOnly: false・省略）は更新の文になる", async () => {
  expect(((await failWith("Failed to fetch", "POST", true)).err as Error).message).toBe(READ_MESSAGE);
  expect(((await failWith("Failed to fetch", "POST", false)).err as Error).message).toBe(UPDATE_MESSAGE);
  expect(((await failWith("Failed to fetch", "POST")).err as Error).message).toBe(UPDATE_MESSAGE);
});

test("readOnly は fetch に渡さず、CSRF ヘッダの判定（method による）を変えない", async () => {
  // csrfToken() は document.cookie を読む。ブラウザを使わないので、テスト用の Cookie だけを持つ document を置く。
  const g = globalThis as { document?: unknown };
  const hadDocument = "document" in g;
  const realDocument = g.document;
  g.document = { cookie: "other=1; shiki_csrf=test-csrf-token" };
  const seen: RequestInit[] = [];
  globalThis.fetch = ((_url: string, init?: RequestInit) => {
    seen.push(init ?? {});
    return Promise.resolve(new Response("{}", { status: 200 }));
  }) as typeof fetch;
  try {
    await apiFetch("/search", { method: "POST", body: "{}", readOnly: true });
    await apiFetch("/data/tables/t/records", { method: "POST", body: "{}" });
    await apiFetch("/me", { readOnly: true });
  } finally {
    if (hadDocument) g.document = realDocument;
    else delete g.document;
  }
  const [readPost, updatePost, get] = seen;
  // 読むだけの POST も、サーバーは CSRF ヘッダの無い POST を 403 で断るので、更新の POST と同じく付く。
  expect(new Headers(readPost.headers).get("X-CSRF-Token")).toBe("test-csrf-token");
  expect(new Headers(updatePost.headers).get("X-CSRF-Token")).toBe("test-csrf-token");
  // GET には付けない（readOnly を付けても変わらない）。
  expect(new Headers(get.headers).get("X-CSRF-Token")).toBeNull();
  expect("readOnly" in readPost).toBe(false);
  expect(readPost.method).toBe("POST");
  expect(readPost.credentials).toBe("include");
});

test("呼び出し元: 読むだけの POST（データの SQL・CSV の照会）は読み取りの文、行の追加は更新の文になる", async () => {
  stubFetch(() => Promise.reject(new TypeError("Failed to fetch")));
  const sqlErr = await runSql({ sql: "SELECT 1" } as Parameters<typeof runSql>[0]).catch((e: unknown) => e);
  expect((sqlErr as Error).message).toBe(READ_MESSAGE);
  const csvErr = await runCsvQuery("node-1", "SELECT 1").catch((e: unknown) => e);
  expect((csvErr as Error).message).toBe(READ_MESSAGE);
  const createErr = await createRecord("table-1", { name: "x" }).catch((e: unknown) => e);
  expect((createErr as Error).message).toBe(UPDATE_MESSAGE);
});

test("toNetworkError は TypeError 以外（Error・文字列）を変えない", () => {
  const e = new Error("サーバーの誤り");
  expect(toNetworkError(e, true)).toBe(e);
  expect(toNetworkError(e, false)).toBe(e);
  expect(toNetworkError("x", true)).toBe("x");
});
