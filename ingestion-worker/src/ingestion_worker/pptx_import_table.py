"""pptx 取り込みの表（/import/pptx・#2038）。

表は `<table>` のまま絶対配置する（スライドの編集で文字を直せ、pptx へ書き出すとネイティブの
表に戻る）。列幅・行の高さ・セルの塗り・罫線・結合を写し、表のスタイル（tableStyles.xml の
wholeTbl・縞・見出し行など）を各セルの塗りと文字色に解いて書く。
"""

from __future__ import annotations

from typing import TYPE_CHECKING

from .pptx_style import NS, A, Rgba, TextStyles, child, color_of, fill_color, int_attr, path
from .pptx_style import css_num as _n

if TYPE_CHECKING:
    from .pptx_import_convert import Box, DeckConverter, SlideCtx


def render_table(conv: DeckConverter, tbl, box: Box, ctx: SlideCtx, part) -> str:
    scale = conv.scale
    cols = (
        [int_attr(c, "w", 0) or 0 for c in path(tbl, "a:tblGrid").findall(A + "gridCol")]
        if path(tbl, "a:tblGrid") is not None
        else []
    )
    rows = tbl.findall(A + "tr")
    if not cols or not rows:
        return ""
    # セルも要素として数える（1 つの表で上限を素通りしない）。
    ctx.elements += len(rows) * len(cols)
    if ctx.elements > conv.limits.max_elements_per_slide:
        ctx.over_limit = True
        return ""
    tbl_pr = child(tbl, "a:tblPr")
    flags = {
        k: (tbl_pr.get(k) in ("1", "true")) if tbl_pr is not None else False
        for k in ("firstRow", "lastRow", "firstCol", "lastCol", "bandRow", "bandCol")
    }
    style_id = (
        (child(tbl_pr, "a:tableStyleId").text or "").strip()
        if child(tbl_pr, "a:tableStyleId") is not None
        else ""
    )
    style = conv._table_styles.get(style_id) or builtin_style(style_id)
    width = sum(cols) * scale
    out = [
        f'<table style="position:absolute;left:{_n(box.left)}px;top:{_n(box.top)}px;'
        f"width:{_n(width)}px;"
        'border-collapse:collapse;table-layout:fixed;margin:0;font-size:inherit;line-height:1.2">',
        "<colgroup>"
        + "".join(f'<col style="width:{_n(w * scale)}px">' for w in cols)
        + "</colgroup>",
        "<tbody>",
    ]
    n_rows, n_cols = len(rows), len(cols)
    for r, tr in enumerate(rows):
        height = (int_attr(tr, "h", 0) or 0) * scale
        out.append(f'<tr style="height:{_n(height)}px">')
        for c, tc in enumerate(tr.findall(A + "tc")[:n_cols]):
            if tc.get("hMerge") in ("1", "true") or tc.get("vMerge") in ("1", "true"):
                continue
            regions = _regions(r, c, n_rows, n_cols, flags)
            fill, text_color, bold = _style_cell(style, regions, ctx)
            tc_pr = child(tc, "a:tcPr")
            decided, own_fill = fill_color(tc_pr, ctx.theme)
            if decided:
                fill = own_fill
            css = [
                "padding:"
                + " ".join(
                    f"{_n((int_attr(tc_pr, k, d) or 0) * scale)}px"
                    for k, d in (("marT", 45720), ("marR", 91440), ("marB", 45720), ("marL", 91440))
                ),
                "vertical-align:"
                + {"ctr": "middle", "b": "bottom"}.get(
                    tc_pr.get("anchor", "t") if tc_pr is not None else "t", "top"
                ),
                "width:auto",
                "font-weight:400",
            ]
            if fill is not None:
                css.append(f"background-color:{fill.css()}")
            for side, own_tag, region_side in (
                ("left", "a:lnL", "left" if c == 0 else "insideV"),
                ("right", "a:lnR", "right" if c == n_cols - 1 else "insideV"),
                ("top", "a:lnT", "top" if r == 0 else "insideH"),
                ("bottom", "a:lnB", "bottom" if r == n_rows - 1 else "insideH"),
            ):
                border = _border(child(tc_pr, own_tag), ctx, scale)
                if border is None:
                    border = _style_border(style, regions, side, region_side, ctx, scale)
                css.append(f"border-{side}:{border or 'none'}")
            span = ""
            grid_span = int_attr(tc, "gridSpan", 1) or 1
            row_span = int_attr(tc, "rowSpan", 1) or 1
            if grid_span > 1:
                span += f' colspan="{min(grid_span, n_cols)}"'
            if row_span > 1:
                span += f' rowspan="{min(row_span, n_rows)}"'
            tx_body = child(tc, "a:txBody")
            inner = ""
            if tx_body is not None:
                styles = TextStyles(
                    [child(tx_body, "a:lstStyle"), conv.default_text],
                    ctx.theme,
                    text_color,
                    color_depth=1,
                )
                if bold:
                    styles = _BoldStyles(styles)
                inner = conv._paragraphs(tx_body, styles, ctx, part, 1.0, 0.0)
            out.append(f'<td{span} style="{";".join(css)}">{inner}</td>')
        out.append("</tr>")
    out.append("</tbody></table>")
    return "".join(out)


# 既定の表スタイル（中間スタイル 2 - アクセント 1）。PowerPoint は使った組み込みスタイルの定義を
# tableStyles.xml に書くが、書かない作り手（python-pptx など）もある。既定の 1 つだけは持っておく。
DEFAULT_TABLE_STYLE = "{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}"
_LN = '<a:ln w="{w}"><a:solidFill><a:schemeClr val="lt1"/></a:solidFill></a:ln>'


def _accent_fill(tint: int | None = None) -> str:
    mods = f'<a:tint val="{tint}"/>' if tint else ""
    color = f'<a:schemeClr val="accent1">{mods}</a:schemeClr>'
    return f"<a:fill><a:solidFill>{color}</a:solidFill></a:fill>"


def _edge(side: str) -> str:
    return f"<a:{side}>{_LN.format(w=38100)}</a:{side}>"


_HEAD = (
    '<a:tcTxStyle b="on"><a:schemeClr val="lt1"/></a:tcTxStyle>'
    "<a:tcStyle><a:tcBdr>{bdr}</a:tcBdr>" + _accent_fill() + "</a:tcStyle>"
)
_DEFAULT_TABLE_XML = (
    f'<a:tblStyle xmlns:a="{NS["a"]}" styleId="{DEFAULT_TABLE_STYLE}">'
    '<a:wholeTbl><a:tcTxStyle><a:schemeClr val="dk1"/></a:tcTxStyle><a:tcStyle><a:tcBdr>'
    + "".join(
        f"<a:{side}>{_LN.format(w=12700)}</a:{side}>"
        for side in ("left", "right", "top", "bottom", "insideH", "insideV")
    )
    + "</a:tcBdr>"
    + _accent_fill(20000)
    + "</a:tcStyle></a:wholeTbl>"
    + "".join(
        f"<a:{band}><a:tcStyle>" + _accent_fill(40000) + f"</a:tcStyle></a:{band}>"
        for band in ("band1H", "band1V")
    )
    + f"<a:lastCol>{_HEAD.format(bdr='')}</a:lastCol>"
    + f"<a:firstCol>{_HEAD.format(bdr='')}</a:firstCol>"
    + f"<a:lastRow>{_HEAD.format(bdr=_edge('top'))}</a:lastRow>"
    + f"<a:firstRow>{_HEAD.format(bdr=_edge('bottom'))}</a:firstRow>"
    + "</a:tblStyle>"
)


def builtin_style(style_id: str):
    """文書に定義の無い表スタイル。既定のものだけ持つ（ほかは塗り・罫線なし）。"""
    if style_id != DEFAULT_TABLE_STYLE:
        return None
    from pptx.oxml import parse_xml

    return parse_xml(_DEFAULT_TABLE_XML)


def _regions(r: int, c: int, n_rows: int, n_cols: int, flags: dict[str, bool]) -> list[str]:
    """セルにかかる表スタイルの領域（後ろほど強い）。"""
    regions = ["wholeTbl"]
    body_row = r - (1 if flags["firstRow"] else 0)
    if flags["bandRow"] and body_row >= 0 and not (flags["lastRow"] and r == n_rows - 1):
        regions.append("band1H" if body_row % 2 == 0 else "band2H")
    body_col = c - (1 if flags["firstCol"] else 0)
    if flags["bandCol"] and body_col >= 0:
        regions.append("band1V" if body_col % 2 == 0 else "band2V")
    if flags["lastCol"] and c == n_cols - 1:
        regions.append("lastCol")
    if flags["firstCol"] and c == 0:
        regions.append("firstCol")
    if flags["lastRow"] and r == n_rows - 1:
        regions.append("lastRow")
    if flags["firstRow"] and r == 0:
        regions.append("firstRow")
    return regions


def _style_cell(style, regions: list[str], ctx: SlideCtx) -> tuple[Rgba | None, Rgba | None, bool]:
    fill = text = None
    bold = False
    if style is None:
        return None, None, False
    for name in regions:
        region = child(style, f"a:{name}")
        if region is None:
            continue
        tc_style = child(region, "a:tcStyle")
        decided, color = fill_color(child(tc_style, "a:fill"), ctx.theme)
        if decided:
            fill = color
        elif child(tc_style, "a:fillRef") is not None:
            fill = color_of(child(tc_style, "a:fillRef"), ctx.theme)
        tx = child(region, "a:tcTxStyle")
        if tx is not None:
            color = color_of(tx, ctx.theme) or color_of(child(tx, "a:fontRef"), ctx.theme)
            if color is not None:
                text = color
            if tx.get("b") in ("on", "1", "true"):
                bold = True
            elif tx.get("b") in ("off", "0", "false"):
                bold = False
    return fill, text, bold


# 見出しの行・列の領域は、その領域の縁（見出し行なら下の縁）を自分の罫線で決める。
_REGION_EDGE = {"firstRow": "bottom", "lastRow": "top", "firstCol": "right", "lastCol": "left"}


def _style_border(
    style, regions: list[str], edge: str, table_side: str, ctx: SlideCtx, scale: float
) -> str | None:
    """表スタイルの罫線。`edge` はセルの辺、`table_side` は表全体から見た名前（外枠か内側か）。"""
    found = None
    if style is None:
        return None
    for name in regions:
        side = edge if _REGION_EDGE.get(name) == edge else table_side
        ln = path(style, f"a:{name}", "a:tcStyle", "a:tcBdr", f"a:{side}", "a:ln")
        if ln is not None:
            found = ln
    return _border(found, ctx, scale)


def _border(ln, ctx: SlideCtx, scale: float) -> str | None:
    if ln is None:
        return None
    decided, color = fill_color(ln, ctx.theme)
    if not decided:
        return None
    if color is None:
        return "none"
    width = max((int_attr(ln, "w", 12700) or 12700) * scale, 0.75)
    return f"{_n(width)}px solid {color.css()}"


class _BoldStyles(TextStyles):
    """表スタイルが太字にした領域（見出し行など）。文字列が太字を明示しない限り太くする。"""

    def __init__(self, base: TextStyles):
        super().__init__(base.chain, base.theme, base.default_color, base.color_depth)
        self._strong, self._weak = base._strong, base._weak

    def run_attr(self, rpr, level: int, name: str) -> str | None:
        value = super().run_attr(rpr, level, name)
        if name == "b" and value is None:
            return "1"
        return value
