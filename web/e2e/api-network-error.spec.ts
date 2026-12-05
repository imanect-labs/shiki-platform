import { test, expect } from "@playwright/test";
import { apiFetch, NETWORK_ERROR_MESSAGE, toNetworkError } from "../src/lib/api";

// 通信の失敗の文（#1225・純粋関数／fetch の差し替えだけ・ブラウザは使わない）。
// サーバーに届かなかったとき、画面の誤りの文にブラウザーの英語（Failed to fetch など）を
// 出さず、決まった日本語の文にすることを確かめる。

const realFetch = globalThis.fetch;

function stubFetch(impl: () => Promise<Response>) {
  globalThis.fetch = impl as typeof fetch;
}

test.afterEach(() => {
  globalThis.fetch = realFetch;
});

for (const browserText of ["Failed to fetch", "NetworkError when attempting to fetch resource.", "Load failed"]) {
  test(`fetch の TypeError（${browserText}）は決まった日本語の文の Error になり、元の例外は cause に残る`, async () => {
    const original = new TypeError(browserText);
    stubFetch(() => Promise.reject(original));
    const err = await apiFetch("/apps/x/unpublish", { method: "POST" }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(Error);
    expect(err).not.toBeInstanceOf(TypeError);
    expect((err as Error).message).toBe(NETWORK_ERROR_MESSAGE);
    expect((err as Error).message).not.toContain(browserText);
    expect((err as Error).cause).toBe(original);
  });
}

test("中断（AbortError）は置き換えずにそのまま投げる（呼び出し側の中断の判定を壊さない）", async () => {
  const abort = new DOMException("The operation was aborted.", "AbortError");
  stubFetch(() => Promise.reject(abort));
  const err = await apiFetch("/me").catch((e: unknown) => e);
  expect(err).toBe(abort);
});

test("応答が返れば（エラーの状態でも）そのまま返す", async () => {
  stubFetch(() => Promise.resolve(new Response("nope", { status: 503 })));
  const res = await apiFetch("/me");
  expect(res.status).toBe(503);
});

test("toNetworkError は TypeError 以外（Error・文字列）を変えない", () => {
  const e = new Error("サーバーの誤り");
  expect(toNetworkError(e)).toBe(e);
  expect(toNetworkError("x")).toBe("x");
});
