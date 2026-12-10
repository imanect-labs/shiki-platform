/// グラフ（縦棒 chart・折れ線 line-chart・横棒 hbars・構成比 donut）の値を表として読み書きする（砂箱のデータシート用）。
///
/// グラフの値は HTML の部品（列ごとの ラベル・値・棒）が持つ。ここではその部品を
/// 「項目・値・強調」の行に読み出し、編集後の行から部品を組み直す。DOM だけを扱い、
/// 文字は textContent で入れる（マークアップとして解釈させない）。

export interface ChartRow {
  /// 項目名（chart-label / line-label / hbar-label の文字）。
  label: string;
  /// 値の文字（`40社`・`1,200万円` など。数と単位をまとめた見えるとおりの文字）。
  value: string;
  /// 強調する列か（dim でない）。
  strong: boolean;
  /// 元になった列の位置（読み出した順の番号）。表で足した行は null。並べ替えても、その列の
  /// 部品（棒の長さ・書式）が行と一緒に動くようにするための印。
  source: number | null;
}

export type ChartKind = "chart" | "line-chart" | "hbars" | "donut";

export interface ChartData {
  kind: ChartKind;
  rows: ChartRow[];
  /// 縦棒の目標の線（p.chart-target）の字。線が無ければ無い（null も同じ）。
  target?: string | null;
}

/// 行数の上限。縦棒は 1280px 幅に、横棒は本文の高さに収まる数に抑える。
export const CHART_ROWS_MAX = 8;
/// 文字の上限。これを超える文字を持つグラフは表に出さない（切り詰めて書き戻すと黙って文字を失う）。
export const CHART_LABEL_MAX = 80;
export const CHART_VALUE_MAX = 32;

/// 種類ごとの部品のクラス（列・項目名・値・棒（折れ線は点）と、棒の長さのクラスの接頭辞）。
export const CHART_PARTS = {
  chart: {
    item: "chart-col",
    label: "chart-label",
    value: "chart-value",
    bar: "chart-bar",
    prefix: "h",
  },
  "line-chart": {
    item: "line-col",
    label: "line-label",
    value: "line-value",
    bar: "line-dot",
    prefix: "h",
  },
  hbars: {
    item: "hbar",
    label: "hbar-label",
    value: "hbar-value",
    bar: "hbar-fill",
    prefix: "w",
  },
  donut: {
    item: "donut-item",
    label: "donut-label",
    value: "donut-value",
    bar: "donut-slice",
    prefix: "p",
  },
} as const;

/// 縦棒の目標の線のクラス（棒と同じ尺度の h-N で高さを持つ）。
export const CHART_TARGET = "chart-target";

/// 片の始まりの位置（前の片の割合の合計）のクラスの接頭辞（構成比だけ）。
export const SHARE_START_PREFIX = "at";

const PARTS = CHART_PARTS;

const BAR_MIN = 1;
const BAR_MAX = 100;
/// 値がすべて %（符号なし）で、最大がこの値以上 100 以下なら、最大でなく 100% を棒の全長にする（満足度・達成率・
/// シェアの棒を最大に引き伸ばすと、84% と 47% が 100 と 56 に見えて差が誇張される）。最大が小さい % （伸び率など）は
/// 0〜100% で描くと棒が短すぎて比べにくいので、従来どおり最大を全長にする。
const PERCENT_SCALE_FROM = 50;
const PERCENT_UNIT = "|%";
/// 比が決められないときに新しい棒へ与える長さ（規則の無い既定と同じ）。
const BAR_DEFAULT = 50;

export const CHART_KINDS = Object.keys(PARTS) as ChartKind[];
const KINDS = CHART_KINDS;

const isKind = (v: unknown): v is ChartKind => KINDS.includes(v as ChartKind);

const kindOf = (el: Element): ChartKind | null => KINDS.find((k) => el.classList.contains(k)) ?? null;

const items = (el: Element, kind: ChartKind): Element[] =>
  Array.from(el.children).filter((c) => c.classList.contains(PARTS[kind].item));

const child = (item: Element, cls: string): Element | null =>
  Array.from(item.children).find((c) => c.classList.contains(cls)) ?? null;

const text = (el: Element | null): string => (el?.textContent ?? "").replace(/\s+/g, " ").trim();

/// 値の文字列を、比べられる数と単位に分ける（全角の数字・小数点・桁区切り・％を読み、`.5` は 0.5 と読む）。負の値
/// （`-`・`－`・`−` などのマイナスやダッシュ、`▲`・`△`）と数の無い文字列は null（棒の長さで表せない）。数の前の
/// `＋` は `+` にそろえる（「+12」と「＋28」を同じ単位として比べる。`+` の有る値と無い値は別の単位のままにし、混ぜて比べない）。
export function parseFigureValue(value: string): { n: number; unit: string } | null {
  const half = value.replace(/[０-９．，％]/g, (ch) => String.fromCharCode(ch.charCodeAt(0) - 0xfee0)).trim();
  const m = /^([^\d]*?)(\d[\d,]*(?:\.\d+)?|\.\d+)(.*)$/.exec(half);
  if (!m || /[-▲△−－‐‑‒–—﹣]/.test(m[1])) return null;
  const n = Number(m[2].replace(/,/g, ""));
  const prefix = m[1].replace(/＋/g, "+");
  return Number.isFinite(n) ? { n, unit: `${prefix}|${m[3]}`.replace(/\s+/g, "") } : null;
}

/// 各行の棒の長さ（最大 = 100・1% 刻み。値がすべて % で最大が 50〜100% なら 100% = 100）。値が読めない・負・単位が揃わない行が 1 つでもあれば null
/// （一部だけ揃えて誤った比を描かない）。すべて 0 なら、どれも最も短い長さにする（0 の行は値のある
/// グラフでも最も短く描くので、それとそろえる。折れ線は最も低い水平線になる）。
export function barsFor(values: string[]): number[] | null {
  const parsed = values.map(parseFigureValue);
  if (!parsed.length || parsed.some((p) => p === null)) return null;
  if (new Set(parsed.map((p) => p?.unit)).size > 1) return null;
  const max = Math.max(...parsed.map((p) => p?.n ?? 0));
  if (max === 0) return parsed.map(() => BAR_MIN);
  if (!(max > 0)) return null;
  const full = parsed[0]?.unit === PERCENT_UNIT && max >= PERCENT_SCALE_FROM && max <= 100 ? 100 : max;
  return parsed.map((p) => {
    const v = Math.round(((p?.n ?? 0) / full) * BAR_MAX);
    return Math.min(BAR_MAX, Math.max(BAR_MIN, v));
  });
}

/// 構成比の各片の割合（合計 100・1% 刻み）と始まりの位置（前の片の割合の合計）。値が読めない・負・単位が
/// 揃わない・合計が 0 の行が 1 つでもあれば null。0 の行は片を持たない（割合 0）、0 より大きい行は少なくとも 1%
/// にする。丸めは、まず切り捨て、合計を 100 に合わせるのに足すときは本来の割合に最も足りない片へ、引くときは
/// 最も多く配った片（1% より大きいもの）から 1 ずつ動かす（値の大小と片の大小が入れ替わらない）。
export function sharesFor(values: string[]): { share: number[]; start: number[] } | null {
  const parsed = values.map(parseFigureValue);
  if (!parsed.length || parsed.some((p) => p === null)) return null;
  if (new Set(parsed.map((p) => p?.unit)).size > 1) return null;
  const ns = parsed.map((p) => p?.n ?? 0);
  const total = ns.reduce((a, b) => a + b, 0);
  if (!(total > 0)) return null;
  const exact = ns.map((n) => (n / total) * 100);
  const share = exact.map((x, i) => (ns[i] > 0 ? Math.max(1, Math.floor(x)) : 0));
  // 本来の割合との差（正なら足りない）。同じ差なら前の行を先に動かす。
  const pick = (ok: (i: number) => boolean, better: (d: number, best: number) => boolean): number => {
    let at = -1;
    for (let i = 0; i < share.length; i++) {
      if (ok(i) && (at < 0 || better(exact[i] - share[i], exact[at] - share[at]))) at = i;
    }
    return at;
  };
  let rest = 100 - share.reduce((a, b) => a + b, 0);
  for (; rest > 0; rest--) share[pick((i) => ns[i] > 0, (d, best) => d > best)] += 1;
  for (; rest < 0; rest++) share[pick((i) => share[i] > 1, (d, best) => d < best)] -= 1;
  // 片を持たない行（割合 0）には始まりを付けない（末尾の 0 の行が 100 にならないように）。
  const start: number[] = [];
  share.reduce((at, p) => (start.push(p > 0 ? at : 0), at + p), 0);
  return { share, start };
}

/// 値がすべて % で書かれていれば、その合計（小数 1 桁に丸める）。% でない値・読めない値があれば null。
/// 構成比で、書いた % の合計が 100 にならないことを知らせるのに使う（片は値の比で描く）。
export function percentTotal(values: string[]): number | null {
  const parsed = values.map(parseFigureValue);
  if (!parsed.length || parsed.some((p) => !p || !/^\|[%％]$/.test(p.unit))) return null;
  return Math.round(parsed.reduce((a, p) => a + (p?.n ?? 0), 0) * 10) / 10;
}

/// 種類に応じた、各行の棒の長さ（構成比は片の割合）。決められなければ null。
export function sizesFor(kind: ChartKind, values: string[]): number[] | null {
  return kind === "donut" ? (sharesFor(values)?.share ?? null) : barsFor(values);
}

/// 各行の棒の長さと、縦棒の目標の線の高さ。目標の線があれば、棒と目標を合わせた値で barsFor と同じ尺度を決める
/// （ふつうは棒と目標のうち最大を 100、すべて % で最大が 50〜100% なら 100% を 100）。
/// 目標の値が読めないか単位が棒と揃わなければ、どちらも決めない（棒だけ組み直すと、線が古い尺度のまま残る）。
/// 目標の字は `+` を読まないので、棒の値がすべて `+` で始まる（NPS の「+12」など）ときは目標にも `+` を付けて比べる。
export function scaleChart(
  kind: ChartKind,
  values: string[],
  target: string | null | undefined,
): { bars: number[] | null; target: number | null } {
  if (kind !== "chart" || target == null) return { bars: sizesFor(kind, values), target: null };
  const goal = targetValue(target);
  const signed = values.length > 0 && values.every((v) => parseFigureValue(v)?.unit.startsWith("+"));
  const scaled = goal !== null ? barsFor([...values, signed ? `+${goal}` : goal]) : null;
  return scaled ? { bars: scaled.slice(0, -1), target: scaled[scaled.length - 1] } : { bars: null, target: null };
}

/// グラフ要素の行を読む。グラフでない、行が多すぎる、上限を超える文字を持つ列があれば null。
export function readChart(el: Element): ChartData | null {
  const kind = kindOf(el);
  if (!kind) return null;
  const p = PARTS[kind];
  const cols = items(el, kind);
  if (cols.length > CHART_ROWS_MAX) return null;
  const rows = cols.map((item, i) => ({
    label: text(child(item, p.label)),
    value: text(child(item, p.value)),
    strong: !item.classList.contains("dim"),
    source: i,
  }));
  if (rows.some((r) => r.label.length > CHART_LABEL_MAX || r.value.length > CHART_VALUE_MAX)) return null;
  const target = kind === "chart" ? targetOf(el) : null;
  if (target && text(target).length > CHART_LABEL_MAX) return null;
  return target ? { kind, rows, target: text(target) } : { kind, rows };
}

/// 2 つの読み出し結果が同じか（表を開いてから、グラフが他で変わっていないかを確かめる）。
export function sameChart(a: ChartData | null, b: ChartData | null): boolean {
  if (!a || !b || a.kind !== b.kind || a.rows.length !== b.rows.length) return false;
  if ((a.target ?? null) !== (b.target ?? null)) return false;
  return a.rows.every(
    (r, i) => r.label === b.rows[i].label && r.value === b.rows[i].value && r.strong === b.rows[i].strong,
  );
}

/// 値の文字を、最後の数字までの本体と、後ろに続く単位（`.unit` の小さな文字）に分けて入れる。
/// 数字で終わる値（`80`・`1.5`・`Q1 80`）は単位を持たない。
function setValue(el: Element, value: string) {
  const m = /^(.*[0-9０-９])([^0-9０-９]+)$/.exec(value);
  const unit = m ? m[2].trim() : "";
  el.textContent = m && unit ? m[1] : value;
  if (m && unit) {
    const span = el.ownerDocument.createElement("span");
    span.className = "unit";
    span.textContent = unit;
    el.append(span);
  }
}

/// 接頭辞付きの値クラスを 1 つに置き換える。value が null なら外す（構成比の最初の片の始まり 0 など）。
/// 縦棒の目標の線（.chart の直下の p.chart-target）。
function targetOf(el: Element): Element | null {
  return Array.from(el.children).find((c) => c.classList.contains(CHART_TARGET)) ?? null;
}

/// 目標の線の字から、値として読む部分。括弧の中（「（前年比 110%）」など）を除いた最後の数字から後ろを、
/// 数字の直前の通貨の記号ごと読む（「目標 6.0万」「FY2026 目標 6.0万」なら「6.0万」、「目標 ¥6.0万」なら「¥6.0万」）。
/// 負の印（「▲」「△」と、字の頭か空白の直後にあって数字や通貨の記号に接するマイナス・ダッシュ）も含めて読み、値と
/// して読めなくする（負の目標を正の高さに描かない）。語や数字に続くダッシュ（「5-6万」「5万-6万」の範囲、「目標-6万」の
/// 区切り）は負の印にしない。数字が無いか、位の字を挟む数（「1万5000人」）なら null。
export function targetValue(label: string): string | null {
  const body = label
    .replace(/[（(][^）)]*[）)]/g, "")
    .replace(/\s+/g, " ")
    .trim();
  const starts = [
    ...body.matchAll(
      /(?:[▲△] ?|(?<=^| )[-−－‐‑‒–—﹣])?(?:[¥￥$＄€£][-−－‐‑‒–—﹣]?)?[.．]?[0-9０-９][0-9０-９,，.．]*/g,
    ),
  ];
  const last = starts[starts.length - 1];
  if (last?.index === undefined) return null;
  // 位の字（万・億・兆・千）を挟んで数字が続く数（「1万5000人」「1億2000万円」）は読まない。最後の数字だけを読むと上の位を
  // 落とし（5000人）、目標を実際より低く描く。
  if (/[0-9０-９][0-9０-９,，.．]*[万億兆千]$/.test(body.slice(0, last.index))) return null;
  return body.slice(last.index).trim();
}

function setBar(bar: Element, prefix: string, value: number | null) {
  for (const cls of Array.from(bar.classList)) {
    if (new RegExp(`^${prefix}-\\d{1,3}$`).test(cls)) bar.classList.remove(cls);
  }
  if (value !== null) bar.classList.add(`${prefix}-${value}`);
}

/// 1 列（1 行）の部品を新しく作る（並びは見本と同じ。縦棒・折れ線は 値・棒（点）・ラベル、横棒は ラベル・棒・値、
/// 構成比は 片・ラベル・値）。
function newItem(doc: Document, kind: ChartKind): Element {
  const p = PARTS[kind];
  const item = doc.createElement("div");
  item.className = p.item;
  const order =
    kind === "hbars" ? [p.label, p.bar, p.value] : kind === "donut" ? [p.bar, p.label, p.value] : [p.value, p.bar, p.label];
  for (const cls of order) {
    const el = doc.createElement(cls === p.bar ? "div" : "p");
    el.className = cls;
    item.append(el);
  }
  return item;
}

/// 行の並びどおりにグラフの部品を組み直す。元の列（source）は部品ごと行について動き（棒の長さ・
/// 書式・style を残す）、足した行は新しく作り、どの行にも使われない列は外す。項目名・値は変わった
/// ものだけ書き換える（太字などの装飾を不要に落とさない）。棒は値の比で決め、比が決められなければ
/// 元の列の長さを残し、新しい棒は 50%。空の行（項目・値とも空）は捨てる。行が残らなければ false。
export function writeChart(el: Element, rows: ChartRow[]): boolean {
  const kind = kindOf(el);
  if (!kind) return false;
  const p = PARTS[kind];
  const kept = rows
    .map((r) => ({
      ...r,
      label: r.label.replace(/\s+/g, " ").trim(),
      value: r.value.replace(/\s+/g, " ").trim(),
    }))
    .filter((r) => r.label || r.value)
    .slice(0, CHART_ROWS_MAX);
  if (!kept.length) return false;
  const doc = el.ownerDocument;
  const old = items(el, kind);
  const values = kept.map((r) => r.value);
  // 縦棒の目標の線は、棒と同じ尺度（scaleChart）で高さを決め直す。
  const target = kind === "chart" ? targetOf(el) : null;
  const scale = scaleChart(kind, values, target ? (target.textContent ?? "") : null);
  const bars = scale.bars;
  if (target && scale.target !== null) setBar(target, p.prefix, scale.target);
  const starts = kind === "donut" ? (sharesFor(values)?.start ?? null) : null;
  const used = new Set<number>();
  const built = kept.map((row, i) => {
    const src = row.source;
    const reuse = src !== null && src >= 0 && src < old.length && !used.has(src);
    if (reuse) used.add(src);
    const item = reuse ? old[src] : newItem(doc, kind);
    for (const cls of [p.label, p.value, p.bar]) {
      if (!child(item, cls)) item.append(newItem(doc, kind).querySelector(`.${cls}`) as Element);
    }
    const label = child(item, p.label) as Element;
    const value = child(item, p.value) as Element;
    if (text(label) !== row.label) label.textContent = row.label;
    if (text(value) !== row.value) setValue(value, row.value);
    item.classList.toggle("dim", !row.strong);
    const bar = child(item, p.bar) as Element;
    if (bars) setBar(bar, p.prefix, bars[i] > 0 ? bars[i] : null);
    else if (!reuse) setBar(bar, p.prefix, kind === "donut" ? null : BAR_DEFAULT);
    if (starts) setBar(bar, SHARE_START_PREFIX, starts[i] > 0 ? starts[i] : null);
    return item;
  });
  // 列の外の要素（あれば）の位置は保ち、元の先頭の列の場所へ新しい並びを置く。
  const mark = doc.createComment("");
  if (old[0]) old[0].before(mark);
  else el.append(mark);
  for (const item of old) item.remove();
  for (const item of built) mark.before(item);
  mark.remove();
  return true;
}

/// 信頼境界を越えて届いた行を検証する（親 → 砂箱の編集結果、砂箱 → 親の読み出しの両方で使う）。
/// 形・長さ・行数・元の列の番号が崩れていれば null。
export function parseChartRows(value: unknown): ChartRow[] | null {
  if (!Array.isArray(value) || value.length > CHART_ROWS_MAX) return null;
  const rows: ChartRow[] = [];
  for (const r of value as unknown[]) {
    if (typeof r !== "object" || r === null) return null;
    const { label, value: v, strong, source } = r as Record<string, unknown>;
    if (typeof label !== "string" || label.length > CHART_LABEL_MAX) return null;
    if (typeof v !== "string" || v.length > CHART_VALUE_MAX) return null;
    if (typeof strong !== "boolean") return null;
    const src =
      source === null
        ? null
        : Number.isInteger(source) && (source as number) >= 0 && (source as number) < CHART_ROWS_MAX
          ? (source as number)
          : undefined;
    if (src === undefined) return null;
    rows.push({ label, value: v, strong, source: src });
  }
  return rows;
}

/// 信頼境界を越えて届いたグラフの読み出し結果を検証する。
export function parseChartData(value: unknown): ChartData | null {
  if (typeof value !== "object" || value === null) return null;
  const d = value as Record<string, unknown>;
  if (!isKind(d.kind)) return null;
  const rows = parseChartRows(d.rows);
  if (!rows) return null;
  if (d.target === undefined || d.target === null) return { kind: d.kind, rows };
  if (d.kind !== "chart" || typeof d.target !== "string" || d.target.length > CHART_LABEL_MAX) return null;
  return { kind: d.kind, rows, target: d.target };
}
