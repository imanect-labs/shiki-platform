/// PC の登録の確認の画面（/login/device）が呼ぶ BFF。ログイン前の `/auth/*` なので OpenAPI には載らない
/// （サーバーの `crates/api/src/routes/auth/device.rs` の `PendingResponse`・`ConfirmResponse` と対）。

export type PendingDeviceLogin = {
  device_name: string;
  platform: "windows" | "macos";
  user: string;
  confirm_token: string;
};

/// 確認待ちの中身。期限切れ・使用済み・無しなら null。
export async function fetchPendingDeviceLogin(): Promise<PendingDeviceLogin | null> {
  const res = await fetch("/auth/device/pending", { credentials: "same-origin", cache: "no-store" });
  if (res.status === 400 || res.status === 404) return null;
  if (!res.ok) throw new Error(`エラーが発生しました（${res.status}）`);
  return (await res.json()) as PendingDeviceLogin;
}

/// 返事を送り、アプリの待ち受けの URL を受け取る。期限切れなら null。
export async function answerDeviceLogin(confirmToken: string, approve: boolean): Promise<string | null> {
  const res = await fetch("/auth/device/confirm", {
    method: "POST",
    credentials: "same-origin",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ confirm_token: confirmToken, approve }),
  });
  if (res.status === 400 || res.status === 404) return null;
  if (!res.ok) throw new Error(`エラーが発生しました（${res.status}）`);
  return ((await res.json()) as { redirect_to: string }).redirect_to;
}
