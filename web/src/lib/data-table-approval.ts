/// テーブルを作る・直す道具（`data_table_create` / `data_table_update`・T05）の承認カードの中身を、道具の入力から
/// 利用者の言葉で組む（内部のキー・JSON を見せない）。表示だけで、実行してよいかはサーバが改めて確かめる。
///
/// 入力の形は `crates/chat/src/data_table_tool/spec.rs`（列は表示名 `name`・型 `type`、状態の進め方は
/// `status.{field, states, transitions[{from, to, who}]}`）。

export type ColumnLine = { name: string; type: string; notes: string[] };
export type TransitionLine = { from: string; to: string; who: string };
export type TableApproval = {
  columns: ColumnLine[];
  status: { field: string; states: string[]; transitions: TransitionLine[] } | null;
};

/// 列の型の呼び名（道具の語彙 → 利用者の言葉）。
const TYPE_LABEL: Record<string, string> = {
  text: "文字",
  number: "数値",
  date: "日付",
  datetime: "日時",
  select: "単一選択",
  multi_select: "複数選択",
  user: "ユーザー",
  user_ref: "ユーザー",
  role: "部署",
  role_ref: "部署",
  created_by: "作成者",
};

type Raw = Record<string, unknown>;

const obj = (v: unknown): Raw | null => (v && typeof v === "object" && !Array.isArray(v) ? (v as Raw) : null);
const text = (v: unknown): string | null => (typeof v === "string" && v.trim() ? v.trim() : null);
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const texts = (v: unknown): string[] => list(v).map(text).filter((s): s is string => s !== null);

/// モデルが JSON の文字列で渡した配列・オブジェクトも 1 段だけ読む（道具の受け口と同じ）。
function parsed(v: unknown): unknown {
  if (typeof v !== "string") return v;
  try {
    return JSON.parse(v);
  } catch {
    return v;
  }
}

/// 参照名か表示名 → 表示名（今回の列・既存の列の両方から引く。引けなければそのまま）。
export type NameOf = (keyOrName: string) => string;

function whoText(w: unknown, nameOf: NameOf): string | null {
  if (w === "creator") return "レコードを作った人";
  if (w === "editors") return "編集できる人みんな";
  const o = obj(w);
  const role = text(o?.role);
  if (role) return `部署「${role}」の人`;
  const field = text(o?.field);
  if (field) return `列「${nameOf(field)}」に入っている人`;
  return null;
}

/// 承認カードの中身を組む。`existing` は直すときの既存の列（参照名 → 表示名）。
export function tableApproval(input: unknown, existing: Record<string, string> = {}): TableApproval {
  const p = obj(input) ?? {};
  const rawColumns = list(parsed(p.columns ?? p.add_columns));
  const names: Record<string, string> = { ...existing };
  const columns: ColumnLine[] = [];
  for (const c of rawColumns) {
    const o = obj(c);
    const name = text(o?.name);
    if (!o || !name) continue;
    const key = text(o.key);
    if (key) names[key] = name;
    const type = text(o.type) ?? "";
    const notes: string[] = [];
    if (o.required === true) notes.push("必須");
    if (o.unique === true) notes.push("重複なし");
    const options = texts(o.options);
    if (options.length) notes.push(`選択肢: ${options.join("・")}`);
    columns.push({ name, type: TYPE_LABEL[type] ?? type, notes });
  }
  const nameOf: NameOf = (k) => names[k] ?? k;
  const st = obj(parsed(p.status));
  let status: TableApproval["status"] = null;
  const field = text(st?.field);
  if (st && field) {
    let states = texts(st.states);
    if (!states.length) {
      // 状態を省略したら状態の列の選択肢の順（道具と同じ）。
      const col = rawColumns.map(obj).find((c) => c && (text(c.key) === field || text(c.name) === field));
      states = texts(col?.options);
    }
    const transitions = list(st.transitions).flatMap((t) => {
      const o = obj(t);
      const from = text(o?.from);
      const to = text(o?.to);
      if (!o || !from || !to) return [];
      const who = list(o.who)
        .map((w) => whoText(w, nameOf))
        .filter((s): s is string => s !== null);
      return [{ from, to, who: who.length ? who.join("・") : "（未指定）" }];
    });
    status = { field: nameOf(field), states, transitions };
  }
  return { columns, status };
}
