/// ストアの一覧と詳細で共用する言葉の整え方（#1482）: 頼み方の例の分け方・列の型・定期実行の言葉。

import { FIELD_TYPE_LABELS } from "@/lib/data-view";

/// 頼み方の例を「/コマンド」と本文に分ける（コマンドが無ければ本文だけ）。
export function splitExample(text: string): { command: string | null; body: string } {
  const m = /^(\/[^\s]+)\s*(.*)$/s.exec(text.trim());
  return m ? { command: m[1], body: m[2] } : { command: null, body: text.trim() };
}

/// 列の型の呼び名（データのテーブルの画面と同じ言葉）。
export function fieldTypeLabel(t: string): string {
  return (FIELD_TYPE_LABELS as Record<string, string>)[t] ?? t;
}

const WEEKDAYS: Record<string, string> = {
  "0": "日",
  "7": "日",
  "1": "月",
  "2": "火",
  "3": "水",
  "4": "木",
  "5": "金",
  "6": "土",
  SUN: "日",
  MON: "月",
  TUE: "火",
  WED: "水",
  THU: "木",
  FRI: "金",
  SAT: "土",
};

/// cron 式（5 フィールド）のよくある形を言葉にする（毎時・毎日・平日・毎週・毎月）。それ以外は式のまま。
export function cronLabel(expr: string): string {
  const f = expr.trim().split(/\s+/);
  if (f.length !== 5) return expr;
  const [mi, h, dom, mon, dow] = f;
  const num = (v: string) => /^\d+$/.test(v);
  if (!num(mi) || mon !== "*") return expr;
  if (h === "*" && dom === "*" && dow === "*") return `毎時 ${mi} 分`;
  if (!num(h)) return expr;
  const at = `${h}:${mi.padStart(2, "0")}`;
  const wd = WEEKDAYS[dow.toUpperCase()];
  if (dom === "*" && dow === "*") return `毎日 ${at}`;
  if (dom === "*" && (dow === "1-5" || dow.toUpperCase() === "MON-FRI")) return `平日 ${at}`;
  if (dom === "*" && wd) return `毎週${wd}曜 ${at}`;
  if (num(dom) && dow === "*") return `毎月 ${dom} 日 ${at}`;
  return expr;
}
