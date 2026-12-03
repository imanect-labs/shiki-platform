/// ストアの「何を任せたいですか？」から、AI に組み合わせを相談する（#1482）。
///
/// 新しいチャットを始め、最初の発話に「やりたいこと」と、ストアにあるもの（テンプレート・ワークフロー・公式スキル）の
/// 題と要約を**見える本文として**載せる。隠れた指示は足さない（会話にもそのまま表示される・利用者が送った文）。
/// AI はこの一覧から合うものを選んで使い方を答える。作る・コピーする・追加するのはストアの画面で利用者が行う。

import { createThread } from "@/lib/chat-api";
import { stashPending } from "@/lib/pending-message";
import { storageScopeGeneration } from "@/lib/user-storage";
import {
  listSkillGuides,
  listStoreTemplates,
  listStoreWorkflows,
  type SkillGuide,
  type TemplateSummary,
  type WorkflowTemplateSummary,
} from "@/lib/store-api";

const FORMAT: Record<TemplateSummary["format"], string> = { slide: "スライド", note: "ノート", table: "テーブル" };

/// 相談の本文（やりたいこと＋ストアの一覧）。
export function consultText(
  want: string,
  templates: TemplateSummary[],
  workflows: WorkflowTemplateSummary[],
  skills: SkillGuide[],
): string {
  const lines = [
    `やりたいこと: ${want.trim()}`,
    "",
    "ストアにある次のものから、これに合うものを選んで、組み合わせ方と最初の一歩を短く提案してください。合うものが無ければ、そう言ってください。",
    "",
    "【テンプレート】",
    ...templates.map((t) => `- ${t.title}（${FORMAT[t.format]}）: ${t.summary}`),
    "",
    "【ワークフロー】",
    ...workflows.map((w) => `- ${w.title}（${w.trigger.label}）: ${w.summary}`),
    "",
    "【スキル】",
    ...skills.map((s) => `- ${s.title}: ${s.summary}`),
  ];
  return lines.join("\n");
}

/// 相談のチャットを始め、開く先（`/c/{id}`）を返す。
export async function startStoreConsult(want: string): Promise<string> {
  const startedAt = storageScopeGeneration();
  const [templates, workflows, skills] = await Promise.all([
    listStoreTemplates(),
    listStoreWorkflows(),
    listSkillGuides(),
  ]);
  const text = consultText(want, templates, workflows, skills);
  const title = `ストアで相談: ${want.trim()}`.slice(0, 60);
  const thread = await createThread(title, false);
  stashPending(thread.id, { text, attachments: [] }, startedAt);
  return `/c/${thread.id}`;
}
