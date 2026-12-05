/// ストアの API クライアント（#1482）。
///
/// - カタログ（テンプレート・ワークフローのひな形・公式スキルの案内）は imanect がバイナリに同梱した読み取り専用の中身。
///   作るのは既存の作成の口（`createSlide`・`createNote`・`createTable`・`createWorkflow`）で、呼ぶ人の権限で行う。
/// - アプリの導入申請は `/store/requests`。判断できるのはアプリの持ち主（インストールできる人）。
///
/// 型はすべて OpenAPI（utoipa）から生成した `@/generated/api` を使う（手書きの型を作らない）。

import { apiFetch } from "@/lib/api";
import type { components } from "@/generated/api";

type S = components["schemas"];

export type TemplateSummary = S["TemplateSummary"];
export type TemplateDetail = S["TemplateDetail"];
export type TemplatePreview = S["TemplatePreview"];
export type TemplateFormat = S["TemplateFormat"];
export type StoreTheme = S["Theme"];
export type WorkflowTemplateSummary = S["WorkflowTemplateSummary"];
export type WorkflowTemplateDetail = S["WorkflowTemplateDetail"];
export type SkillGuide = S["SkillGuide"];
export type AppInstallRequest = S["AppInstallRequest"];
export type AppListing = S["AppListing"];
export type InstallRequestCounts = S["InstallRequestCounts"];

/// 申請の一覧・判断・取り下げで、ベルとストアに数え直しを知らせるイベント。
export const STORE_REQUESTS_CHANGED_EVENT = "shiki:store-requests-changed";

export function notifyStoreRequestsChanged(): void {
  if (typeof window !== "undefined") window.dispatchEvent(new Event(STORE_REQUESTS_CHANGED_EVENT));
}

/// ストアの API の誤り（状態コードと、構造化 409 の `code`）。
export class StoreApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string | null,
    message: string,
  ) {
    super(message);
  }
}

/// 構造化 409 の `code` → 利用者向けの文言（サーバの文言は使わず、画面の言葉で揃える）。
function conflictMessage(code: string | null): string | null {
  switch (code) {
    case "already_installed":
      return "このアプリはもう組織に入っています。アプリの一覧から開けます。";
    case "already_decided":
      return "この申請はもう決まっています。一覧を読み直してください。";
    case "yanked":
      return "この版は公開が取り下げられたため、申請・インストールできません。";
    case "installed_in_other_org":
      return "同じ会社のほかの組織にこのアプリが入っています。管理者に相談してください。";
    default:
      return null;
  }
}

async function ok<T>(res: Response, what: string): Promise<T> {
  if (res.ok) return (await res.json()) as T;
  let code: string | null = null;
  try {
    const body = (await res.json()) as { code?: unknown };
    code = typeof body.code === "string" ? body.code : null;
  } catch {
    code = null;
  }
  const message =
    (res.status === 409 ? conflictMessage(code) : null) ??
    (res.status === 403
      ? "この操作をする権限がありません。"
      : res.status === 404
        ? "見つかりませんでした。一覧を読み直してください。"
        : `${what}に失敗しました (${res.status})`);
  throw new StoreApiError(res.status, code, message);
}

function qs(params: Record<string, string | null | undefined>): string {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) if (v) p.set(k, v);
  const s = p.toString();
  return s ? `?${s}` : "";
}

export async function listStoreTemplates(
  opts: { format?: TemplateFormat | null; q?: string } = {},
): Promise<TemplateSummary[]> {
  const res = await apiFetch(`/store/templates${qs({ format: opts.format, q: opts.q })}`);
  return (await ok<{ items: TemplateSummary[] }>(res, "テンプレートの読み込み")).items;
}

export async function getStoreTemplate(id: string, theme?: string | null): Promise<TemplateDetail> {
  const res = await apiFetch(`/store/templates/${encodeURIComponent(id)}${qs({ theme })}`);
  return ok<TemplateDetail>(res, "テンプレートの読み込み");
}

export async function listStoreWorkflows(q?: string): Promise<WorkflowTemplateSummary[]> {
  const res = await apiFetch(`/store/workflows${qs({ q })}`);
  return (await ok<{ items: WorkflowTemplateSummary[] }>(res, "ワークフローの読み込み")).items;
}

export async function getStoreWorkflow(id: string): Promise<WorkflowTemplateDetail> {
  const res = await apiFetch(`/store/workflows/${encodeURIComponent(id)}`);
  return ok<WorkflowTemplateDetail>(res, "ワークフローの読み込み");
}

export async function listSkillGuides(): Promise<SkillGuide[]> {
  const res = await apiFetch("/store/skill-guides");
  return (await ok<{ items: SkillGuide[] }>(res, "スキルの案内の読み込み")).items;
}

export async function requestAppInstall(input: {
  name: string;
  version: string;
  reason?: string;
}): Promise<AppInstallRequest> {
  const res = await apiFetch("/store/requests", {
    method: "POST",
    body: JSON.stringify({ name: input.name, version: input.version, reason: input.reason ?? "" }),
  });
  const out = await ok<AppInstallRequest>(res, "申請");
  notifyStoreRequestsChanged();
  return out;
}

/// 組織に公開されたアプリの掲載情報（説明・使う権限・テーブル名）。マニフェストを読めない人にも見える範囲。
export async function listAppListings(): Promise<AppListing[]> {
  const res = await apiFetch("/store/app-listings");
  return (await ok<{ items: AppListing[] }>(res, "アプリの説明の読み込み")).items;
}

export async function listInstallRequests(box: "mine" | "inbox"): Promise<AppInstallRequest[]> {
  const res = await apiFetch(`/store/requests?box=${box}`);
  return (await ok<{ items: AppInstallRequest[] }>(res, "申請の読み込み")).items;
}

export async function countInstallRequests(): Promise<InstallRequestCounts> {
  const res = await apiFetch("/store/requests/count");
  return ok<InstallRequestCounts>(res, "申請の数の読み込み");
}

/// 自分の申請の結果のうち、見せた分（`ids`）だけを見たことにする。
export async function markInstallRequestsSeen(ids: string[]): Promise<void> {
  if (ids.length === 0) return;
  const res = await apiFetch("/store/requests/seen", {
    method: "POST",
    body: JSON.stringify({ ids }),
  });
  await ok<unknown>(res, "既読にする");
  notifyStoreRequestsChanged();
}

export async function decideInstallRequest(
  id: string,
  input:
    | { decision: "reject"; comment?: string }
    | {
        decision: "approve";
        comment?: string;
        granted_scopes: string[];
        viewer_roles?: string[];
        editor_roles?: string[];
        submitter_roles?: string[];
      },
): Promise<AppInstallRequest> {
  const res = await apiFetch(`/store/requests/${encodeURIComponent(id)}/decision`, {
    method: "POST",
    body: JSON.stringify({ comment: "", ...input }),
  });
  const out = await ok<AppInstallRequest>(res, "申請の判断");
  notifyStoreRequestsChanged();
  return out;
}

export async function withdrawInstallRequest(id: string): Promise<AppInstallRequest> {
  const res = await apiFetch(`/store/requests/${encodeURIComponent(id)}/withdraw`, { method: "POST" });
  const out = await ok<AppInstallRequest>(res, "申請の取り下げ");
  notifyStoreRequestsChanged();
  return out;
}

// --- 組織のテンプレート（ドライブの Office ファイルを「テンプレートにする」） ---

export type OrgTemplate = S["OrgTemplate"];
export type OrgTemplateKind = S["OrgTemplateKind"];

/// 組織のテンプレートの種類の呼び名。
export const ORG_TEMPLATE_KIND_LABEL: Record<OrgTemplateKind, string> = {
  document: "Word",
  spreadsheet: "Excel",
  presentation: "PowerPoint",
};

/// 題・説明の長さの上限（文字数・サーバの `MAX_TEMPLATE_TITLE`・`MAX_TEMPLATE_DESCRIPTION` と同じ）。
export const ORG_TEMPLATE_TITLE_MAX = 100;
export const ORG_TEMPLATE_DESCRIPTION_MAX = 500;

/// テンプレートにできるファイルか（Word・Excel・PowerPoint。サーバも同じ規則で断る）。
export function canBeOrgTemplate(name: string): boolean {
  return /\.(docx|xlsx|pptx)$/i.test(name);
}

/// 組織のテンプレートが増えた・減ったとき、ストアの一覧に読み直しを知らせるイベント。
export const ORG_TEMPLATES_CHANGED_EVENT = "shiki:org-templates-changed";

function notifyOrgTemplatesChanged(): void {
  if (typeof window !== "undefined") window.dispatchEvent(new Event(ORG_TEMPLATES_CHANGED_EVENT));
}

export async function listOrgTemplates(q?: string): Promise<OrgTemplate[]> {
  const res = await apiFetch(`/store/org-templates${qs({ q })}`);
  return (await ok<{ items: OrgTemplate[] }>(res, "組織のテンプレートの読み込み")).items;
}

export async function getOrgTemplate(id: string): Promise<OrgTemplate> {
  const res = await apiFetch(`/store/org-templates/${encodeURIComponent(id)}`);
  return ok<OrgTemplate>(res, "テンプレートの読み込み");
}

/// ドライブのファイルを組織のテンプレートにする（同じファイルを出し直すと置き換わる）。
export async function publishOrgTemplate(input: {
  fileId: string;
  title: string;
  description: string;
}): Promise<OrgTemplate> {
  const res = await apiFetch("/store/org-templates", {
    method: "POST",
    body: JSON.stringify({ file_id: input.fileId, title: input.title, description: input.description }),
  });
  if (res.status === 403) {
    throw new StoreApiError(403, null, "テンプレートにできるのは、ファイルの持ち主だけです。");
  }
  if (res.status === 400) {
    // 題・説明の長さは画面で先に確かめる。ここに来るのは形式が合わないとき（ほかの画面から形式を変えた等）。
    throw new StoreApiError(400, null, "テンプレートにできるのは Word・Excel・PowerPoint のファイルです。");
  }
  const out = await ok<OrgTemplate>(res, "テンプレートにする操作");
  notifyOrgTemplatesChanged();
  return out;
}

/// テンプレートから自分のドライブ（`parentId` が無ければマイドライブ）にファイルを作る。
export async function createFromOrgTemplate(
  id: string,
  parentId?: string | null,
): Promise<{ file_id: string; name: string }> {
  const res = await apiFetch(`/store/org-templates/${encodeURIComponent(id)}/use`, {
    method: "POST",
    body: JSON.stringify({ parent_id: parentId ?? null }),
  });
  return ok<{ file_id: string; name: string }>(res, "作成");
}

export async function withdrawOrgTemplate(id: string): Promise<void> {
  const res = await apiFetch(`/store/org-templates/${encodeURIComponent(id)}/withdraw`, { method: "POST" });
  if (!res.ok) await ok<never>(res, "取り下げ");
  notifyOrgTemplatesChanged();
}
