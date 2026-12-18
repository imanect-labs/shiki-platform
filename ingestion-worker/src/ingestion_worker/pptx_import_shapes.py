"""pptx 取り込み（#2038）の図形の形と箇条書きの記号。

CSS の箱で描けない形（三角・矢印・自由形など）は SVG の path に直す。座標は図形の箱の px で
書き、viewBox と大きさを一致させる（サニタイザが preserveAspectRatio を通さないため、
伸縮に頼らない）。
"""

from __future__ import annotations

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .pptx_import_convert import Box

from .pptx_style import A, Rgba, child, int_attr, path
from .pptx_style import css_num as _n
from .pptx_style import local_name as _local

_WINGDINGS = {
    "§": "■",
    "Ø": "➢",
    "ü": "✓",
    "l": "●",
    "n": "■",
    "q": "❑",
    "v": "❖",
    "Ÿ": "•",
    "o": "○",
    "ð": "⇨",
    "Ü": "✓",
}


def bullet_char(char: str, font: str | None) -> str:
    if font and font.lower().startswith("wingdings"):
        return _WINGDINGS.get(char, "•")
    if font and font.lower() == "symbol":
        return "•" if char in ("·", "\uf0b7") else char[:1] or "•"
    return char[:2] or "•"


def auto_number(kind: str, n: int) -> str:
    def roman(v: int) -> str:
        table = [
            (1000, "m"),
            (900, "cm"),
            (500, "d"),
            (400, "cd"),
            (100, "c"),
            (90, "xc"),
            (50, "l"),
            (40, "xl"),
            (10, "x"),
            (9, "ix"),
            (5, "v"),
            (4, "iv"),
            (1, "i"),
        ]
        out = ""
        for value, sym in table:
            while v >= value:
                out += sym
                v -= value
        return out

    def alpha(v: int) -> str:
        out = ""
        while v > 0:
            v, rem = divmod(v - 1, 26)
            out = chr(ord("a") + rem) + out
        return out

    n = max(1, min(n, 9999))
    if kind.startswith("alphaLc"):
        body = alpha(n)
    elif kind.startswith("alphaUc"):
        body = alpha(n).upper()
    elif kind.startswith("romanLc"):
        body = roman(n)
    elif kind.startswith("romanUc"):
        body = roman(n).upper()
    elif kind.startswith("circleNum") and n <= 20:
        return chr(0x2460 + n - 1)
    else:
        body = str(n)
    if kind.endswith("ParenBoth"):
        return f"({body})"
    if kind.endswith("ParenR"):
        return f"{body})"
    if kind.endswith("Plain"):
        return body
    return f"{body}."


def svg_shape(
    prst: str, sp_pr, box: Box, fill: Rgba | None, line: Rgba | None, line_w: float
) -> str | None:
    """多角形・自由形の図形を SVG の path で描く（CSS の箱で描けない形）。"""
    w, h = box.width, box.height
    d = None
    if prst == "custom":
        d = _cust_geom_path(path(sp_pr, "a:custGeom"), w, h)
    else:
        pts = _preset_points(prst, w, h)
        if pts is not None:
            d = "M" + " L".join(f"{_n(x)} {_n(y)}" for x, y in pts) + " Z"
    if d is None:
        return None
    fill_attr = fill.css() if fill is not None else "none"
    stroke = (
        f' stroke="{line.css()}" stroke-width="{_n(max(line_w, 0.75))}"' if line is not None else ""
    )
    return (
        f'<svg width="{_n(w)}" height="{_n(h)}" '
        f'viewBox="0 0 {_n(max(w, 0.01))} {_n(max(h, 0.01))}" '
        f'style="position:absolute;left:0;top:0;overflow:visible">'
        f'<path d="{d}" fill="{fill_attr}"{stroke}></path></svg>'
    )


def _preset_points(prst: str, w: float, h: float) -> list[tuple[float, float]] | None:
    m = min(w, h)
    if prst == "triangle":
        return [(w / 2, 0), (w, h), (0, h)]
    if prst == "rtTriangle":
        return [(0, 0), (w, h), (0, h)]
    if prst == "diamond":
        return [(w / 2, 0), (w, h / 2), (w / 2, h), (0, h / 2)]
    if prst == "parallelogram":
        a = 0.25 * m
        return [(a, 0), (w, 0), (w - a, h), (0, h)]
    if prst == "trapezoid":
        a = 0.25 * m
        return [(a, 0), (w - a, 0), (w, h), (0, h)]
    if prst == "homePlate":
        a = 0.5 * m
        return [(0, 0), (w - a, 0), (w, h / 2), (w - a, h), (0, h)]
    if prst == "chevron":
        a = 0.5 * m
        return [(0, 0), (w - a, 0), (w, h / 2), (w - a, h), (0, h), (a, h / 2)]
    if prst == "hexagon":
        a = 0.25 * m
        return [(a, 0), (w - a, 0), (w, h / 2), (w - a, h), (a, h), (0, h / 2)]
    if prst == "octagon":
        a = 0.29289 * m
        return [(a, 0), (w - a, 0), (w, a), (w, h - a), (w - a, h), (a, h), (0, h - a), (0, a)]
    if prst == "rightArrow":
        hl = 0.5 * m
        return [
            (0, h / 4),
            (w - hl, h / 4),
            (w - hl, 0),
            (w, h / 2),
            (w - hl, h),
            (w - hl, 3 * h / 4),
            (0, 3 * h / 4),
        ]
    if prst == "leftArrow":
        hl = 0.5 * m
        return [
            (w, h / 4),
            (hl, h / 4),
            (hl, 0),
            (0, h / 2),
            (hl, h),
            (hl, 3 * h / 4),
            (w, 3 * h / 4),
        ]
    if prst == "downArrow":
        hl = 0.5 * m
        return [
            (w / 4, 0),
            (3 * w / 4, 0),
            (3 * w / 4, h - hl),
            (w, h - hl),
            (w / 2, h),
            (0, h - hl),
            (w / 4, h - hl),
        ]
    if prst == "upArrow":
        hl = 0.5 * m
        return [
            (w / 4, h),
            (3 * w / 4, h),
            (3 * w / 4, hl),
            (w, hl),
            (w / 2, 0),
            (0, hl),
            (w / 4, hl),
        ]
    return None


def _cust_geom_path(cust, w: float, h: float) -> str | None:
    """自由形（custGeom）の線・曲線を SVG の path に直す（円弧は直線で代える）。"""
    lst = child(cust, "a:pathLst")
    if lst is None:
        return None
    out: list[str] = []
    for p in lst.findall(A + "path"):
        pw = int_attr(p, "w", 0) or 0
        ph = int_attr(p, "h", 0) or 0
        sx = w / pw if pw else 1.0
        sy = h / ph if ph else 1.0

        def pt(el, sx: float = sx, sy: float = sy) -> str:
            x = (int_attr(el, "x", 0) or 0) * sx
            y = (int_attr(el, "y", 0) or 0) * sy
            return f"{_n(x)} {_n(y)}"

        for cmd in p:
            local = _local(cmd)
            pts = cmd.findall(A + "pt")
            if local == "moveTo" and pts:
                out.append("M" + pt(pts[0]))
            elif local == "lnTo" and pts:
                out.append("L" + pt(pts[0]))
            elif local == "cubicBezTo" and len(pts) == 3:
                out.append("C" + " ".join(pt(x) for x in pts))
            elif local == "quadBezTo" and len(pts) == 2:
                out.append("Q" + " ".join(pt(x) for x in pts))
            elif local == "close":
                out.append("Z")
        if len(out) > 20_000:
            return None
    return " ".join(out) if out else None
