/// ストアのテンプレートから作る・ワークフローのひな形を自分用にコピーする（#1482）。
///
/// 作るのは既存の作成の口（ノート・スライド・テーブル・ワークフロー）で、呼ぶ人の権限で行う（ストアは中身を渡すだけ・
/// 認可の単一チョークポイントを迂回しない）。名前が重なったら「（2）」「（3）」… を付けて作り直す。

import { createNote } from "@/lib/notes-api";
import { createSlide } from "@/lib/slides-api";
import { createTable, type TableSchema } from "@/lib/data-api";
import { createWorkflow, type WorkflowIr } from "@/lib/workflow-api";
import { getStoreTemplate, getStoreWorkflow, type OrgTemplate, type TemplateDetail } from "@/lib/store-api";

import type { CreateKind } from "@/lib/home-modes";

/// ホームの作成モードの種類で選べるテンプレートの形式（ノートとスライドだけ・ほかは白紙だけ）。
export function templateFormatOf(kind: CreateKind): TemplateDetail["format"] | null {
  return kind === "note" ? "note" : kind === "slide" ? "slide" : null;
}

/// 社内のテンプレートを出す作成の種類（Word はドキュメント・Excel は表。PowerPoint を作る種類は無い）。
export function orgTemplateKindOf(kind: CreateKind): OrgTemplate["kind"] | null {
  return kind === "document" ? "document" : kind === "sheet" ? "spreadsheet" : null;
}

/// テンプレートから作ったファイルを添付して、AI に中身を書き換えてもらう発話（会話にもそのまま出る文）。
export function templateDraftPrompt(fileName: string, text: string): string {
  return `添付した「${fileName}」はテンプレートから作ったものです。構成と見た目はそのままに、次の内容に合わせて書き換えてください：${text.trim()}`;
}

/// 名前が重なったときに試す回数。
const MAX_NAME_TRIES = 20;

/// 重なったときの名前（1 回目はそのまま）。
export function numberedName(base: string, attempt: number): string {
  return attempt <= 1 ? base : `${base}（${attempt}）`;
}

/// ワークフローの参照名の番号つき（`^[a-z][a-z0-9-]{0,63}$` に収める）。
export function numberedWorkflowName(base: string, attempt: number): string {
  if (attempt <= 1) return base.slice(0, 64);
  const suffix = `-${attempt}`;
  return `${base.slice(0, 64 - suffix.length)}${suffix}`;
}

function isConflict(e: unknown): boolean {
  const status = (e as { status?: unknown } | null)?.status;
  return status === 409;
}

/// 409（名前の重なり）のあいだ、番号を変えて作り直す。
async function withNumberedName<T>(make: (attempt: number) => Promise<T>): Promise<T> {
  let last: unknown = null;
  for (let attempt = 1; attempt <= MAX_NAME_TRIES; attempt += 1) {
    try {
      return await make(attempt);
    } catch (e) {
      if (!isConflict(e)) throw e;
      last = e;
    }
  }
  throw last instanceof Error ? last : new Error("同じ名前のものが多すぎるため作れませんでした。");
}

/// 作ったものの開き先。
export type Created = { id: string; href: string; name: string };

/// テンプレートの詳細から作る（スライドは詳細に当てた配色のまま）。
export async function createFromTemplateDetail(
  detail: TemplateDetail,
  opts: { name?: string; parentId?: string | null } = {},
): Promise<Created> {
  const base = (opts.name ?? detail.file_name).trim() || detail.file_name;
  const body = detail.body;
  switch (body.kind) {
    case "slide":
      return withNumberedName(async (attempt) => {
        const name = numberedName(base, attempt);
        const node = await createSlide({ parentId: opts.parentId, name, content: body.content });
        return { id: node.id, href: `/slides/${node.id}`, name };
      });
    case "note":
      return withNumberedName(async (attempt) => {
        const name = numberedName(base, attempt);
        const node = await createNote({ parentId: opts.parentId, name, markdown: body.markdown });
        return { id: node.id, href: `/notes/${node.id}`, name };
      });
    case "table":
      return withNumberedName(async (attempt) => {
        const name = numberedName(base, attempt);
        const table = await createTable(name, body.schema as unknown as TableSchema);
        return { id: table.id, href: `/data/${table.id}`, name };
      });
  }
}

/// テンプレートの ID から作る（配色はスライドだけ）。
export async function createFromTemplate(
  id: string,
  opts: { theme?: string | null; name?: string; parentId?: string | null } = {},
): Promise<Created> {
  const detail = await getStoreTemplate(id, opts.theme ?? null);
  return createFromTemplateDetail(detail, opts);
}

/// ワークフローのひな形を自分用にコピーする（無効のまま作る・有効にするのは編集画面の同意から）。
export async function copyStoreWorkflow(id: string): Promise<Created> {
  const detail = await getStoreWorkflow(id);
  const ir = detail.ir as unknown as WorkflowIr & { name: string; display_name?: string };
  return withNumberedName(async (attempt) => {
    const name = numberedWorkflowName(ir.name, attempt);
    const display = numberedName(ir.display_name ?? detail.title, attempt);
    const saved = await createWorkflow({ ...ir, name, display_name: display });
    return { id: saved.id, href: `/workflows/${saved.id}`, name: display };
  });
}
