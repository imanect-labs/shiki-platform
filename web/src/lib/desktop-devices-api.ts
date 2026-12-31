import type { components } from "@/generated/api";
import { apiFetch } from "@/lib/api";

/// 登録した PC（Shiki Desktop）のデータ層。本人の分と、組織の管理者の分。
/// `/me/sessions` の端末（Keycloak のログイン）とは別のもの。

type Schemas = components["schemas"];
export type DesktopDevice = Schemas["DesktopDevice"];
export type MyDevices = Schemas["MyDevicesResponse"];
export type OrgDevices = Schemas["OrgDevicesResponse"];
export type DevicePolicy = Schemas["DevicePolicy"];

/// 管理者が全部のログインを切れない理由。
const SIGN_OUT_REFUSED: Record<string, string> = {
  owner_left_organization: "この人は今この組織にいないので、全部のログインは切れません。PC だけを外してください",
  membership_unverifiable: "この環境では、管理者は全部のログインを切れません。PC だけを外してください",
};

async function errorCode(res: Response): Promise<string | undefined> {
  const body = (await res.json().catch(() => null)) as { code?: string } | null;
  return body?.code;
}

async function ok(res: Response): Promise<Response> {
  if (res.ok) return res;
  if (res.status === 403) {
    const refused = SIGN_OUT_REFUSED[(await errorCode(res)) ?? ""];
    if (refused) throw new Error(refused);
  }
  if (res.status === 401 && typeof window !== "undefined") {
    const next = `${window.location.pathname}${window.location.search}`;
    window.location.assign(`/login?next=${encodeURIComponent(next)}`);
  }
  throw new Error(
    res.status === 401
      ? "ログインの有効期限が切れました。もう一度ログインしてください"
      : res.status === 404
        ? "この PC は、もう外されています"
        : res.status === 503
          ? "全部のログインを切れませんでした。もう一度お試しください"
          : `エラーが発生しました（${res.status}）`,
  );
}

export async function fetchMyDevices(): Promise<MyDevices> {
  return (await (await ok(await apiFetch("/me/devices"))).json()) as MyDevices;
}

export async function fetchOrgDevices(revoked: boolean, cursor?: string): Promise<OrgDevices> {
  const params = new URLSearchParams({ revoked: String(revoked) });
  if (cursor) params.set("cursor", cursor);
  return (await (await ok(await apiFetch(`/org-admin/devices?${params}`))).json()) as OrgDevices;
}

/// PC を外す。`everywhere` なら、持ち主のブラウザも含めた全部のログインも切る。
export async function revokeDevice(scope: "me" | "org-admin", id: string, everywhere: boolean): Promise<void> {
  const body: Schemas["RevokeDeviceRequest"] = { sign_out_everywhere: everywhere };
  const path = `/${scope}/devices/${encodeURIComponent(id)}/revoke`;
  await ok(await apiFetch(path, { method: "POST", body: JSON.stringify(body) }));
}

export async function fetchDevicePolicy(): Promise<DevicePolicy> {
  return (await (await ok(await apiFetch("/org-admin/devices/policy"))).json()) as DevicePolicy;
}

export async function updateDevicePolicy(allowed: boolean): Promise<DevicePolicy> {
  const body: Schemas["UpdateDevicePolicyRequest"] = { registration_allowed: allowed };
  const res = await apiFetch("/org-admin/devices/policy", { method: "PUT", body: JSON.stringify(body) });
  return (await (await ok(res)).json()) as DevicePolicy;
}
