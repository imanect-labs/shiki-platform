/// スライド API クライアント（Task 11.1・design §4.8.3）。型は OpenAPI 生成（@/generated/api）。

import { apiFetch } from "@/lib/api";
import type { components } from "@/generated/api";

export type NodeResponse = components["schemas"]["NodeResponse"];

/// スライドドキュメント（正規化 JSON）の 1 枚。サーバの collab::slide::model と対。
export interface SlideData {
  id: string;
  html: string;
  notes: string;
  bg: Record<string, unknown> | null;
  /// 発表で飛ばす（非表示スライド）。プレゼンでは送らず、pptx では非表示スライドになる。
  hidden: boolean;
}

/// スライド（.slide ファイル）を作成する。content 省略時はタイトル 1 枚。
export async function createSlide(input: {
  parentId?: string | null;
  name: string;
  content?: unknown;
}): Promise<NodeResponse> {
  const res = await apiFetch("/slides", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      parent_id: input.parentId ?? null,
      name: input.name,
      content: input.content ?? null,
    }),
  });
  if (!res.ok) {
    throw new Error(`スライドの作成に失敗しました (${res.status})`);
  }
  return (await res.json()) as NodeResponse;
}

export type ImportSlideResponse = components["schemas"]["ImportSlideResponse"];

/// pptx を自前スライド（.slide）に取り込む（#2038・元の見た目のまま絶対配置）。
/// 置き場所は既定で pptx と同じフォルダ（書けなければドライブの最上位）。画像は「<名前> の画像」に置く。
export async function importSlide(input: { fileId: string }): Promise<ImportSlideResponse> {
  const res = await apiFetch("/slides/import", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ file_id: input.fileId }),
  });
  if (!res.ok) throw new Error(importErrorText(res.status));
  return (await res.json()) as ImportSlideResponse;
}

/// 取り込みの失敗の伝え方（サーバの本文は理由を含まないので、ステータスで言い分ける）。
function importErrorText(status: number): string {
  switch (status) {
    case 400:
      return "PowerPoint（.pptx）として取り込めませんでした。壊れているか、大きすぎる（50MB まで）か、中身が多すぎる可能性があります。";
    case 403:
      return "この場所にスライドを作る権限がありません。";
    case 404:
      return "ファイルが見つかりません。";
    case 503:
      return "変換が混み合っているか、変換サービスに届きませんでした。少し待ってからやり直してください。";
    default:
      return `取り込めませんでした (${status})`;
  }
}

/// 取り込めなかったもの（グラフなど）を 1 行で伝える。無ければ undefined。
export function importSkippedText(report: ImportSlideResponse["report"]): string | undefined {
  if (report.skipped.length === 0) return undefined;
  const parts = report.skipped.map((s) => {
    const pages = s.slides.slice(0, 5).join("・") + (s.slides.length > 5 ? " ほか" : "");
    return `${s.label}（${pages} 枚目）`;
  });
  return `そのままは取り込めなかったもの: ${parts.join("、")}`;
}
