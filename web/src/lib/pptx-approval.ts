/// 見本から PowerPoint を作るツール（`pptx.create`）の、承認する中身を読む。
///
/// 承認の要求には、サーバの検査に通って確定した中身がそのまま載る（`crates/chat/src/pptx_tool/confirmed.rs` が正）。
/// 承認の後に作るファイルの中身も同じもの。形が違うもの（画面とサーバの版が違うなど）は null にし、
/// 画面は承認を押せなくする。

export type PptxApproval = {
  name: string;
  page: number;
  templateName: string;
  parentId: string | null;
  dataName: string | null;
  texts: { slot: string; text: string; unsourced: string[] }[];
  /// SQL で資料から引いた値。`shown` は、値を入れた後の紙の上の文（入る箇所ごと）。
  dataValues: { name: string; value: string; shown: string[] }[];
  /// AI が会話から写した値。
  spokenValues: { name: string; value: string; shown: string[] }[];
  tables: { slot: string; columns: string[]; rows: string[][] }[];
  pictures: { slot: string; name: string; alt: string }[];
  notes: string[];
};

function record(v: unknown): Record<string, unknown> {
  return typeof v === "object" && v !== null ? (v as Record<string, unknown>) : {};
}
function list(v: unknown): Record<string, unknown>[] {
  return Array.isArray(v) ? v.map(record) : [];
}
function str(v: unknown): string {
  return typeof v === "string" ? v : "";
}
function strings(v: unknown): string[] {
  return Array.isArray(v) ? v.map(str) : [];
}

/// 共有した会話の相手に届いた、伏せた承認の要求か（中身は頼んだ人にだけ届く）。
export function isWithheld(input: unknown): boolean {
  return record(input).withheld === true;
}

export function pptxApproval(input: unknown): PptxApproval | null {
  const p = record(input);
  const sources = record(p.sources);
  if (typeof p.name !== "string" || typeof sources.template_name !== "string") return null;
  if (![p.texts, p.values, p.tables, p.pictures, p.notes].every(Array.isArray)) return null;
  const wellFormed =
    list(p.texts).every((t) => typeof t.slot === "string" && typeof t.text === "string") &&
    list(p.values).every((v) => typeof v.name === "string" && typeof v.value === "string") &&
    list(p.tables).every((t) => Array.isArray(t.columns) && Array.isArray(t.rows) && t.rows.every(Array.isArray));
  if (!wellFormed) return null;
  const pictureNames = list(sources.pictures).map((s) => str(s.name));
  const values = list(p.values).map((v) => ({
    name: str(v.name),
    value: str(v.value),
    shown: strings(v.shown),
    origin: str(v.origin),
  }));
  const plain = ({ name, value, shown }: (typeof values)[number]) => ({ name, value, shown });
  return {
    name: p.name,
    page: typeof p.page === "number" ? p.page : 1,
    templateName: sources.template_name,
    parentId: typeof p.parent_id === "string" ? p.parent_id : null,
    dataName: str(record(p.data).name) || null,
    texts: list(p.texts).map((t) => ({ slot: str(t.slot), text: str(t.text), unsourced: strings(t.unsourced) })),
    // 出どころの分からない値は、確かめてもらう側（会話から）に入れる。
    dataValues: values.filter((v) => v.origin === "data").map(plain),
    spokenValues: values.filter((v) => v.origin !== "data").map(plain),
    tables: list(p.tables).map((t) => ({
      slot: str(t.slot),
      columns: strings(t.columns),
      rows: Array.isArray(t.rows) ? t.rows.map(strings) : [],
    })),
    pictures: list(p.pictures).map((x, i) => ({
      slot: str(x.slot),
      name: pictureNames[i] || "（名前なし）",
      alt: str(x.alt),
    })),
    notes: strings(p.notes),
  };
}
