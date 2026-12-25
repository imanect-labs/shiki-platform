"use client";

import * as React from "react";

/// 読み上げ用の表の 1 行。`group` はグループの見出しの行（全列にまたがる 1 セル）。
export type A11yRow =
  | { kind: "row"; index: number; cells: readonly string[] }
  | { kind: "group"; index: number; label: string };

/// グリッドの表示中の行を、支援技術とアクセシビリティツリーで画面を読む道具（AI の被験者・Playwright）に
/// 公開する読み取り専用の表（#116・WCAG 1.3.1 / 4.1.2）。
///
/// グリッドは canvas に描くので、行・セルは DOM に無い。glide-data-grid も canvas の中に読み上げ用の表を
/// 置くが、canvas の中身は「描画されない代替内容」なので、アクセシビリティツリーを DOM から組み立てる道具
/// （Playwright の getByRole・ariaSnapshot）からは隠れた要素として扱われ、`pnpm dev`（React StrictMode）
/// では glide の内部の癖で空のまま描かれない。そこで canvas の外に、画面には出さない（sr-only）表を置き、
/// glide 側の表は止める（同じ表が 2 つ読み上げられないように）。
export function GridA11yTable({
  label,
  headers,
  rows,
  rowCount,
  selected,
}: {
  label: string;
  headers: readonly string[];
  rows: readonly A11yRow[];
  /// 見出しの行を含む全体の行数。続きを読み込み中で分からなければ -1（aria-rowcount の決まり）。
  rowCount: number;
  /// 選択中のセル（[列, 表示行]）。
  selected?: readonly [number, number];
}) {
  return (
    <table
      className="sr-only"
      role="grid"
      aria-label={label}
      aria-readonly="true"
      aria-rowcount={rowCount}
      aria-colcount={headers.length}
      data-testid="data-grid-a11y"
    >
      <thead>
        <tr role="row" aria-rowindex={1}>
          {headers.map((h, i) => (
            <th key={i} role="columnheader" aria-colindex={i + 1} scope="col">
              {h}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {rows.map((r) =>
          r.kind === "group" ? (
            <tr key={`g${r.index}`} role="row" aria-rowindex={r.index + 2}>
              <td role="gridcell" aria-colindex={1} colSpan={Math.max(1, headers.length)}>
                {r.label}
              </td>
            </tr>
          ) : (
            <tr key={r.index} role="row" aria-rowindex={r.index + 2}>
              {r.cells.map((c, i) => (
                <td
                  key={i}
                  role="gridcell"
                  aria-colindex={i + 1}
                  aria-selected={selected !== undefined && selected[0] === i && selected[1] === r.index ? true : undefined}
                >
                  {c}
                </td>
              ))}
            </tr>
          ),
        )}
      </tbody>
    </table>
  );
}
