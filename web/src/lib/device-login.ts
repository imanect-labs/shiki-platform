import type { components } from "@/generated/api";

/// PC の登録の確認の画面（/login/device）が呼ぶ BFF。ログイン前の `/auth/*` なので `/api` は通さない。
/// 型はサーバーの定義（`crates/api/src/routes/auth/device.rs`）から生成したものを使う。

type Schemas = components["schemas"];
export type PendingDeviceLogin = Schemas["PendingDeviceLogin"];

/// 確認待ちの中身。期限切れ・使用済み・無しなら null。
export async function fetchPendingDeviceLogin(): Promise<PendingDeviceLogin | null> {
  const res = await fetch("/auth/device/pending", { credentials: "same-origin", cache: "no-store" });
  if (res.status === 400 || res.status === 404) return null;
  if (!res.ok) throw new Error(`エラーが発生しました（${res.status}）`);
  return (await res.json()) as PendingDeviceLogin;
}

/// 返事を送り、アプリの待ち受けの URL を受け取る。期限切れなら null。
export async function answerDeviceLogin(confirmToken: string, approve: boolean): Promise<string | null> {
  const body: Schemas["ConfirmDeviceLoginRequest"] = { confirm_token: confirmToken, approve };
  const res = await fetch("/auth/device/confirm", {
    method: "POST",
    credentials: "same-origin",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  if (res.status === 400 || res.status === 404) return null;
  if (!res.ok) throw new Error(`エラーが発生しました（${res.status}）`);
  return ((await res.json()) as Schemas["ConfirmDeviceLoginResponse"]).redirect_to;
}
