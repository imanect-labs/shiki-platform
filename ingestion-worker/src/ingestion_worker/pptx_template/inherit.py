"""書式と位置の継承。図形 → レイアウト → マスター → プレゼンテーションの既定の順に探す。"""

from collections.abc import Callable, Iterator
from dataclasses import dataclass, replace
from typing import Any

from pptx.oxml.ns import qn

from .measure import Box, Glyph, Paragraph, glyphs

EMU_PER_PT = 12700
_DEFAULT_SIZE = 1800
_TITLE_TYPES = ("title", "ctrTitle")
_BODY_TYPES = (None, "body", "subTitle", "obj", "tbl", "chart", "pic")


@dataclass
class Placed:
    """スライドの上での図形。`sx`・`sy` はグループの拡大率（字の大きさには掛からない）。"""

    shape: Any
    sx: float = 1.0
    sy: float = 1.0
    x: float = 0.0
    y: float = 0.0
    group: Any = None


def walk(shapes: Any, group: Any = None, sx=1.0, sy=1.0, dx=0.0, dy=0.0) -> Iterator[Placed]:
    """グループの中もたどって、図形をスライド上の位置つきで並べる（グループ自身も含む）。"""
    for shape in shapes:
        left, top = shape.left or 0, shape.top or 0
        yield Placed(shape, sx, sy, dx + left * sx, dy + top * sy, group)
        xfrm = shape._element.find(f"{qn('p:grpSpPr')}/{qn('a:xfrm')}")  # noqa: SLF001
        if shape._element.tag != qn("p:grpSp"):  # noqa: SLF001
            continue
        kx, ky, cx, cy = 1.0, 1.0, left, top
        if xfrm is not None:
            ext, ch_ext = xfrm.find(qn("a:ext")), xfrm.find(qn("a:chExt"))
            ch_off = xfrm.find(qn("a:chOff"))
            if ext is not None and ch_ext is not None:
                kx = int(ext.get("cx")) / (int(ch_ext.get("cx")) or 1)
                ky = int(ext.get("cy")) / (int(ch_ext.get("cy")) or 1)
            if ch_off is not None:
                cx, cy = int(ch_off.get("x")), int(ch_off.get("y"))
        yield from walk(
            shape.shapes,
            shape,
            sx * kx,
            sy * ky,
            dx + (left - cx * kx) * sx,
            dy + (top - cy * ky) * sy,
        )


def _bases(shape: Any) -> list[Any]:
    """プレースホルダの元（レイアウト、マスター）の要素。ふつうの図形では空。"""
    out = []
    current = shape
    while getattr(current, "is_placeholder", False):
        current = getattr(current, "_base_placeholder", None)
        if current is None:
            break
        out.append(current._element)  # noqa: SLF001
    return out


class TextContext:
    """1 つの文の枠（図形か表のセル）の書式を引く。"""

    def __init__(self, body: Any, part: Any, shape: Any = None) -> None:
        self.body = body
        bases = _bases(shape) if shape is not None else []
        self._body_prs = [
            pr
            for pr in (el.find(f".//{qn('a:bodyPr')}") for el in (body, *bases))
            if pr is not None
        ]
        self._styles = [
            st
            for st in (el.find(f".//{qn('a:lstStyle')}") for el in (body, *bases))
            if st is not None
        ]
        master = getattr(getattr(part, "slide_layout", None), "slide_master", None)
        if master is not None and getattr(shape, "is_placeholder", False):
            kind = shape._element.find(f".//{qn('p:ph')}").get("type")  # noqa: SLF001
            name = "otherStyle"
            if kind in _TITLE_TYPES:
                name = "titleStyle"
            elif kind in _BODY_TYPES:
                name = "bodyStyle"
            style = master._element.find(f"{qn('p:txStyles')}/{qn(f'p:{name}')}")  # noqa: SLF001
            if style is not None:
                self._styles.append(style)
        prs = part.package.presentation_part._element  # noqa: SLF001
        default = prs.find(qn("p:defaultTextStyle"))
        if default is not None:
            self._styles.append(default)
        self.scale = 1.0
        fit = self.autofit()
        if fit is not None and fit.tag == qn("a:normAutofit"):
            self.scale = _percent(fit.get("fontScale"), 1.0)

    def body_attr(self, name: str, default: str) -> str:
        return next((v for pr in self._body_prs if (v := pr.get(name)) is not None), default)

    def autofit(self) -> Any:
        """自動調整の指定（無ければ None）。"""
        tags = [qn("a:normAutofit"), qn("a:spAutoFit"), qn("a:noAutofit")]
        for pr in self._body_prs:
            for child in pr:
                if child.tag in tags:
                    return child
        return None

    def _levels(self, p: Any) -> list[Any]:
        ppr = p.find(qn("a:pPr"))
        level = int(ppr.get("lvl", "0")) if ppr is not None else 0
        found = [ppr] if ppr is not None else []
        for style in self._styles:
            for tag in (f"a:lvl{level + 1}pPr", "a:defPPr"):
                el = style.find(qn(tag))
                if el is not None:
                    found.append(el)
        return found

    def _run_attr(self, rpr: Any, p: Any, name: str) -> str | None:
        if rpr is not None and rpr.get(name) is not None:
            return rpr.get(name)
        for level in self._levels(p):
            default = level.find(qn("a:defRPr"))
            if default is not None and default.get(name) is not None:
                return default.get(name)
        return None

    def run_glyphs(self, text: str, rpr: Any, p: Any) -> list[Glyph]:
        """書式 `rpr` の文字の列。"""
        size = int(self._run_attr(rpr, p, "sz") or _DEFAULT_SIZE) / 100 * self.scale
        spacing = int(self._run_attr(rpr, p, "spc") or 0) / 100
        bold = self._run_attr(rpr, p, "b") in ("1", "true")
        return glyphs(text, size, spacing, bold)

    def paragraphs(self, p: Any, runs: list[tuple[str, Any]]) -> list[Paragraph]:
        """`runs`（文と書式の組）を段落にする。文の中の改行は、続きの行として分ける。"""
        levels = self._levels(p)
        end = p.find(qn("a:endParaRPr"))
        base = self.run_glyphs("あ", runs[0][1] if runs else end, p)[0].size

        def attr(name: str) -> int:
            return int(next((v for el in levels if (v := el.get(name)) is not None), 0))

        left = attr("marL") / EMU_PER_PT
        ratio, exact = self._spacing(levels, "a:lnSpc", 1.0, None)
        before = self._gap(levels, "a:spcBef", base)
        after = self._gap(levels, "a:spcAft", base)

        def new(first: bool) -> Paragraph:
            return Paragraph(
                base_size=base,
                line_ratio=ratio,
                exact_line=exact,
                before=before if first else 0.0,
                after=after,
                indent_first=max(left + attr("indent") / EMU_PER_PT, 0.0) if first else left,
                indent_rest=left,
            )

        out = [new(True)]
        for text, rpr in runs:
            for index, line in enumerate(text.split("\n")):
                if index:
                    out[-1].after = 0.0
                    out.append(new(False))
                out[-1].glyphs.extend(self.run_glyphs(line, rpr, p))
        return out

    def line_maker(self, p: Any, rpr: Any) -> Callable[[str], Paragraph]:
        """`p` と `rpr` の書式で 1 行を段落にする関数（書式を 1 回だけ引く。何度も測るため）。"""
        base = self.paragraphs(p, [("あ", rpr)])[0]
        size = base.glyphs[0].size
        spacing = int(self._run_attr(rpr, p, "spc") or 0) / 100
        bold = self._run_attr(rpr, p, "b") in ("1", "true")
        return lambda line: replace(base, glyphs=glyphs(line, size, spacing, bold))

    @staticmethod
    def _spacing(levels: list[Any], tag: str, ratio: float, exact: float | None):
        for level in levels:
            el = level.find(qn(tag))
            if el is None or not len(el):
                continue
            if el[0].tag == qn("a:spcPts"):
                return ratio, int(el[0].get("val")) / 100
            return _percent(el[0].get("val"), ratio), exact
        return ratio, exact

    def _gap(self, levels: list[Any], tag: str, size: float) -> float:
        ratio, exact = self._spacing(levels, tag, 0.0, None)
        return exact if exact is not None else ratio * size * 1.2


def _percent(raw: str | None, default: float) -> float:
    if not raw:
        return default
    return float(raw[:-1]) / 100 if raw.endswith("%") else int(raw) / 100_000


_WHOLE = (1.0, 1.0)
# 図形の中で字が入る四角の、幅と高さの割合（図形の既定の形のとき。OOXML の図形の定義から）。
_TEXT_AREA = {
    name: area
    for area, names in (
        (_WHOLE, "rect flowChartProcess flowChartPredefinedProcess wedgeRectCallout"),
        (_WHOLE, "wedgeRoundRectCallout"),
        ((0.88, 0.88), "round1Rect round2SameRect round2DiagRect snip1Rect snip2SameRect"),
        ((0.88, 0.88), "snip2DiagRect snipRoundRect flowChartAlternateProcess plaque"),
        ((0.707, 0.707), "ellipse flowChartConnector wedgeEllipseCallout"),
        ((0.5, 0.5), "diamond flowChartDecision triangle rtTriangle"),
        ((0.65, 0.65), "hexagon octagon trapezoid frame bevel can"),
        ((0.7, 0.5), "rightArrow leftArrow"),
        ((0.5, 0.7), "upArrow downArrow"),
        ((0.75, 1.0), "homePlate"),
        ((1.0, 0.83), "foldedCorner"),
        ((1.0, 0.75), "wave"),
    )
    for name in names.split()
}


def text_area(shape: Any) -> tuple[float, float] | None:
    """字が入る四角の割合。計算できない形なら None（角丸の分は `text_box` が引く）。"""
    if shape._element.find(f".//{qn('a:custGeom')}") is not None:  # noqa: SLF001
        return None
    geom = shape._element.find(f".//{qn('a:prstGeom')}")  # noqa: SLF001
    if geom is None or geom.get("prst") == "roundRect":
        return _WHOLE
    return _TEXT_AREA.get(geom.get("prst"))


def text_box(ctx: TextContext, placed: Placed) -> Box:
    """図形の中で、字を入れられる大きさ。"""
    shape = placed.shape
    width = (shape.width or 0) * placed.sx / EMU_PER_PT
    height = (shape.height or 0) * placed.sy / EMU_PER_PT
    geom = shape._element.find(f".//{qn('a:prstGeom')}")  # noqa: SLF001
    kind = geom.get("prst") if geom is not None else None
    # 分からない形では、少なめに見る（入ると言って、はみ出させない）。
    across, down = text_area(shape) or (0.5, 0.5)
    width, height = width * across, height * down
    if kind == "roundRect":
        guide = geom.find(f".//{qn('a:gd')}")
        adj = 16667
        if guide is not None and guide.get("fmla", "").startswith("val "):
            adj = min(max(int(guide.get("fmla")[4:]), 0), 50000)
        inset = min(width, height) * adj / 100_000 * 0.29289
        width, height = width - inset * 2, height - inset * 2
    width -= (
        int(ctx.body_attr("lIns", "91440")) + int(ctx.body_attr("rIns", "91440"))
    ) / EMU_PER_PT
    height -= (
        int(ctx.body_attr("tIns", "45720")) + int(ctx.body_attr("bIns", "45720"))
    ) / EMU_PER_PT
    if ctx.body_attr("vert", "horz") != "horz":
        width, height = height, width
    columns = max(int(ctx.body_attr("numCol", "1")), 1)
    if columns > 1:
        gap = int(ctx.body_attr("spcCol", "0")) / EMU_PER_PT
        width = (width - gap * (columns - 1)) / columns
        height *= columns
    return Box(max(width, 1.0), max(height, 0.0), ctx.body_attr("wrap", "square") != "none")
