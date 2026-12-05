import { test, expect } from "@playwright/test";
import { apiFetch, toNetworkError } from "../src/lib/api";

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

async function failWith(browserText: string, method?: string) {
  const original = new TypeError(browserText);
  stubFetch(() => Promise.reject(original));
  const err = await apiFetch("/apps/x", method ? { method } : undefined).catch((e: unknown) => e);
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

test("応答が返れば（エラーの状態でも）そのまま返す", async () => {
  stubFetch(() => Promise.resolve(new Response("nope", { status: 503 })));
  const res = await apiFetch("/me");
  expect(res.status).toBe(503);
});

test("toNetworkError は TypeError 以外（Error・文字列）を変えない", () => {
  const e = new Error("サーバーの誤り");
  expect(toNetworkError(e)).toBe(e);
  expect(toNetworkError(e, "POST")).toBe(e);
  expect(toNetworkError("x")).toBe("x");
});
