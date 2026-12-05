/// 表の編集（セルの文字・Tab での移動・行と列の追加と削除）。
///
/// GrapesJS は `td` / `th` を `cell` 型（文字を編集できない部品）として読む。スライドの表は文字を
/// 直すのが主な操作なので、セルを文字の部品（`text` の派生）として読み直し、ダブルクリックで編集
/// できるようにする。セルそのものは表の形を保つため、ドラッグ・複製・単独の削除をさせない
/// （行・列の単位で足す・消す）。
///
/// 結合セル（colspan / rowspan）を含む表は、行・列の位置が素直に決まらないので形を変える操作を
/// 出さない（文字の編集と Tab の移動はできる）。

import type { Component, Editor } from "grapesjs";

import type { TableState } from "./bridge";

export type TableOp = "row-above" | "row-below" | "col-left" | "col-right" | "row-delete" | "col-delete";

const CELL_TYPE = "slide-cell";
const tagOf = (cmp: Component | undefined | null) => String(cmp?.get("tagName") ?? "").toLowerCase();
const isCell = (cmp: Component | undefined | null): cmp is Component => {
  const tag = tagOf(cmp);
  return tag === "td" || tag === "th";
};

/// セルを文字の部品として読む型を足す（読み込みより前に 1 度だけ呼ぶ）。
export function registerTableCells(editor: Editor) {
  editor.Components.addType(CELL_TYPE, {
    extend: "text",
    isComponent: (el: HTMLElement) => {
      const tag = el.tagName?.toLowerCase();
      return tag === "td" || tag === "th" ? { type: CELL_TYPE, tagName: tag } : undefined;
    },
    model: { defaults: { draggable: false, copyable: false, removable: false, droppable: false } },
  });
}

/// 選択要素を含むセル（表の外なら null）。
function cellOf(cmp: Component | undefined | null): Component | null {
  for (let at: Component | undefined = cmp ?? undefined; at; at = at.parent()) {
    const tag = tagOf(at);
    if (tag === "td" || tag === "th") return at;
    if (tag === "table") return null;
  }
  return null;
}

interface Grid {
  table: Component;
  /// 表の行（thead・tbody・tfoot の順。入れ子の表の行は含めない）。
  rows: Component[];
  row: Component;
  rowIdx: number;
  colIdx: number;
  /// その行が見出しの行（thead）か。
  header: boolean;
  /// 結合セルがあるか（あれば形を変える操作は出さない）。
  spans: boolean;
  cols: number;
}

function gridOf(cell: Component): Grid | null {
  const row = cell.parent();
  const section = row?.parent();
  const table = tagOf(section) === "table" ? section : section?.parent();
  if (!row || !section || !table || tagOf(table) !== "table") return null;
  const rows: Component[] = [];
  const collect = (parent: Component) =>
    parent.components().forEach((c: Component) => {
      if (tagOf(c) === "tr") rows.push(c);
    });
  // HTML の並び（thead・tbody・tfoot・直下の行）のまま集める。
  table.components().forEach((c: Component) => {
    if (tagOf(c) === "tr") rows.push(c);
    else if (["thead", "tbody", "tfoot"].includes(tagOf(c))) collect(c);
  });
  const rowIdx = rows.indexOf(row);
  if (rowIdx < 0) return null;
  const spans = rows.some((r) =>
    r.components().some((c: Component) => {
      const a = c.getAttributes();
      return Number(a.colspan ?? 1) > 1 || Number(a.rowspan ?? 1) > 1;
    }),
  );
  const cols = Math.max(...rows.map((r) => r.components().filter(isCell).length));
  return { table, rows, row, rowIdx, colIdx: cell.index(), header: tagOf(section) === "thead", spans, cols };
}

/// ツールバーに出す、選択中のセルで行える操作。表の外なら null。
export function readTable(cmp: Component | undefined | null): TableState | null {
  const cell = cellOf(cmp);
  const grid = cell ? gridOf(cell) : null;
  if (!grid) return null;
  const shape = !grid.spans;
  return {
    rowAbove: shape && !grid.header,
    rowBelow: shape,
    colInsert: shape,
    rowDelete: shape && grid.rows.length > 1,
    colDelete: shape && grid.cols > 1,
  };
}

/// 新しいセルの定義（隣のセルの種類・クラス・style を引き継ぐ。id は引き継がない）。HTML 文字列で
/// 足すと、表の外で読まれた `tr` / `td` をブラウザの HTML 解析が捨てるので、部品の定義で渡す。
function blankCell(like: Component | undefined, tag?: string): Record<string, unknown> {
  const tagName = tag ?? (isCell(like) ? tagOf(like) : "td");
  const attrs = like?.getAttributes() ?? {};
  const attributes: Record<string, string> = {};
  if (typeof attrs.class === "string" && attrs.class) attributes.class = attrs.class;
  if (typeof attrs.style === "string" && attrs.style) attributes.style = attrs.style;
  return { type: CELL_TYPE, tagName, attributes };
}

const asOne = (added: Component | Component[]): Component | undefined => (Array.isArray(added) ? added[0] : added);

/// 表の形を変える。変えたら、操作の結果として目を向けるセル（新しいセル・消した隣）を返す。
export function runTableOp(cmp: Component | undefined | null, op: TableOp): Component | null {
  const cell = cellOf(cmp);
  const grid = cell ? gridOf(cell) : null;
  const can = readTable(cell);
  if (!cell || !grid || !can) return null;
  const { rows, row, rowIdx, colIdx } = grid;
  switch (op) {
    case "row-above":
    case "row-below": {
      if (op === "row-above" ? !can.rowAbove : !can.rowBelow) return null;
      const cells = row.components().filter(isCell);
      let parent = row.parent()!;
      let at = row.index() + (op === "row-below" ? 1 : 0);
      // 見出しの行の下に足す行は本文の行（tbody の先頭）にする。
      const body = grid.header ? grid.table.components().find((c: Component) => tagOf(c) === "tbody") : undefined;
      if (grid.header && body) {
        parent = body;
        at = 0;
      }
      const toBody = grid.header && op === "row-below";
      const like = toBody ? (body?.components().at(0)?.components().filter(isCell) ?? []) : cells;
      const def = {
        tagName: "tr",
        components: cells.map((c, i) => blankCell(like[i] ?? c, toBody && !like[i] ? "td" : undefined)),
      };
      const added = asOne(parent.components().add(def, { at }));
      return added?.components().at(colIdx) ?? null;
    }
    case "col-left":
    case "col-right": {
      if (!can.colInsert) return null;
      const at = colIdx + (op === "col-right" ? 1 : 0);
      let target: Component | null = null;
      for (const r of rows) {
        const like = r.components().at(Math.min(colIdx, r.components().length - 1));
        const added = asOne(r.components().add(blankCell(like), { at }));
        if (r === row && added) target = added;
      }
      return target;
    }
    case "row-delete": {
      if (!can.rowDelete) return null;
      const next = rows[rowIdx + 1] ?? rows[rowIdx - 1];
      const section = row.parent();
      row.remove();
      // 行が無くなった thead / tbody は残さない。
      if (section && tagOf(section) !== "table" && section.components().length === 0) section.remove();
      return next?.components().at(Math.min(colIdx, next.components().length - 1)) ?? null;
    }
    case "col-delete": {
      if (!can.colDelete) return null;
      for (const r of rows) r.components().at(colIdx)?.remove();
      return row.components().at(Math.min(colIdx, row.components().length - 1)) ?? null;
    }
    default:
      return null;
  }
}

/// 編集中の Tab / Shift+Tab で次・前のセルへ移る（最後のセルの Tab は下に行を足して移る）。
export function watchTableKeys(doc: Document, editor: Editor, deps: { editable: () => boolean }) {
  doc.addEventListener(
    "keydown",
    (ev) => {
      if (ev.key !== "Tab" || ev.isComposing || ev.altKey || ev.metaKey || ev.ctrlKey || !deps.editable()) return;
      const cell = cellOf(editor.getEditing());
      const grid = cell ? gridOf(cell) : null;
      if (!cell || !grid) return;
      ev.preventDefault();
      ev.stopPropagation();
      const flat = grid.rows.flatMap((r) => r.components().filter(isCell));
      const at = flat.indexOf(cell);
      void (async () => {
        const view = cell.getView() as unknown as { disableEditing?: () => Promise<void> } | undefined;
        await view?.disableEditing?.();
        let target: Component | null | undefined = flat[at + (ev.shiftKey ? -1 : 1)];
        if (!target && !ev.shiftKey) {
          const last = grid.rows[grid.rows.length - 1];
          target = last ? runTableOp(last.components().filter(isCell)[0], "row-below") : null;
          // 足した行の先頭のセルへ移る。
          target = target?.parent()?.components().at(0) ?? target;
        }
        if (!target) {
          editor.select(cell);
          return;
        }
        editor.select(target);
        // 編集の開始（`active`）は非同期で、終わるとブラウザがキャレットをセルの先頭に置く。開始を
        // 待ってからキャレットを置かないと、先に打った文字の前へキャレットが戻って順が入れ替わる。
        const tv = target.getView() as unknown as { onActive?: () => Promise<void> } | undefined;
        if (tv?.onActive) await tv.onActive();
        else target.trigger("active");
        // キャレットをセルの文字の末尾へ置く（文字全体を選んで打ち換えさせると、太字などで始まる
        // セルでブラウザが <font> / <b> を足す）。その後に GrapesJS が中身を描き直してキャレットが
        // 外れることがあるので、次の周回でもう一度置く。ただしその間に打ち始めていたら置き直さない。
        const el = target.getEl();
        const toEnd = () => {
          const sel = doc.getSelection();
          if (!el || !sel || editor.getEditing() !== target) return;
          const range = doc.createRange();
          range.selectNodeContents(el);
          range.collapse(false);
          sel.removeAllRanges();
          sel.addRange(range);
        };
        toEnd();
        const settled = el?.textContent;
        window.setTimeout(() => {
          const now = target?.getEl();
          if (now === el && now?.textContent !== settled) return;
          toEnd();
        }, 0);
      })();
    },
    true,
  );
}
