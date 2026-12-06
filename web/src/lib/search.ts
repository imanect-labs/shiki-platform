/// 文書検索（permission-aware RAG）API クライアント。生成型のみ使用（手書き型禁止）。
import type { components } from "@/generated/api";

import { apiFetch } from "./api";
import { measureSearch } from "./client-timing";

export type SearchRequest = components["schemas"]["SearchRequest"];
export type SearchResponse = components["schemas"]["SearchResponse"];
export type SearchResult = components["schemas"]["SearchResult"];
export type SearchDebug = components["schemas"]["SearchDebug"];
export type SearchMode = components["schemas"]["SearchMode"];

export class SearchApiError extends Error {
  constructor(
    public status: number,
    message: string,
    /// 応答本文の `code`（BFF の中継が上流に届かないときの `upstream_unavailable` など）。無ければ null。
    public code: string | null = null,
    /// `Retry-After`（秒）。無い・読めないときは null。
    public retryAfterSec: number | null = null,
  ) {
    super(message);
    this.name = "SearchApiError";
  }
}

/// 応答本文の `code` を読む（JSON でない・`code` が無いときは null）。
async function errorCode(res: Response): Promise<string | null> {
  try {
    const body = (await res.json()) as { code?: unknown } | null;
    return typeof body?.code === "string" ? body.code : null;
  } catch {
    return null;
  }
}

/// `POST /search`。403/503 等はステータス付きエラーにして UI 側で文言を出し分ける。
/// ブラウザでの受信時間を問い合わせ番号つきで記録する（`lib/client-timing.ts`）。
export async function searchDocuments(req: SearchRequest): Promise<SearchResponse> {
  const send = () =>
    apiFetch("/search", {
      method: "POST",
      readOnly: true,
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(req),
    });
  return measureSearch("content_search", send, readSearchResponse);
}

async function readSearchResponse(res: Response): Promise<SearchResponse> {
  if (!res.ok) {
    const message =
      res.status === 503
        ? "検索基盤が起動中か無効化されています。しばらくして再試行してください。"
        : `検索に失敗しました（HTTP ${res.status}）`;
    const retryAfter = Number(res.headers.get("retry-after"));
    throw new SearchApiError(
      res.status,
      message,
      await errorCode(res),
      Number.isFinite(retryAfter) && retryAfter > 0 ? retryAfter : null,
    );
  }
  return (await res.json()) as SearchResponse;
}
