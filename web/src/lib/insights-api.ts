import type { components } from "@/generated/api";
import { apiFetch } from "@/lib/api";
import { ApiError } from "@/lib/admin-ai-api";

/// AI 活用分析（#751）と回答の評価の API。型は OpenAPI(utoipa) からの生成物。
export type InsightsOverview = components["schemas"]["Overview"];
export type InsightsAdoption = components["schemas"]["Adoption"];
export type InsightsPerson = components["schemas"]["PersonRow"];
export type InsightsUseCases = components["schemas"]["UseCases"];
export type InsightsImpact = components["schemas"]["Impact"];
export type SearchMisses = components["schemas"]["SearchMisses"];
export type MissCase = components["schemas"]["MissCase"];
export type InsightDepartment = components["schemas"]["InsightDepartment"];
export type InsightSettings = components["schemas"]["InsightSettingsDto"];
export type UpdateInsightSettings = components["schemas"]["UpdateInsightSettingsRequest"];
export type FeedbackItem = components["schemas"]["FeedbackItem"];
export type FeedbackRating = components["schemas"]["FeedbackRating"];
export type FeedbackCategory = components["schemas"]["FeedbackCategory"];
export type FileDiagnosis = components["schemas"]["FileDiagnosis"];
export type MissStage = components["schemas"]["MissStage"];
export type MissedDocs = components["schemas"]["MissedDocs"];
export type ThreadFeedback = components["schemas"]["ThreadFeedbackResponse"];

async function json<T>(res: Response): Promise<T> {
  if (!res.ok) {
    let detail = "";
    try {
      detail = ((await res.json()) as { detail?: string }).detail ?? "";
    } catch {
      // 本文が JSON でない
    }
    const fallback =
      res.status === 403 ? "組織の管理者だけが使えます" : `エラーが発生しました（${res.status}）`;
    throw new ApiError(res.status, detail || fallback);
  }
  return (await res.json()) as T;
}

/// 期間と部署（日付は日本時間・両端含む）。
export type InsightsQuery = { from: string; to: string; dept?: string };

function qs(q: InsightsQuery): string {
  const p = new URLSearchParams({ from: q.from, to: q.to });
  if (q.dept) p.set("dept", q.dept);
  return p.toString();
}

export async function fetchOverview(q: InsightsQuery): Promise<InsightsOverview> {
  return json(await apiFetch(`/org-admin/insights/overview?${qs(q)}`));
}

export async function fetchAdoption(q: InsightsQuery): Promise<InsightsAdoption> {
  return json(await apiFetch(`/org-admin/insights/adoption?${qs(q)}`));
}

/// 個人別（組織の設定でオフなら 403）。
export async function fetchPeople(q: InsightsQuery): Promise<InsightsPerson[]> {
  return json(await apiFetch(`/org-admin/insights/people?${qs(q)}`));
}

export async function fetchUseCases(q: InsightsQuery): Promise<InsightsUseCases> {
  return json(await apiFetch(`/org-admin/insights/use-cases?${qs(q)}`));
}

export async function fetchImpact(q: InsightsQuery): Promise<InsightsImpact> {
  return json(await apiFetch(`/org-admin/insights/impact?${qs(q)}`));
}

export async function fetchInsightDepartments(): Promise<InsightDepartment[]> {
  return json(await apiFetch("/org-admin/insights/departments"));
}

export async function fetchInsightSettings(): Promise<InsightSettings> {
  return json(await apiFetch("/org-admin/insights/settings"));
}

export async function updateInsightSettings(body: UpdateInsightSettings): Promise<InsightSettings> {
  return json(
    await apiFetch("/org-admin/insights/settings", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    }),
  );
}

/// 自分がこの会話で付けた評価と、期待した文書を選べるか。
export async function fetchThreadFeedback(threadId: string): Promise<ThreadFeedback> {
  return json<ThreadFeedback>(await apiFetch(`/threads/${encodeURIComponent(threadId)}/feedback`));
}

/// 1 回に選べる期待した文書の上限（API の `MAX_DIAGNOSE_FILES` と同じ）。
export const MAX_EXPECTED_DOCS = 5;

/// 👎「見つからなかった」に、出てほしかった文書を付けて診断する。
export async function diagnoseExpectedDocs(
  threadId: string,
  messageId: string,
  fileIds: string[],
): Promise<FileDiagnosis[]> {
  const res = await apiFetch(
    `/threads/${encodeURIComponent(threadId)}/messages/${encodeURIComponent(messageId)}/feedback/expected`,
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ file_ids: fileIds }),
    },
  );
  if (res.status === 403) throw new ApiError(403, "組織の設定でこの機能は使えません");
  if (res.status === 404) throw new ApiError(404, "選んだ文書の中に、開けないものがありました");
  return (await json<{ items: FileDiagnosis[] }>(res)).items;
}

/// 見つけられなかった文書の集計（管理者）。部署では絞れない。
/// 検索の取りこぼし（件数の推移・原因の内訳・事例の trace_id。検索語・本文・検索した人は含まない）。
export async function fetchSearchMisses(q: InsightsQuery): Promise<SearchMisses> {
  return json(await apiFetch(`/org-admin/insights/search-misses?${qs(q)}`));
}

export async function fetchMissedDocuments(q: InsightsQuery): Promise<MissedDocs> {
  return json(await apiFetch(`/org-admin/insights/missed-documents?${qs({ from: q.from, to: q.to })}`));
}

/// 診断の段階 → 本人に見せる一言（`dropped` は権限の再確認で外れた場合を含むので出さない）。
///
/// 診断は👎の後に「現在の状態で」もう一度検索した結果で、回答したときの検索を再現したものではない
/// （回答後に取り込まれた文書も見つかりうる）。なので回答時の検索・生成の原因を断定する言い方にしない。
export const MISS_STAGE_MESSAGES: Record<MissStage, string | null> = {
  not_indexed: "現在、この文書は検索の対象になっていません（形式に対応していないか、中身を読み取れません）",
  indexing: "現在、この文書は検索の準備中です",
  index_failed: "現在、この文書は検索の準備に失敗しています",
  not_retrieved: "今回の再検索では、候補に入りませんでした（質問との関連が低いと判断されました）",
  dropped: null,
  outside_rerank_pool: "今回の再検索では、候補に入りましたが上位に届きませんでした",
  below_min_score: "今回の再検索では、関連が低いとして外されました",
  outside_top_k: "今回の再検索では、上位の件数に入りませんでした",
  included: "今回の再検索では見つかりました。回答時に使われたかは分かりません。",
};

/// 診断欄の注記。結果が回答時の検索ではないことを、結果の前に示す。
export const DIAGNOSIS_SCOPE_NOTE =
  "現在の状態でもう一度検索した結果です。回答したときの検索結果とは異なることがあります。";

/// 管理画面の段階の名前（短い）。どれも👎の後に再検索した時点の結果。
export const MISS_STAGE_LABELS: Record<MissStage, string> = {
  not_indexed: "検索の対象外",
  indexing: "準備中",
  index_failed: "準備に失敗",
  not_retrieved: "候補に入らない",
  dropped: "確認で除外",
  outside_rerank_pool: "上位に届かない",
  below_min_score: "関連が低い",
  outside_top_k: "件数の外",
  included: "再検索で見つかった",
};

export async function setMessageFeedback(
  threadId: string,
  messageId: string,
  rating: FeedbackRating,
  category?: FeedbackCategory | null,
): Promise<void> {
  const res = await apiFetch(
    `/threads/${encodeURIComponent(threadId)}/messages/${encodeURIComponent(messageId)}/feedback`,
    {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ rating, category: category ?? null }),
    },
  );
  if (!res.ok) await json(res);
}

export async function clearMessageFeedback(threadId: string, messageId: string): Promise<void> {
  const res = await apiFetch(
    `/threads/${encodeURIComponent(threadId)}/messages/${encodeURIComponent(messageId)}/feedback`,
    { method: "DELETE" },
  );
  if (!res.ok) await json(res);
}

/// 👎 の理由（API の FeedbackCategory と同じ集合・表示順）。
export const FEEDBACK_REASONS: { value: FeedbackCategory; label: string }[] = [
  { value: "inaccurate", label: "内容が不正確" },
  { value: "not_found", label: "社内の情報が見つからない" },
  { value: "not_followed", label: "指示どおりでない" },
  { value: "slow", label: "遅い" },
  { value: "how_to", label: "やり方がわからなかった" },
  { value: "other", label: "その他" },
];
