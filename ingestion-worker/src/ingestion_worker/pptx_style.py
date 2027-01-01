"""pptx 取り込み（/import/pptx・#2038）の書式解決: テーマ色・テーマフォント・書式の継承。

PowerPoint の書式は「文字列 → 段落 → 図形の lstStyle → レイアウトの同じプレースホルダ →
マスターの同じプレースホルダ → マスターの txStyles（またはプレゼンの既定）」と継承する。
python-pptx はこの継承を解かないので、ここで XML を辿って値を決める。

入力の文書は敵対的に扱う（取り込むのは人が持ち込んだファイル）。値はすべて数値・色の形に
直してから CSS に入れ、文字列をそのまま CSS へ流さない（フォント名は字種を絞る）。
"""

from __future__ import annotations

import colorsys
import math
import re
from dataclasses import dataclass

from lxml import etree

NS = {
    "a": "http://schemas.openxmlformats.org/drawingml/2006/main",
    "p": "http://schemas.openxmlformats.org/presentationml/2006/main",
    "r": "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
}
A = f"{{{NS['a']}}}"
P = f"{{{NS['p']}}}"
R = f"{{{NS['r']}}}"

_COLOR_TAGS = ("srgbClr", "schemeClr", "sysClr", "prstClr", "scrgbClr", "hslClr")
_PRESET_COLORS = {
    "black": "000000",
    "white": "FFFFFF",
    "red": "FF0000",
    "green": "008000",
    "blue": "0000FF",
    "yellow": "FFFF00",
    "gray": "808080",
    "grey": "808080",
    "darkGray": "A9A9A9",
    "lightGray": "D3D3D3",
    "orange": "FFA500",
    "navy": "000080",
}
_HEX = re.compile(r"^[0-9A-Fa-f]{6}$")
# フォント名に通す字（英数・空白・ハイフン・点・和文）。引用符・セミコロン・括弧などは落とす。
_FONT_SAFE = re.compile(r"[^\w\s\-.\u3000-\u30ff\u3400-\u9fff\uff00-\uffef]")


def child(el: etree._Element | None, tag: str) -> etree._Element | None:
    """`a:xxx` / `p:xxx` 形式の名前で直下の子を 1 つ返す。"""
    if el is None:
        return None
    prefix, _, local = tag.partition(":")
    return el.find(f"{{{NS[prefix]}}}{local}")


def path(el: etree._Element | None, *tags: str) -> etree._Element | None:
    for tag in tags:
        el = child(el, tag)
        if el is None:
            return None
    return el


def css_num(v: float) -> str:
    """CSS の数値（小数 2 桁まで・NaN/無限は 0）。"""
    if not math.isfinite(v):
        return "0"
    r = round(v, 2)
    return str(int(r)) if r == int(r) else f"{r}"


def local_name(el) -> str:
    """要素の名前空間を除いた名前（コメント・処理命令は空文字）。"""
    return etree.QName(el).localname if isinstance(el.tag, str) else ""


def int_attr(el: etree._Element | None, name: str, default: int | None = None) -> int | None:
    if el is None:
        return default
    raw = el.get(name)
    if raw is None:
        return default
    try:
        return int(raw)
    except ValueError:
        return default


@dataclass
class Theme:
    """マスター 1 つぶんの色（配色＋マッピング）とフォント。"""

    scheme: dict[str, str]
    color_map: dict[str, str]
    major_latin: str | None = None
    major_ea: str | None = None
    minor_latin: str | None = None
    minor_ea: str | None = None

    @classmethod
    def from_master(cls, master_el: etree._Element, theme_el: etree._Element | None) -> Theme:
        scheme: dict[str, str] = {}
        elements = path(theme_el, "a:themeElements")
        clr = child(elements, "a:clrScheme")
        if clr is not None:
            for slot in clr:
                if not isinstance(slot.tag, str):
                    continue
                name = etree.QName(slot).localname
                for c in slot:
                    if not isinstance(c.tag, str):
                        continue
                    local = etree.QName(c).localname
                    value = c.get("val") if local == "srgbClr" else c.get("lastClr")
                    if value and _HEX.match(value):
                        scheme[name] = value.upper()
                        break
        color_map = {
            "bg1": "lt1",
            "tx1": "dk1",
            "bg2": "lt2",
            "tx2": "dk2",
        }
        cmap = child(master_el, "p:clrMap")
        if cmap is not None:
            for key, value in cmap.attrib.items():
                color_map[key] = value
        fonts = path(elements, "a:fontScheme")

        def face(kind: str, script: str) -> str | None:
            el = path(fonts, f"a:{kind}Font", f"a:{script}")
            return safe_font(el.get("typeface")) if el is not None else None

        return cls(
            scheme=scheme,
            color_map=color_map,
            major_latin=face("major", "latin"),
            major_ea=face("major", "ea"),
            minor_latin=face("minor", "latin"),
            minor_ea=face("minor", "ea"),
        )

    def scheme_rgb(self, name: str) -> str | None:
        name = self.color_map.get(name, name)
        # phClr は親（スタイル参照）の色で、ここでは解けない。
        return self.scheme.get(name)

    def font(self, typeface: str | None) -> str | None:
        """`+mj-lt` などのテーマフォント参照を実名へ。"""
        if not typeface:
            return None
        table = {
            "+mj-lt": self.major_latin,
            "+mj-ea": self.major_ea,
            "+mn-lt": self.minor_latin,
            "+mn-ea": self.minor_ea,
        }
        if typeface in table:
            return table[typeface]
        if typeface.startswith("+"):
            return None
        return safe_font(typeface)


def safe_font(name: str | None) -> str | None:
    if not name:
        return None
    cleaned = _FONT_SAFE.sub("", name).strip()[:64]
    return cleaned or None


@dataclass(frozen=True)
class Rgba:
    r: int
    g: int
    b: int
    a: float = 1.0

    def css(self) -> str:
        if self.a >= 0.999:
            return f"#{self.r:02x}{self.g:02x}{self.b:02x}"
        return f"rgba({self.r}, {self.g}, {self.b}, {round(self.a, 3)})"


def _clamp(v: float) -> int:
    return max(0, min(255, round(v)))


def color_of(el: etree._Element | None, theme: Theme) -> Rgba | None:
    """色の選択要素（srgbClr 等）を親に持つ要素（solidFill・fontRef 等）から色を解く。"""
    if el is None:
        return None
    for c in el:
        if not isinstance(c.tag, str):
            continue
        local = etree.QName(c).localname
        if local in _COLOR_TAGS:
            return _resolve_color_choice(c, theme)
    return None


def _resolve_color_choice(c: etree._Element, theme: Theme) -> Rgba | None:
    local = etree.QName(c).localname
    hexv: str | None = None
    if local == "srgbClr":
        hexv = c.get("val")
    elif local == "schemeClr":
        hexv = theme.scheme_rgb(c.get("val", ""))
    elif local == "sysClr":
        hexv = c.get("lastClr") or ("000000" if c.get("val") == "windowText" else "FFFFFF")
    elif local == "prstClr":
        hexv = _PRESET_COLORS.get(c.get("val", ""))
    elif local == "scrgbClr":
        try:
            rgb = [int(c.get(k, "0")) / 100000 for k in ("r", "g", "b")]
        except ValueError:
            return None
        hexv = "".join(f"{_clamp(v * 255):02X}" for v in rgb)
    if not hexv or not _HEX.match(hexv):
        return None
    r, g, b = (int(hexv[i : i + 2], 16) for i in (0, 2, 4))
    return _apply_mods(Rgba(r, g, b), c)


def _apply_mods(color: Rgba, c: etree._Element) -> Rgba:
    r, g, b, a = color.r / 255, color.g / 255, color.b / 255, color.a
    for mod in c:
        if not isinstance(mod.tag, str):
            continue
        name = etree.QName(mod).localname
        try:
            val = int(mod.get("val", "0")) / 100000
        except ValueError:
            continue
        if name == "alpha":
            a = max(0.0, min(1.0, val))
        elif name == "tint":
            # 白へ寄せる（val は元の色の割合）。
            r, g, b = (x + (1 - x) * (1 - val) for x in (r, g, b))
        elif name == "shade":
            r, g, b = (x * val for x in (r, g, b))
        elif name in ("lumMod", "lumOff", "satMod"):
            h, lum, s = colorsys.rgb_to_hls(r, g, b)
            if name == "lumMod":
                lum *= val
            elif name == "lumOff":
                lum += val
            else:
                s *= val
            r, g, b = colorsys.hls_to_rgb(h, max(0.0, min(1.0, lum)), max(0.0, min(1.0, s)))
    return Rgba(_clamp(r * 255), _clamp(g * 255), _clamp(b * 255), a)


def fill_color(fill_parent: etree._Element | None, theme: Theme) -> tuple[bool, Rgba | None]:
    """塗りの指定（spPr・tcPr・bgPr など）から色を解く。

    戻り値の 1 つ目は「この要素が塗りを決めたか」（noFill も決めたうちに入る）。
    グラデーションは最初の色で代える（形は保ち、色の印象を残す）。
    """
    if fill_parent is None:
        return False, None
    for c in fill_parent:
        if not isinstance(c.tag, str):
            continue
        local = etree.QName(c).localname
        if local == "noFill":
            return True, None
        if local == "solidFill":
            return True, color_of(c, theme)
        if local == "gradFill":
            first = path(c, "a:gsLst", "a:gs")
            return True, color_of(first, theme)
        if local == "pattFill":
            return True, color_of(child(c, "a:fgClr"), theme)
        if local == "grpFill":
            return False, None
    return False, None


# 文字列自身の書式。文字列の rPr と、所属する段落の pPr/defRPr をこの順に見る（lstStyle より強い）。
RunProps = etree._Element | None | list[etree._Element | None]


def _own(rpr: RunProps) -> list[etree._Element]:
    items = rpr if isinstance(rpr, list) else [rpr]
    return [el for el in items if el is not None]


class TextStyles:
    """段落・文字の書式を、継承の鎖（lstStyle の並び）から解く。"""

    def __init__(
        self,
        chain: list[etree._Element | None],
        theme: Theme,
        default_color: Rgba | None,
        color_depth: int | None = None,
    ):
        self.chain = [el for el in chain if el is not None]
        self.theme = theme
        self.default_color = default_color
        # 文字色は鎖の先頭 `color_depth` 個 → `default_color` → 残りの鎖の順に見る。図形のスタイル
        # （fontRef）や表スタイルの文字色は、図形自身の指定より弱く、プレゼンの既定（tx1）より強い。
        self.color_depth = color_depth
        cut = len(chain) if color_depth is None else color_depth
        self._strong = [el for el in chain[:cut] if el is not None]
        self._weak = [el for el in chain[cut:] if el is not None]

    def level_pprs(self, level: int) -> list[etree._Element]:
        tag = f"a:lvl{min(max(level, 0), 8) + 1}pPr"
        return [p for p in (child(el, tag) for el in self.chain) if p is not None]

    def ppr_attr(self, own: etree._Element | None, level: int, name: str) -> str | None:
        for ppr in [own, *self.level_pprs(level)]:
            if ppr is not None and ppr.get(name) is not None:
                return ppr.get(name)
        return None

    def ppr_child(self, own: etree._Element | None, level: int, tag: str) -> etree._Element | None:
        for ppr in [own, *self.level_pprs(level)]:
            found = child(ppr, tag)
            if found is not None:
                return found
        return None

    def bullet(self, own: etree._Element | None, level: int) -> etree._Element | None:
        """箇条書きの指定（buNone/buChar/buAutoNum のうち最初に見つかったもの）。"""
        for ppr in [own, *self.level_pprs(level)]:
            if ppr is None:
                continue
            for tag in ("a:buNone", "a:buChar", "a:buAutoNum"):
                found = child(ppr, tag)
                if found is not None:
                    return found
        return None

    def run_attr(self, rpr: RunProps, level: int, name: str) -> str | None:
        for own in _own(rpr):
            if own.get(name) is not None:
                return own.get(name)
        for ppr in self.level_pprs(level):
            d = child(ppr, "a:defRPr")
            if d is not None and d.get(name) is not None:
                return d.get(name)
        return None

    def run_color(self, rpr: RunProps, level: int) -> Rgba | None:
        tag = f"a:lvl{min(max(level, 0), 8) + 1}pPr"

        def first(elements: list[etree._Element | None]) -> Rgba | None:
            for el in elements:
                decided, color = fill_color(el, self.theme)
                if decided and color is not None:
                    return color
            return None

        strong = [*_own(rpr), *(path(el, tag, "a:defRPr") for el in self._strong)]
        weak = [path(el, tag, "a:defRPr") for el in self._weak]
        return first(strong) or self.default_color or first(weak)

    def run_font(self, rpr: RunProps, level: int, script: str) -> str | None:
        for el in [*_own(rpr), *(child(p, "a:defRPr") for p in self.level_pprs(level))]:
            face = child(el, f"a:{script}")
            if face is not None and face.get("typeface"):
                return self.theme.font(face.get("typeface"))
        return None
