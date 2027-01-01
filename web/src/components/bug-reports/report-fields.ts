import type { components } from "@/generated/api";

export type Content = components["schemas"]["ReportContent"];
export type Category = Content["category"];
type FieldKey = Exclude<keyof Content, "category">;
type Field = { key: FieldKey; input: string; preview: string };

/** 選択肢の並び順。一覧・確認・詳細も同じ呼び名を使う。 */
export const CATEGORIES: Record<Category, string> = {
  bug: "うまく動かない",
  usage: "使い方で困っている",
  other: "その他",
  feature_request: "機能の要望",
};

const TROUBLE_FIELDS: readonly Field[] = [
  { key: "title", input: "題名", preview: "題名" },
  { key: "symptom", input: "どのようなことが起きましたか", preview: "症状" },
  { key: "steps_tried", input: "試したこと", preview: "試したこと" },
  {
    key: "expected_behavior",
    input: "本来どう動いてほしいですか",
    preview: "期待する動作",
  },
];
const REQUEST_FIELDS: readonly Field[] = [
  {
    key: "title",
    input: "欲しい機能をひとことで",
    preview: "欲しい機能をひとことで",
  },
  { key: "symptom", input: "やりたかったこと", preview: "やりたかったこと" },
  {
    key: "expected_behavior",
    input: "どうなるとうれしいか",
    preview: "どうなるとうれしいか",
  },
  {
    key: "steps_tried",
    input: "今はどうしているか（書かなくてもよい）",
    preview: "今はどうしているか",
  },
];

/** 入力・確認・詳細で使う、種別ごとの欄の並びと見出し。 */
export function fieldsFor(category: Category): readonly Field[] {
  return category === "feature_request" ? REQUEST_FIELDS : TROUBLE_FIELDS;
}

/** 本文の共有と本人の同意が無ければ送れない種別か（判定の正はサーバー）。 */
export function requiresContent(category: Category): boolean {
  return category === "feature_request";
}

/** 本文を共有しない報告に自動で入れる題名。 */
export const CATEGORY_ONLY_TITLE = "不具合報告（カテゴリのみ）";

/** 種別を変える。自動で入った題名は、本文が要る種別へ持ち越さない（利用者に書いてもらう）。 */
export function withCategory(content: Content, category: Category): Content {
  return requiresContent(category) && content.title === CATEGORY_ONLY_TITLE
    ? { ...content, category, title: "" }
    : { ...content, category };
}

/** 本人が提出した後に、下書きへ戻して内容を変えたか。共有しなかった本文は提出に残らないので種別で見る。 */
export function editedAfterSubmission(
  current: Content,
  submitted: Content,
  shared: boolean,
): boolean {
  return (
    current.category !== submitted.category ||
    (shared &&
      fieldsFor(current.category).some(
        ({ key }) => current[key] !== submitted[key],
      ))
  );
}
