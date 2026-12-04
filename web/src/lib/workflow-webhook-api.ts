/// Webhook の受け口のクライアント側データ層（engine.md §5.7・GAP-21）。
///
/// 応答の型は OpenAPI から生成した `components["schemas"]` を正とし、手書きの写しを作らない。
/// 鍵（`secret`）が返るのは発行と鍵の作り直しの応答の 1 回だけ（一覧には載らない）。

"use client";

import { apiFetch } from "@/lib/api";
import type { components } from "@/generated/api";

type Schemas = components["schemas"];

export type WebhookList = Schemas["WebhookListResponse"];
export type WebhookSummary = Schemas["WebhookSummary"];
export type IssuedWebhook = Schemas["IssuedWebhookResponse"];
export type WebhookDelivery = Schemas["WebhookDeliveryItem"];
export type WorkflowWebhookSettings = Schemas["WorkflowWebhookSettings"];

/// 受け口の API の失敗（`code` は 409 の `webhook_unavailable` / `webhook_disabled` など）。
export class WebhookApiError extends Error {
  constructor(
    message: string,
    public status: number,
    public code: string | null,
  ) {
    super(message);
    this.name = "WebhookApiError";
  }
}

async function ok<T>(res: Response): Promise<T> {
  if (res.ok) return (await res.json()) as T;
  let message = `API ${res.status}`;
  let code: string | null = null;
  try {
    const body = (await res.json()) as { message?: string; code?: string };
    if (body.message) message = body.message;
    if (body.code) code = body.code;
  } catch {
    // 本文なし
  }
  throw new WebhookApiError(message, res.status, code);
}

function post(body: unknown = {}): RequestInit {
  return { method: "POST", body: JSON.stringify(body) };
}

const base = (workflowId: string) => `/workflows/${encodeURIComponent(workflowId)}/webhooks`;
const one = (workflowId: string, webhookId: string) => `${base(workflowId)}/${encodeURIComponent(webhookId)}`;

/// ワークフローの受け口の一覧と、発行できるか（この環境が受けるか・テナントが許可しているか）。
export async function listWebhooks(workflowId: string): Promise<WebhookList> {
  return ok(await apiFetch(base(workflowId)));
}

/// 受け口を発行する（鍵を見せるのはこの応答だけ）。
export async function issueWebhook(workflowId: string): Promise<IssuedWebhook> {
  return ok(await apiFetch(base(workflowId), post()));
}

/// 鍵を作り直す。`revokePrevious` なら前の鍵をすぐ無効にする（偽なら 24 時間は前の鍵も受け付ける）。
export async function rotateWebhookSecret(
  workflowId: string,
  webhookId: string,
  revokePrevious: boolean,
): Promise<string> {
  const body: Schemas["RotateSecretRequest"] = { revoke_previous: revokePrevious };
  const out = await ok<Schemas["RotatedSecretResponse"]>(
    await apiFetch(`${one(workflowId, webhookId)}/rotate-secret`, post(body)),
  );
  return out.secret;
}

/// URL を作り直す（前の URL はすぐに使えなくなる・鍵はそのまま）。
export async function rotateWebhookUrl(workflowId: string, webhookId: string): Promise<string> {
  const out = await ok<Schemas["RotatedUrlResponse"]>(
    await apiFetch(`${one(workflowId, webhookId)}/rotate-url`, post()),
  );
  return out.url;
}

/// 最近の受信（新しい順・直近 50 件・本文は含まない）。
export async function listWebhookDeliveries(
  workflowId: string,
  webhookId: string,
): Promise<WebhookDelivery[]> {
  const out = await ok<Schemas["WebhookDeliveriesResponse"]>(
    await apiFetch(`${one(workflowId, webhookId)}/deliveries`),
  );
  return out.deliveries;
}

/// テナントの Webhook の停止スイッチ（組織管理者だけ）。
export async function fetchWorkflowWebhookSettings(): Promise<WorkflowWebhookSettings> {
  return ok(await apiFetch("/org-admin/workflow-webhook"));
}

export async function updateWorkflowWebhookSettings(enabled: boolean): Promise<WorkflowWebhookSettings> {
  const body: Schemas["UpdateWorkflowWebhookRequest"] = { enabled };
  return ok(await apiFetch("/org-admin/workflow-webhook", { method: "PUT", body: JSON.stringify(body) }));
}
