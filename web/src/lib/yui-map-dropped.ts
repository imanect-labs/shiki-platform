// 地図（map）の上限を超えて描かれなかった地点を数える。
// Yui は上限（地点 50）を超えた行を捨て、診断は最初の 1 件しか出さない。そのまま「1 件の行を表示できませんでした」と
// 書くと、何千件落ちても 1 件に見える。
import { parseBlock, type Diagnostic, type Figure } from "@imanect/yui";
import { diagnosticsSummary } from "@imanect/yui/react";

const OVER_LIMIT = "limit_exceeded";

/// 数え直すときに一度に読ませる行の数（Yui の地点の上限以下にして、数え直しの中では上限に当てない）。
const CHUNK = 50;

/// 上限を超えて捨てられた地点の数。読み方が Yui とずれないよう、上限に当たった行から後ろを小分けにして
/// Yui 自身に読ませ、地点になった行を数える。
export function droppedMarkers(source: string, diagnostics: readonly Diagnostic[]): number {
  const over = diagnostics.find((d) => d.code === OVER_LIMIT);
  if (!over) return 0;
  // 診断の行番号は 1 始まりで、上限を超えた最初の行を指す。
  const rest = source.split(/\r?\n/).slice(over.line - 1);
  let count = 0;
  for (let i = 0; i < rest.length; i += CHUNK) {
    const { figure } = parseBlock(`map\n${rest.slice(i, i + CHUNK).join("\n")}`, { final: true, kind: "map" });
    if (figure?.kind === "map") count += figure.markers.length;
  }
  return count;
}

/// 図の下に出す、表示できなかったものの文（無ければ null）。
export function figureDropNote(
  source: string,
  figure: Figure,
  diagnostics: readonly Diagnostic[],
): string | null {
  if (figure.kind !== "map") return diagnosticsSummary([...diagnostics]);
  // 上限のほかの理由（座標として読めない行など）で落ちた行。Yui は範囲の外の座標の行に診断を 2 件出すので、行ごとに 1 件と数える。
  const others = new Map(diagnostics.filter((d) => d.code !== OVER_LIMIT).map((d) => [d.line, d]));
  const unreadable = diagnosticsSummary([...others.values()]);
  const dropped = droppedMarkers(source, diagnostics);
  if (dropped === 0) return unreadable;
  const shown = figure.markers.length;
  const n = (v: number) => v.toLocaleString("ja-JP");
  return [
    `${n(shown + dropped)} か所のうち ${n(shown)} か所を表示しています（残りの ${n(dropped)} か所は、1 枚に出せる数を超えたため表示していません）`,
    unreadable,
  ]
    .filter(Boolean)
    .join("。");
}
