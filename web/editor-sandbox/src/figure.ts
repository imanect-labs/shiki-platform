/// 図の部品（棒グラフ・折れ線・構成比・工程表）の値の読み書き（砂箱側）。
///
/// 値は style ではなくクラスが持つ（design.ts の chartCss が h-/w- を 1 刻み、from-/span- を
/// 12 列まで生成する）。ここでは選択要素から対象の部品を探し、クラスを差し替えるだけにする。

import type { Component } from "grapesjs";
import {
  CHART_KINDS,
  CHART_PARTS,
  CHART_TARGET,
  type ChartData,
  readChart,
  SHARE_START_PREFIX,
  scaleChart,
  sharesFor,
} from "../../src/lib/slides/chart-data";
import type { FigureState, MilestoneState } from "./bridge";

const BAR_MIN = 1;
const BAR_MAX = 100;
/// 図の操作のボタン 1 回で動かす幅。長さは 1 刻みで描けるが、1 ずつでは目に見えて変わらない。
const BAR_NUDGE = 5;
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

/// 接頭辞付きの値クラスを 1 つに置き換える。value が null なら外すだけ（構成比の最初の片の始まりなど）。
function setClassValue(cmp: Component, prefix: string, value: number | null) {
  const stale = (cmp.getClasses() as string[]).filter((n: string) => new RegExp(`^${prefix}-\\d{1,3}$`).test(n));
  if (stale.length) cmp.removeClass(stale);
  if (value !== null) cmp.addClass(`${prefix}-${value}`);
}

const firstChild = (cmp: Component, cls: string): Component | null =>
  cmp.components().find((c: Component) => hasClass(c, cls)) ?? null;

const PARTS = CHART_KINDS.map((k) => CHART_PARTS[k]);
/// 長さを 1 本ずつ増減できる図（構成比の片は割合の合計が 100 に決まっているので、1 片だけは動かさない）。
const BAR_PARTS = PARTS.filter((p) => p !== CHART_PARTS.donut);

/// 選択要素が指す棒（縦棒の chart-bar・折れ線の line-dot は h-、横棒の hbar-fill は w-）。列ごと
/// 選んでも、列の中の部品（値・項目名）を選んでも、その列の棒を指す。
function barOf(cmp: Component): { bar: Component; prefix: string } | null {
  for (const p of BAR_PARTS) {
    if (hasClass(cmp, p.bar)) return { bar: cmp, prefix: p.prefix };
    const col = hasClass(cmp, p.item) ? cmp : cmp.parent();
    const bar = col && hasClass(col, p.item) ? firstChild(col, p.bar) : null;
    if (bar) return { bar, prefix: p.prefix };
  }
  return null;
}

/// 選択要素が工程表の帯（gantt-row の子で、行見出しでないもの）なら返す。
function ganttCellOf(cmp: Component): Component | null {
  const row = cmp.parent();
  if (!row || !hasClass(row, "gantt-row") || hasClass(cmp, "gantt-label")) return null;
  return cmp;
}

/// 選択要素を含むグラフ（chart / line-chart / hbars / donut）。
function chartOf(cmp: Component): Component | null {
  let at: Component | undefined = cmp;
  for (let i = 0; at && i < 4; i++, at = at.parent()) {
    if (CHART_KINDS.some((k) => hasClass(at as Component, k))) return at;
  }
  return null;
}

/// 棒の長さとして描かれている値。CSS に規則がある値（1〜100 の整数）だけを読み、それ以外
/// （クラス無し・`h-0`・`h-120` など）は規則の無い既定の長さ（50%）として扱う＝見えているとおりに出す。
function drawnBar(cmp: Component, prefix: string): number {
  const v = classValue(cmp, prefix);
  return v !== null && Number.isInteger(v) && v >= BAR_MIN && v <= BAR_MAX ? v : 50;
}

/// 長さを BAR_NUDGE の倍数へ `by` 段だけ送る（72 から 1 段上げると 75、下げると 70）。
function nudgedBar(v: number, by: number): number {
  const base = by > 0 ? Math.floor(v / BAR_NUDGE) : Math.ceil(v / BAR_NUDGE);
  return (base + by) * BAR_NUDGE;
}

/// 工程表の帯の開始列・列数（規則の無い値はクラス無しと同じ 1 として扱う）。
function drawnCell(cmp: Component): { from: number; span: number } {
  const inCols = (v: number | null) => (v !== null && v >= 1 && v <= GANTT_COLS ? v : 1);
  return { from: inCols(classValue(cmp, "from")), span: inCols(classValue(cmp, "span")) };
}

/// 目盛りの文字の上限（親の検証と同じ。長い文字は末尾を「…」にする）。
const LABEL_MAX = 24;

/// 工程表の目盛りの行（gantt-scale）のうち、列 col を覆うセルの文字。無ければ null。年の行を重ねた工程表では、
/// 帯のすぐ上にある最後の目盛りの行（月・四半期）を読む（年の行だと「2027年 まで」のように期間が分からない）。
function scaleLabel(cell: Component, col: number): string | null {
  const row = cell.parent();
  const gantt = row?.parent();
  const scales = gantt ? gantt.components().models.filter((c) => hasClass(c, "gantt-scale")) : [];
  const scale = scales[scales.length - 1];
  if (!scale || !row || scales.includes(row)) return null;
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

/// グラフの行（データシートに出す項目・値・強調）。
function readChartOf(chart: Component): ChartData | null {
  const el = chart.getEl();
  return el ? readChart(el) : null;
}

/// 選択要素を含むグラフ（データシートの書き戻し先）。
export const chartOfSelection = (cmp: Component): Component | null => chartOf(cmp);

/// グラフの値の文字（chart-value / line-value / hbar-value / donut-value と、縦棒の目標の線の字）か。
export const isFigureValue = (cmp: Component): boolean =>
  (PARTS.some((p) => hasClass(cmp, p.value)) || hasClass(cmp, CHART_TARGET)) && chartOf(cmp) !== null;

/// 選択要素を含むタイムラインの節目（節目そのもの・その中の時期・見出し・説明と、その中の文字の飾り）。
function milestoneOf(cmp: Component): Component | null {
  let at: Component | undefined = cmp;
  for (let i = 0; at && i < 4; i++, at = at.parent()) {
    if (hasClass(at, "milestone")) {
      const timeline = at.parent();
      return timeline && hasClass(timeline, "timeline") ? at : null;
    }
  }
  return null;
}

const milestoneState = (m: Component): MilestoneState =>
  hasClass(m, "plan") ? "plan" : hasClass(m, "dim") ? "done" : "now";

/// 節目の印を付け替える（済み = dim・いま = 印なし・予定 = plan）。節目の外・同じ印なら false。
export function setMilestone(cmp: Component, state: unknown): boolean {
  const m = milestoneOf(cmp);
  if (!m || (state !== "done" && state !== "now" && state !== "plan") || milestoneState(m) === state) return false;
  m.removeClass(["dim", "plan"]);
  if (state === "done") m.addClass("dim");
  if (state === "plan") m.addClass("plan");
  return true;
}

export function readFigure(cmp: Component): FigureState | null {
  const bar = barOf(cmp);
  const cell = ganttCellOf(cmp);
  const chart = chartOf(cmp);
  const milestone = milestoneOf(cmp);
  if (!bar && !cell && !chart && !milestone) return null;
  const drawn = cell ? drawnCell(cell) : null;
  return {
    bar: bar ? drawnBar(bar.bar, bar.prefix) : null,
    from: drawn ? drawn.from : null,
    span: drawn ? drawn.span : null,
    fromLabel: cell && drawn ? scaleLabel(cell, drawn.from) : null,
    endLabel: cell && drawn ? scaleLabel(cell, Math.min(GANTT_COLS, drawn.from + drawn.span - 1)) : null,
    fit: chart !== null,
    fittable: chart !== null && fitPlan(chart) !== null,
    data: chart ? readChartOf(chart) : null,
    milestone: milestone ? milestoneState(milestone) : null,
  };
}

/// 棒の長さ・帯の位置を増減する（増減で送るのは、連打で古い値を基準に上書きしないため）。
/// 範囲外は丸め、帯は 12 列からはみ出さないよう期間を詰める。
export function stepFigure(cmp: Component, by: { bar?: number; from?: number; span?: number }) {
  const step = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? Math.round(v) : 0);
  const bar = barOf(cmp);
  if (bar && step(by.bar) !== 0) {
    const v = nudgedBar(drawnBar(bar.bar, bar.prefix), step(by.bar));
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

/// グラフの各列の棒と、数値の比から決めた長さ（構成比は片の割合と始まりの位置。0 の片は割合を外す）。
/// 値が読めない・負・単位が揃わない（万円と億円など）列が 1 つでもあれば null（一部だけ揃えて誤った比を
/// 描かない）。
function fitPlan(chart: Component): { bar: Component; prefix: string; value: number | null }[] | null {
  const kind = CHART_KINDS.find((k) => hasClass(chart, k));
  if (!kind) return null;
  const p = CHART_PARTS[kind];
  const prefix = p.prefix;
  const cols = chart.components().filter((c: Component) => hasClass(c, p.item));
  const rows = cols.map((col: Component) => ({
    bar: firstChild(col, p.bar),
    text: firstChild(col, p.value)?.getEl()?.textContent ?? "",
  }));
  if (rows.some((r) => !r.bar)) return null;
  const texts = rows.map((r) => r.text);
  // 縦棒の目標の線は、棒と同じ尺度（scaleChart）で高さを決め直す（chart-data の writeChart と同じ）。
  const target = kind === "chart" ? chart.components().find((c: Component) => hasClass(c, CHART_TARGET)) : undefined;
  const scale = scaleChart(kind, texts, target ? (target.getEl()?.textContent ?? "") : null);
  const values = scale.bars;
  if (!values) return null;
  const plan = rows.map((r, i) => ({
    bar: r.bar as Component,
    prefix,
    value: kind === "donut" && values[i] === 0 ? null : values[i],
  }));
  if (target && scale.target !== null) plan.push({ bar: target, prefix, value: scale.target });
  if (kind !== "donut") return plan;
  const starts = sharesFor(texts)?.start ?? [];
  return [
    ...plan,
    ...rows.map((r, i) => ({ bar: r.bar as Component, prefix: SHARE_START_PREFIX, value: starts[i] > 0 ? starts[i] : null })),
  ];
}

/// グラフの棒の長さ（折れ線は点の高さ、構成比は片の割合）を、各列の数値（chart-value など）の比に合わせる
/// （棒は barsFor の尺度で 1% 刻み、構成比は合計 100・1% 刻み）。
export function fitFigure(cmp: Component): boolean {
  const chart = chartOf(cmp);
  const plan = chart ? fitPlan(chart) : null;
  if (!plan) return false;
  for (const p of plan) setClassValue(p.bar, p.prefix, p.value);
  return true;
}
