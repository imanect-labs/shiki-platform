/// 図の部品（棒グラフ・工程表）の値の読み書き（砂箱側）。
///
/// 値は style ではなくクラスが持つ（design.ts の chartCss が h-/w- を 5% 刻み、from-/span- を
/// 12 列で生成する）。ここでは選択要素から対象の部品を探し、クラスを差し替えるだけにする。

import type { Component } from "grapesjs";
import type { FigureState } from "./bridge";

const BAR_MIN = 5;
const BAR_MAX = 100;
const BAR_STEP = 5;
const GANTT_COLS = 12;

const hasClass = (cmp: Component, name: string): boolean => (cmp.getClasses() as string[]).includes(name);

/// 接頭辞付きの値クラス（`h-70` など）の値。無ければ null。
function classValue(cmp: Component, prefix: string): number | null {
  for (const name of cmp.getClasses() as string[]) {
    const m = new RegExp(`^${prefix}-(\\d{1,3})$`).exec(name);
    if (m) return Number(m[1]);
  }
  return null;
}

/// 接頭辞付きの値クラスを 1 つに置き換える。
function setClassValue(cmp: Component, prefix: string, value: number) {
  const stale = (cmp.getClasses() as string[]).filter((n: string) => new RegExp(`^${prefix}-\\d{1,3}$`).test(n));
  if (stale.length) cmp.removeClass(stale);
  cmp.addClass(`${prefix}-${value}`);
}

const firstChild = (cmp: Component, cls: string): Component | null =>
  cmp.components().find((c: Component) => hasClass(c, cls)) ?? null;

/// 選択要素が指す棒（縦棒の chart-bar は h-、横棒の hbar-fill は w-）。列ごと選んでも中の棒を指す。
function barOf(cmp: Component): { bar: Component; prefix: "h" | "w" } | null {
  if (hasClass(cmp, "chart-bar")) return { bar: cmp, prefix: "h" };
  if (hasClass(cmp, "hbar-fill")) return { bar: cmp, prefix: "w" };
  const col = hasClass(cmp, "chart-col") ? cmp : hasClass(cmp, "hbar") ? cmp : cmp.parent();
  if (!col) return null;
  const vbar = hasClass(col, "chart-col") ? firstChild(col, "chart-bar") : null;
  if (vbar) return { bar: vbar, prefix: "h" };
  const hbar = hasClass(col, "hbar") ? firstChild(col, "hbar-fill") : null;
  return hbar ? { bar: hbar, prefix: "w" } : null;
}

/// 選択要素が工程表の帯（gantt-row の子で、行見出しでないもの）なら返す。
function ganttCellOf(cmp: Component): Component | null {
  const row = cmp.parent();
  if (!row || !hasClass(row, "gantt-row") || hasClass(cmp, "gantt-label")) return null;
  return cmp;
}

/// 選択要素を含むグラフ（chart / hbars）。
function chartOf(cmp: Component): Component | null {
  let at: Component | undefined = cmp;
  for (let i = 0; at && i < 4; i++, at = at.parent()) {
    if (hasClass(at, "chart") || hasClass(at, "hbars")) return at;
  }
  return null;
}

/// 棒の長さとして描かれている値。CSS に規則がある値（5〜100 の 5 刻み）だけを読み、それ以外
/// （クラス無し・`h-0`・`h-72` など）は規則の無い既定の長さ（50%）として扱う＝見えているとおりに出す。
function drawnBar(cmp: Component, prefix: string): number {
  const v = classValue(cmp, prefix);
  return v !== null && v >= BAR_MIN && v <= BAR_MAX && v % BAR_STEP === 0 ? v : 50;
}

/// 工程表の帯の開始列・列数（規則の無い値はクラス無しと同じ 1 として扱う）。
function drawnCell(cmp: Component): { from: number; span: number } {
  const inCols = (v: number | null) => (v !== null && v >= 1 && v <= GANTT_COLS ? v : 1);
  return { from: inCols(classValue(cmp, "from")), span: inCols(classValue(cmp, "span")) };
}

/// 目盛りの文字の上限（親の検証と同じ。長い文字は末尾を「…」にする）。
const LABEL_MAX = 24;

/// 工程表の目盛りの行（gantt-scale）のうち、列 col を覆うセルの文字。無ければ null。
function scaleLabel(cell: Component, col: number): string | null {
  const row = cell.parent();
  const gantt = row?.parent();
  const scale = gantt ? firstChild(gantt, "gantt-scale") : null;
  if (!scale || scale === row) return null;
  for (const c of scale.components().models) {
    if (hasClass(c, "gantt-label")) continue;
    const { from, span } = drawnCell(c);
    if (col < from || col >= from + span) continue;
    const text = (c.getEl()?.textContent ?? "").replace(/\s+/g, " ").trim();
    if (!text) return null;
    return text.length > LABEL_MAX ? `${text.slice(0, LABEL_MAX - 1)}…` : text;
  }
  return null;
}

const clampInt = (v: number, min: number, max: number) => Math.min(max, Math.max(min, Math.round(v)));

/// グラフの値の文字（chart-value / hbar-value）か。
export const isFigureValue = (cmp: Component): boolean =>
  (hasClass(cmp, "chart-value") || hasClass(cmp, "hbar-value")) && chartOf(cmp) !== null;

export function readFigure(cmp: Component): FigureState | null {
  const bar = barOf(cmp);
  const cell = ganttCellOf(cmp);
  const chart = chartOf(cmp);
  if (!bar && !cell && !chart) return null;
  const drawn = cell ? drawnCell(cell) : null;
  return {
    bar: bar ? drawnBar(bar.bar, bar.prefix) : null,
    from: drawn ? drawn.from : null,
    span: drawn ? drawn.span : null,
    fromLabel: cell && drawn ? scaleLabel(cell, drawn.from) : null,
    endLabel: cell && drawn ? scaleLabel(cell, Math.min(GANTT_COLS, drawn.from + drawn.span - 1)) : null,
    fit: chart !== null,
    fittable: chart !== null && fitPlan(chart) !== null,
  };
}

/// 棒の長さ・帯の位置を増減する（増減で送るのは、連打で古い値を基準に上書きしないため）。
/// 範囲外は丸め、帯は 12 列からはみ出さないよう期間を詰める。
export function stepFigure(cmp: Component, by: { bar?: number; from?: number; span?: number }) {
  const step = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? Math.round(v) : 0);
  const bar = barOf(cmp);
  if (bar && step(by.bar) !== 0) {
    const v = drawnBar(bar.bar, bar.prefix) + step(by.bar) * BAR_STEP;
    setClassValue(bar.bar, bar.prefix, clampInt(v, BAR_MIN, BAR_MAX));
  }
  const cell = ganttCellOf(cmp);
  if (cell && (step(by.from) !== 0 || step(by.span) !== 0)) {
    const now = drawnCell(cell);
    const from = clampInt(now.from + step(by.from), 1, GANTT_COLS);
    const span = clampInt(now.span + step(by.span), 1, GANTT_COLS - from + 1);
    setClassValue(cell, "from", from);
    setClassValue(cell, "span", span);
  }
}

/// 値の文字列を、比べられる数と単位に分ける（全角数字・桁区切りを読む）。負の値（`-`・`▲`・`△`・`−`）
/// と数の無い文字列は null（棒の長さで表せない）。
export function parseFigureValue(text: string): { n: number; unit: string } | null {
  const half = text.replace(/[０-９．，]/g, (ch) => String.fromCharCode(ch.charCodeAt(0) - 0xfee0)).trim();
  const m = /^([^\d]*?)(\d[\d,]*(?:\.\d+)?)(.*)$/.exec(half);
  if (!m || /[-▲△−]/.test(m[1])) return null;
  const n = Number(m[2].replace(/,/g, ""));
  return Number.isFinite(n) ? { n, unit: `${m[1]}|${m[3]}`.replace(/\s+/g, "") } : null;
}

/// グラフの各列の棒と、数値の比から決めた長さ。値が読めない・負・単位が揃わない（万円と億円など）
/// 列が 1 つでもあれば null（一部だけ揃えて誤った比を描かない）。
function fitPlan(chart: Component): { bar: Component; prefix: "h" | "w"; value: number }[] | null {
  const vertical = hasClass(chart, "chart");
  const prefix = vertical ? "h" : "w";
  const cols = chart.components().filter((c: Component) => hasClass(c, vertical ? "chart-col" : "hbar"));
  const rows = cols.map((col: Component) => {
    const value = firstChild(col, vertical ? "chart-value" : "hbar-value");
    return {
      bar: firstChild(col, vertical ? "chart-bar" : "hbar-fill"),
      v: parseFigureValue(value?.getEl()?.textContent ?? ""),
    };
  });
  if (!rows.length || rows.some((r) => !r.bar || !r.v)) return null;
  if (new Set(rows.map((r) => r.v?.unit)).size > 1) return null;
  const max = Math.max(...rows.map((r) => r.v?.n ?? 0));
  if (!(max > 0)) return null;
  return rows.map((r) => ({
    bar: r.bar as Component,
    prefix,
    value: clampInt((((r.v?.n ?? 0) / max) * BAR_MAX) / BAR_STEP, BAR_MIN / BAR_STEP, BAR_MAX / BAR_STEP) * BAR_STEP,
  }));
}

/// グラフの棒の長さを、各列の数値（chart-value / hbar-value）の比に合わせる（最大 = 100・5% 刻み）。
export function fitFigure(cmp: Component): boolean {
  const chart = chartOf(cmp);
  const plan = chart ? fitPlan(chart) : null;
  if (!plan) return false;
  for (const p of plan) setClassValue(p.bar, p.prefix, p.value);
  return true;
}
