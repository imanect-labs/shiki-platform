"""pptx → 自前スライド（.slide）の変換本体（/import/pptx・#2038）。

方針は「元の見た目を保つ」: 図形・文字・表・画像を、元の位置と大きさのまま 1280×720 の
キャンバスへ絶対配置する（`<section class="layout-free">` の直下に置く。design.ts が
この版面の余白と既定の飾りを外す）。テーマの組み直しはしない。

- 画像は本文に埋めず、`<img data-shiki-import="img-N">` の目印と画像の一覧を返す。
  ドライブへの保存と目印の差し替え（`data-shiki-node`）は Rust 側が呼び出した人の権限で行う
  （worker はストレージに触れない）。
- 再現できない要素（グラフ・SmartArt・埋め込みオブジェクトなど）は点線の枠と名前を置き、
  レポートにスライド番号つきで残す（黙って消さない）。
- 出力は HTML 文字列で、サーバの ammonia（PIT-40 第1層）を必ず通る。ここでは属性値を
  数値・色の形に直してから書き、文字は html.escape する（サニタイザだけに頼らない）。
"""

from __future__ import annotations

import base64
import hashlib
import html
import math
from dataclasses import dataclass, field

from lxml import etree
from pptx.opc.constants import RELATIONSHIP_TYPE as RT
from pptx.oxml import parse_xml

from .pptx_import_media import viewable_image
from .pptx_import_shapes import auto_number, bullet_char, svg_shape
from .pptx_style import (
    NS,
    A,
    P,
    R,
    Rgba,
    TextStyles,
    Theme,
    child,
    color_of,
    fill_color,
    int_attr,
    path,
)
from .pptx_style import (
    css_num as _n,
)
from .pptx_style import (
    local_name as _local,
)

SLIDE_W = 1280
SLIDE_H = 720
MC = "{http://schemas.openxmlformats.org/markup-compatibility/2006}"

# 表示できる画像（ブラウザがそのまま描けるもの）。EMF/WMF/TIFF は置き換えの枠にする。
_IMAGE_EXT = {
    "image/png": "png",
    "image/jpeg": "jpg",
    "image/gif": "gif",
    "image/bmp": "bmp",
    "image/webp": "webp",
}

_LABELS = {
    "chart": "グラフ",
    "smartart": "SmartArt",
    "ole": "埋め込みオブジェクト",
    "media": "動画・音声（最初の画面だけを画像で入れました）",
    "image_format": "表示できない形式の画像（EMF・WMF など）",
    "image_linked": "外部にリンクした画像",
    "image_limit": "数・大きさの上限を超えた画像",
    "shape_approx": "形を近い形で代えた図形",
    "element_limit": "要素が多すぎて途中までにしたスライド",
    "slide_limit": "枚数の上限を超えたスライド",
    "other": "取り込めない要素",
}

_PLACEHOLDER_LABEL = {
    "chart": "グラフ",
    "smartart": "SmartArt",
    "ole": "埋め込みオブジェクト",
    "image_format": "画像（表示できない形式）",
    "image_linked": "画像（外部リンク）",
    "image_limit": "画像（上限超え）",
    "other": "取り込めない要素",
}


@dataclass
class Limits:
    max_slides: int = 300
    max_elements_per_slide: int = 3000
    max_depth: int = 16
    max_images: int = 200
    max_image_bytes: int = 15 * 1024 * 1024
    max_total_image_bytes: int = 60 * 1024 * 1024
    max_text_chars: int = 1_000_000
    # 出力 HTML の合計（マスターの装飾は全スライドに繰り返し写すので、入力が小さくても膨らみうる）。
    max_html_chars: int = 40_000_000
    # 1 枚の HTML。エディタの砂箱は 1,000,000 文字を超える変更を受け取らない（editor-bridge.ts の
    # MAX_HTML_BYTES）ので、画像の参照の差し替えやサニタイズで増える分を見込んで下に置く。
    max_slide_html_chars: int = 800_000
    # 表示側（drive-image-load.ts の MAX_PIXELS）が描ける画素数。
    max_image_pixels: int = 48_000_000


@dataclass(frozen=True)
class Xf:
    """EMU → px の写像（グループの子座標系を親へ写すために合成する）。"""

    sx: float
    ox: float
    sy: float
    oy: float

    def x(self, emu: float) -> float:
        return self.sx * emu + self.ox

    def y(self, emu: float) -> float:
        return self.sy * emu + self.oy


@dataclass
class Box:
    left: float
    top: float
    width: float
    height: float
    rot: float = 0.0
    flip_h: bool = False
    flip_v: bool = False

    def css(self) -> str:
        s = (
            f"position:absolute;left:{_n(self.left)}px;top:{_n(self.top)}px;"
            f"width:{_n(self.width)}px;height:{_n(self.height)}px"
        )
        transforms = []
        if self.rot:
            transforms.append(f"rotate({_n(self.rot)}deg)")
        if self.flip_h:
            transforms.append("scaleX(-1)")
        if self.flip_v:
            transforms.append("scaleY(-1)")
        if transforms:
            s += ";transform:" + " ".join(transforms)
        return s


class OutputTooLargeError(Exception):
    """変換結果が上限を超えた（小さな pptx でも繰り返しで膨らむ・途中で打ち切って断る）。"""


@dataclass
class SlideCtx:
    number: int
    part: object
    theme: Theme
    layout_el: etree._Element
    master_el: etree._Element
    elements: int = 0
    html_chars: int = 0
    over_limit: bool = False


@dataclass
class Converted:
    slides: list[dict] = field(default_factory=list)
    images: list[dict] = field(default_factory=list)
    skipped: dict[str, set[int]] = field(default_factory=dict)
    title: str | None = None

    def report(self) -> dict:
        return {
            "slides": len(self.slides),
            "images": len(self.images),
            "skipped": [
                {"kind": kind, "label": _LABELS.get(kind, kind), "slides": sorted(nums)}
                for kind, nums in sorted(self.skipped.items())
            ],
        }


def _int(raw: str | None, default: int = 0) -> int:
    """属性の整数（無い・読めなければ既定値）。"""
    try:
        return int(raw) if raw is not None else default
    except ValueError:
        return default


def _esc(text: str) -> str:
    return html.escape(text, quote=True)


class DeckConverter:
    def __init__(self, prs, limits: Limits | None = None):
        self.prs = prs
        self.limits = limits or Limits()
        sw = prs.slide_width or 12192000
        sh = prs.slide_height or 6858000
        self.scale = min(SLIDE_W / sw, SLIDE_H / sh)
        self.base = Xf(
            self.scale, (SLIDE_W - sw * self.scale) / 2, self.scale, (SLIDE_H - sh * self.scale) / 2
        )
        self.default_text = child(prs.part._element, "p:defaultTextStyle")
        self.out = Converted()
        self._image_keys: dict[str, str] = {}
        self._image_bytes = 0
        self._text_chars = 0
        self._html_chars = 0
        self._themes: dict[int, Theme] = {}
        self._table_styles = self._load_table_styles()

    # ── 全体 ──────────────────────────────────────────────────────────────

    def convert(self) -> Converted:
        title = self.prs.core_properties.title
        self.out.title = title.strip()[:200] if isinstance(title, str) and title.strip() else None
        for number, slide in enumerate(self.prs.slides, start=1):
            if number > self.limits.max_slides:
                self._skip("slide_limit", number)
                continue
            self.out.slides.append(self._slide(number, slide))
        return self.out

    def _theme(self, master) -> Theme:
        key = id(master.part)
        if key not in self._themes:
            theme_el = None
            try:
                theme_el = parse_xml(master.part.part_related_by(RT.THEME).blob)
            except (KeyError, etree.XMLSyntaxError, ValueError):
                theme_el = None
            self._themes[key] = Theme.from_master(master._element, theme_el)
        return self._themes[key]

    def _load_table_styles(self) -> dict[str, etree._Element]:
        try:
            el = parse_xml(self.prs.part.part_related_by(RT.TABLE_STYLES).blob)
        except (KeyError, etree.XMLSyntaxError, ValueError):
            return {}
        return {s.get("styleId", ""): s for s in el.findall(A + "tblStyle")}

    def _skip(self, kind: str, number: int) -> None:
        self.out.skipped.setdefault(kind, set()).add(number)

    def _slide(self, number: int, slide) -> dict:
        layout = slide.slide_layout
        master = layout.slide_master
        ctx = SlideCtx(number, slide.part, self._theme(master), layout._element, master._element)
        parts: list[str] = []
        bg_color, bg_html = self._background(ctx, slide, layout, master)
        if bg_html:
            parts.append(bg_html)
        show_on_slide = slide._element.get("showMasterSp") != "0"
        if show_on_slide and layout._element.get("showMasterSp") != "0":
            parts.extend(
                self._tree(
                    _sp_tree(master._element), self.base, ctx, master.part, depth=0, skip_ph=True
                )
            )
        if show_on_slide:
            parts.extend(
                self._tree(
                    _sp_tree(layout._element), self.base, ctx, layout.part, depth=0, skip_ph=True
                )
            )
        parts.extend(
            self._tree(_sp_tree(slide._element), self.base, ctx, slide.part, depth=0, skip_ph=False)
        )
        if ctx.over_limit:
            self._skip("element_limit", number)
        notes = ""
        if slide.has_notes_slide:
            frame = slide.notes_slide.notes_text_frame
            if frame is not None:
                notes = frame.text[:20_000]
        return {
            "html": '<section class="layout-free">' + "".join(parts) + "</section>",
            "notes": notes,
            "bg": {"color": bg_color},
            "hidden": slide._element.get("show") == "0",
        }

    # ── 背景 ──────────────────────────────────────────────────────────────

    def _background(self, ctx: SlideCtx, slide, layout, master) -> tuple[str, str]:
        for owner in (slide, layout, master):
            bg = path(owner._element, "p:cSld", "p:bg")
            if bg is None:
                continue
            bg_pr = child(bg, "p:bgPr")
            if bg_pr is not None:
                blip = path(bg_pr, "a:blipFill", "a:blip")
                if blip is not None:
                    box = Box(0, 0, SLIDE_W, SLIDE_H)
                    img = self._image(
                        blip, owner.part, ctx, box, child(child(bg_pr, "a:blipFill"), "a:srcRect")
                    )
                    return self._bg_fallback(ctx), img
                decided, color = fill_color(bg_pr, ctx.theme)
                if decided:
                    return (color.css() if color else "#ffffff"), ""
            bg_ref = child(bg, "p:bgRef")
            if bg_ref is not None:
                color = color_of(bg_ref, ctx.theme)
                if color is not None:
                    return color.css(), ""
        return self._bg_fallback(ctx), ""

    @staticmethod
    def _bg_fallback(ctx: SlideCtx) -> str:
        hexv = ctx.theme.scheme_rgb("bg1")
        return f"#{hexv.lower()}" if hexv else "#ffffff"

    # ── 図形の木 ──────────────────────────────────────────────────────────

    def _tree(self, tree, xf: Xf, ctx: SlideCtx, part, depth: int, skip_ph: bool) -> list[str]:
        out: list[str] = []
        if tree is None:
            return out
        for el in tree:
            if ctx.over_limit:
                break
            local = _local(el)
            if local in ("nvGrpSpPr", "grpSpPr", "extLst", ""):
                continue
            if local == "AlternateContent":
                fallback = el.find(MC + "Fallback")
                if fallback is not None and depth < self.limits.max_depth:
                    out.extend(self._tree(fallback, xf, ctx, part, depth + 1, skip_ph))
                continue
            if skip_ph and _ph(el) is not None:
                continue
            # 描く要素だけを数える（マスターの飛ばすプレースホルダは数えない）。
            ctx.elements += 1
            if ctx.elements > self.limits.max_elements_per_slide:
                ctx.over_limit = True
                break
            if local == "sp":
                out.append(self._emit(self._shape(el, xf, ctx, part), ctx))
            elif local == "pic":
                out.append(self._emit(self._picture(el, xf, ctx, part), ctx))
            elif local == "cxnSp":
                out.append(self._emit(self._connector(el, xf, ctx), ctx))
            elif local == "grpSp":
                if depth >= self.limits.max_depth:
                    self._skip("other", ctx.number)
                    continue
                # 文字・余白・表の寸法もグループの拡縮に合わせる（self.scale を一時的に替える）。
                inner = _group_xf(el, xf)
                saved = self.scale
                self.scale = math.sqrt(abs(inner.sx * inner.sy)) or saved
                try:
                    out.extend(self._tree(el, inner, ctx, part, depth + 1, skip_ph))
                finally:
                    self.scale = saved
            elif local == "graphicFrame":
                out.append(self._emit(self._frame(el, xf, ctx, part), ctx))
            elif local == "contentPart":
                self._skip("other", ctx.number)
        return [h for h in out if h]

    def _emit(self, html_part: str, ctx: SlideCtx) -> str:
        """出力の量を数える。

        1 枚の上限を超える要素は描かずに打ち切りとして報告する（編集で保存できないスライドを
        作らない）。合計の上限を超えたら変換ごと断る（メモリを使い切らない）。
        """
        if ctx.html_chars + len(html_part) > self.limits.max_slide_html_chars:
            ctx.over_limit = True
            return ""
        ctx.html_chars += len(html_part)
        self._html_chars += len(html_part)
        if self._html_chars > self.limits.max_html_chars:
            raise OutputTooLargeError
        return html_part

    # ── プレースホルダの継承 ────────────────────────────────────────────────

    def _inherited(self, el, ctx: SlideCtx) -> tuple[etree._Element | None, etree._Element | None]:
        """スライドのプレースホルダに対応するレイアウト・マスターのプレースホルダ。"""
        ph = _ph(el)
        if ph is None:
            return None, None
        ph_type = ph.get("type", "obj")
        idx = ph.get("idx", "0")
        layout_ph = None
        candidates = (
            [e for e in _sp_tree(ctx.layout_el) if _ph(e) is not None]
            if _sp_tree(ctx.layout_el) is not None
            else []
        )
        for e in candidates:
            if _ph(e).get("idx", "0") == idx:
                layout_ph = e
                break
        if layout_ph is None:
            for e in candidates:
                if _ph(e).get("type", "obj") == ph_type:
                    layout_ph = e
                    break
        master_type = _master_type(layout_ph if layout_ph is not None else el)
        master_ph = None
        tree = _sp_tree(ctx.master_el)
        if tree is not None:
            for e in tree:
                p = _ph(e)
                if p is not None and _master_type(e) == master_type:
                    master_ph = e
                    break
        return layout_ph, master_ph

    def _xfrm(self, el, ctx: SlideCtx) -> etree._Element | None:
        own = path(el, "p:spPr", "a:xfrm")
        if own is not None and child(own, "a:off") is not None:
            return own
        for inherited in self._inherited(el, ctx):
            x = path(inherited, "p:spPr", "a:xfrm")
            if x is not None and child(x, "a:off") is not None:
                return x
        return None

    # ── 図形（文字・塗り・線） ────────────────────────────────────────────────

    def _shape(self, sp, xf: Xf, ctx: SlideCtx, part) -> str:
        xfrm = self._xfrm(sp, ctx)
        if xfrm is None:
            return ""
        box = _box(xfrm, xf)
        sp_pr = child(sp, "p:spPr")
        style = child(sp, "p:style")
        tx_body = child(sp, "p:txBody")
        has_text = tx_body is not None and any(
            (t.text or "").strip() for t in tx_body.iter(A + "t")
        )
        is_ph = _ph(sp) is not None
        # 空のプレースホルダは発表（スライドショー）では塗りごと出ないので描かない。
        if is_ph and not has_text:
            return ""
        geom = path(sp_pr, "a:prstGeom")
        prst = (
            geom.get("prst", "rect")
            if geom is not None
            else ("custom" if path(sp_pr, "a:custGeom") is not None else "rect")
        )
        if prst in ("line", "straightConnector1"):
            return self._connector(sp, xf, ctx)
        fill = self._shape_fill(sp_pr, style, ctx)
        line_color, line_w, dashed = self._shape_line(sp_pr, style, ctx)
        blip = path(sp_pr, "a:blipFill", "a:blip")
        if fill is None and line_color is None and not has_text and blip is None:
            return ""
        inner = ""
        if blip is not None:
            inner += self._image(
                blip,
                part,
                ctx,
                Box(0, 0, box.width, box.height),
                path(sp_pr, "a:blipFill", "a:srcRect"),
            )
        text = self._text_block(sp, tx_body, ctx, part, box) if has_text else ""
        outline = (
            f"{_n(max(line_w, 0.75))}px {'dashed' if dashed else 'solid'} {line_color.css()}"
            if line_color
            else None
        )
        svg = svg_shape(prst, sp_pr, box, fill, line_color, line_w)
        if svg is None and prst not in _CSS_SHAPES:
            self._skip("shape_approx", ctx.number)
        if svg is not None:
            return f'<div style="{box.css()}">{svg}{inner}{text}</div>'
        css = [box.css()]
        if fill is not None:
            css.append(f"background-color:{fill.css()}")
        if outline:
            css.append(f"border:{outline}")
        radius = _css_radius(prst, box)
        if radius:
            css.append(f"border-radius:{radius}")
        if inner:
            css.append("overflow:hidden")
        return f'<div style="{";".join(css)}">{inner}{text}</div>'

    def _shape_fill(self, sp_pr, style, ctx: SlideCtx) -> Rgba | None:
        decided, color = fill_color(sp_pr, ctx.theme)
        if decided:
            return color
        if path(sp_pr, "a:blipFill") is not None:
            return None
        ref = child(style, "a:fillRef")
        if ref is not None and int_attr(ref, "idx", 0):
            return color_of(ref, ctx.theme)
        return None

    def _shape_line(self, sp_pr, style, ctx: SlideCtx) -> tuple[Rgba | None, float, bool]:
        ln = child(sp_pr, "a:ln")
        width_emu = int_attr(ln, "w", None)
        dash = path(ln, "a:prstDash")
        dashed = dash is not None and dash.get("val", "solid") != "solid"
        decided, color = fill_color(ln, ctx.theme)
        if not decided:
            ref = child(style, "a:lnRef")
            idx = int_attr(ref, "idx", 0) or 0
            if ref is not None and idx:
                color = color_of(ref, ctx.theme)
                width_emu = width_emu or {1: 9525, 2: 12700, 3: 19050}.get(idx, 12700)
            else:
                color = None
        width = (width_emu or 12700) * self.scale
        return color, width, dashed

    def _connector(self, el, xf: Xf, ctx: SlideCtx) -> str:
        xfrm = path(el, "p:spPr", "a:xfrm")
        if xfrm is None:
            return ""
        box = _box(xfrm, xf)
        color, width, dashed = self._shape_line(child(el, "p:spPr"), child(el, "p:style"), ctx)
        if color is None:
            return ""
        x1, x2 = (
            (box.left + box.width, box.left) if box.flip_h else (box.left, box.left + box.width)
        )
        y1, y2 = (box.top + box.height, box.top) if box.flip_v else (box.top, box.top + box.height)
        if box.rot:
            cx, cy = box.left + box.width / 2, box.top + box.height / 2
            (x1, y1), (x2, y2) = (
                _rotate(x1, y1, cx, cy, box.rot),
                _rotate(x2, y2, cx, cy, box.rot),
            )
        length = math.hypot(x2 - x1, y2 - y1)
        angle = math.degrees(math.atan2(y2 - y1, x2 - x1))
        w = max(width, 0.75)
        return (
            f'<div style="position:absolute;left:{_n(x1)}px;top:{_n(y1 - w / 2)}px;'
            f"width:{_n(length)}px;"
            f"height:0;border-top:{_n(w)}px {'dashed' if dashed else 'solid'} {color.css()};"
            f'transform-origin:0 {_n(w / 2)}px;transform:rotate({_n(angle)}deg)"></div>'
        )

    # ── 文字 ──────────────────────────────────────────────────────────────

    def _text_block(self, sp, tx_body, ctx: SlideCtx, part, box: Box) -> str:
        """図形の中の文字（余白・縦位置・縦書き・自動縮小を含む）。"""
        layout_ph, master_ph = self._inherited(sp, ctx)
        body_prs = [child(tx_body, "a:bodyPr")] + [
            path(e, "p:txBody", "a:bodyPr") for e in (layout_ph, master_ph)
        ]

        def body_attr(name: str) -> str | None:
            for b in body_prs:
                if b is not None and b.get(name) is not None:
                    return b.get(name)
            return None

        own_body = body_prs[0]
        autofit = child(own_body, "a:normAutofit")
        font_scale = (int_attr(autofit, "fontScale", 100000) or 100000) / 100000
        ln_reduce = (int_attr(autofit, "lnSpcReduction", 0) or 0) / 100000
        insets = {
            k: _int(body_attr(k), d) * self.scale
            for k, d in (("lIns", 91440), ("tIns", 45720), ("rIns", 91440), ("bIns", 45720))
        }
        anchor = {"t": "flex-start", "ctr": "center", "b": "flex-end"}.get(
            body_attr("anchor") or "t", "flex-start"
        )
        vert = body_attr("vert") or "horz"
        styles = self._styles_for(sp, tx_body, ctx, layout_ph, master_ph)
        paragraphs = self._paragraphs(tx_body, styles, ctx, part, font_scale, ln_reduce)
        css = [
            "position:absolute;inset:0;display:flex;flex-direction:column",
            f"justify-content:{anchor}",
            "padding:"
            + " ".join(f"{_n(insets.get(k, 0))}px" for k in ("tIns", "rIns", "bIns", "lIns")),
        ]
        if vert in ("vert", "eaVert", "wordArtVertRtl", "mongolianVert"):
            css.append("writing-mode:vertical-rl")
        if body_attr("wrap") == "none":
            css.append("white-space:nowrap")
        return f'<div style="{";".join(css)}">{paragraphs}</div>'

    def _styles_for(self, sp, tx_body, ctx: SlideCtx, layout_ph, master_ph) -> TextStyles:
        own = child(tx_body, "a:lstStyle")
        ph = _ph(sp)
        default_color = color_of(path(sp, "p:style", "a:fontRef"), ctx.theme)
        if ph is None:
            return TextStyles([own, self.default_text], ctx.theme, default_color, color_depth=1)
        kind = _master_type(layout_ph if layout_ph is not None else sp)
        tx_styles = path(ctx.master_el, "p:txStyles")
        master_style = child(
            tx_styles,
            "p:titleStyle"
            if kind == "title"
            else "p:bodyStyle"
            if kind == "body"
            else "p:otherStyle",
        )
        chain = [
            own,
            path(layout_ph, "p:txBody", "a:lstStyle"),
            path(master_ph, "p:txBody", "a:lstStyle"),
            master_style,
        ]
        return TextStyles(chain, ctx.theme, default_color)

    def _paragraphs(
        self, tx_body, styles: TextStyles, ctx: SlideCtx, part, font_scale: float, ln_reduce: float
    ) -> str:
        parts: list[str] = []
        counters: dict[int, int] = {}
        for p in tx_body.findall(A + "p"):
            ppr = child(p, "a:pPr")
            level = int_attr(ppr, "lvl", 0) or 0
            runs, first_size, first_color, text_len = self._runs(
                p, styles, level, ctx, part, font_scale
            )
            if first_size is None:
                end = [child(p, "a:endParaRPr"), child(ppr, "a:defRPr")]
                first_size = self._font_px(styles.run_attr(end, level, "sz"), font_scale)
            css = ["margin:0", "white-space:pre-wrap", f"font-size:{_n(first_size)}px"]
            algn = styles.ppr_attr(ppr, level, "algn")
            if algn in ("ctr", "r", "just", "dist"):
                css.append(
                    "text-align:"
                    + {"ctr": "center", "r": "right", "just": "justify", "dist": "justify"}[algn]
                )
            line_height = self._line_height(styles.ppr_child(ppr, level, "a:lnSpc"), ln_reduce)
            css.append(f"line-height:{line_height}")
            for tag, prop in (("a:spcBef", "margin-top"), ("a:spcAft", "margin-bottom")):
                v = self._spacing(styles.ppr_child(ppr, level, tag))
                if v:
                    css.append(f"{prop}:{v}")
            mar_l = _int(styles.ppr_attr(ppr, level, "marL"))
            indent = _int(styles.ppr_attr(ppr, level, "indent"))
            bullet_html = ""
            bullet = styles.bullet(ppr, level) if text_len else None
            if bullet is not None and _local(bullet) != "buNone":
                bullet_html = self._bullet(bullet, styles, ppr, level, counters, first_color)
            else:
                counters.pop(level, None)
            if mar_l:
                css.append(f"padding-left:{_n(mar_l * self.scale)}px")
            if indent:
                css.append(f"text-indent:{_n(indent * self.scale)}px")
            if bullet_html:
                width = max(-indent * self.scale, 0)
                bullet_html = (
                    '<span style="display:inline-block;text-indent:0;'
                    f'min-width:{_n(width)}px">{bullet_html}</span>'
                )
            content = bullet_html + runs if runs else "<br>"
            parts.append(f'<p style="{";".join(css)}">{content}</p>')
        return "".join(parts)

    def _runs(self, p, styles: TextStyles, level: int, ctx: SlideCtx, part, font_scale: float):
        out: list[str] = []
        first_size = None
        first_color = None
        text_len = 0
        # 段落の既定の文字書式（pPr/defRPr）は文字列の rPr の次に効く。
        para_rpr = path(p, "a:pPr", "a:defRPr")
        for el in p:
            local = _local(el)
            if local == "br":
                out.append("<br>")
                continue
            if local not in ("r", "fld"):
                continue
            rpr = [child(el, "a:rPr"), para_rpr]
            t = child(el, "a:t")
            text = (t.text or "") if t is not None else ""
            if local == "fld" and el.get("type") == "slidenum":
                text = str(ctx.number)
            if not text:
                continue
            budget = self.limits.max_text_chars - self._text_chars
            if budget <= 0:
                break
            text = text[:budget]
            self._text_chars += len(text)
            text_len += len(text.strip())
            size = self._font_px(styles.run_attr(rpr, level, "sz"), font_scale)
            color = styles.run_color(rpr, level)
            if first_size is None:
                first_size, first_color = size, color
            css = [f"font-size:{_n(size)}px"]
            if styles.run_attr(rpr, level, "b") in ("1", "true"):
                css.append("font-weight:700")
            if styles.run_attr(rpr, level, "i") in ("1", "true"):
                css.append("font-style:italic")
            deco = []
            if (styles.run_attr(rpr, level, "u") or "none") != "none":
                deco.append("underline")
            if (styles.run_attr(rpr, level, "strike") or "noStrike") != "noStrike":
                deco.append("line-through")
            if deco:
                css.append("text-decoration:" + " ".join(deco))
            if styles.run_attr(rpr, level, "cap") == "all":
                css.append("text-transform:uppercase")
            baseline = _int(styles.run_attr(rpr, level, "baseline"))
            if baseline:
                css.append(f"vertical-align:{'super' if baseline > 0 else 'sub'}")
            if color is not None:
                css.append(f"color:{color.css()}")
            faces = [
                f
                for f in (styles.run_font(rpr, level, "latin"), styles.run_font(rpr, level, "ea"))
                if f
            ]
            if not faces:
                faces = [f for f in (ctx.theme.minor_latin, ctx.theme.minor_ea) if f]
            if faces:
                css.append(
                    "font-family:"
                    + ",".join(f"'{f}'" for f in dict.fromkeys(faces))
                    # 手元に無い書体はテーマの本文書体で代える（serif に落とさない）。
                    + ",var(--slide-font-body)"
                )
            span = f'<span style="{";".join(css)}">{_esc(text)}</span>'
            href = _hyperlink(rpr[0], part)
            if href:
                span = f'<a href="{_esc(href)}">{span}</a>'
            out.append(span)
        return "".join(out), first_size, first_color, text_len

    def _font_px(self, sz: str | None, font_scale: float) -> float:
        hundredths = _int(sz, 1800)
        hundredths = max(100, min(hundredths, 400000))
        return hundredths / 100 * 12700 * self.scale * font_scale

    def _line_height(self, ln_spc, reduce: float) -> str:
        pct = path(ln_spc, "a:spcPct")
        pts = path(ln_spc, "a:spcPts")
        if pts is not None:
            v = int_attr(pts, "val", 0) or 0
            return f"{_n(v / 100 * 12700 * self.scale)}px"
        ratio = (int_attr(pct, "val", 100000) or 100000) / 100000 if pct is not None else 1.0
        return _n(max(0.5, 1.2 * (ratio - reduce)))

    def _spacing(self, spc) -> str | None:
        pts = path(spc, "a:spcPts")
        if pts is not None:
            v = int_attr(pts, "val", 0) or 0
            return f"{_n(v / 100 * 12700 * self.scale)}px" if v else None
        pct = path(spc, "a:spcPct")
        if pct is not None:
            v = int_attr(pct, "val", 0) or 0
            return f"{_n(1.2 * v / 100000)}em" if v else None
        return None

    def _bullet(
        self,
        bullet,
        styles: TextStyles,
        ppr,
        level: int,
        counters: dict[int, int],
        color: Rgba | None,
    ) -> str:
        clr = styles.ppr_child(ppr, level, "a:buClr")
        bullet_color = color_of(clr, styles.theme) or color
        style = f' style="color:{bullet_color.css()}"' if bullet_color else ""
        if _local(bullet) == "buAutoNum":
            start = int_attr(bullet, "startAt", 1) or 1
            counters[level] = counters.get(level, start - 1) + 1
            for deeper in [k for k in counters if k > level]:
                counters.pop(deeper)
            label = auto_number(bullet.get("type", "arabicPeriod"), counters[level])
            return f"<span{style}>{_esc(label)}</span>"
        counters.pop(level, None)
        font = styles.ppr_child(ppr, level, "a:buFont")
        char = bullet_char(
            bullet.get("char", "•"), font.get("typeface") if font is not None else None
        )
        return f"<span{style}>{_esc(char)}</span>"

    # ── 画像 ──────────────────────────────────────────────────────────────

    def _picture(self, pic, xf: Xf, ctx: SlideCtx, part) -> str:
        xfrm = self._xfrm(pic, ctx)
        if xfrm is None:
            return ""
        box = _box(xfrm, xf)
        nv_pr = path(pic, "p:nvPicPr", "p:nvPr")
        if nv_pr is not None and any(_local(c) in ("videoFile", "audioFile") for c in nv_pr):
            self._skip("media", ctx.number)
        blip = path(pic, "p:blipFill", "a:blip")
        sp_pr = child(pic, "p:spPr")
        img = self._image(
            blip, part, ctx, Box(0, 0, box.width, box.height), path(pic, "p:blipFill", "a:srcRect")
        )
        css = [box.css(), "overflow:hidden"]
        color, width, dashed = self._shape_line(sp_pr, child(pic, "p:style"), ctx)
        if color is not None and child(sp_pr, "a:ln") is not None:
            css.append(
                f"outline:{_n(max(width, 0.75))}px {'dashed' if dashed else 'solid'} {color.css()}"
            )
        geom = path(sp_pr, "a:prstGeom")
        radius = _css_radius(geom.get("prst", "rect") if geom is not None else "rect", box)
        if radius:
            css.append(f"border-radius:{radius}")
        return f'<div style="{";".join(css)}">{img}</div>'

    def _image(self, blip, part, ctx: SlideCtx, box: Box, src_rect) -> str:
        """画像の目印（`data-shiki-import`）。表示できないものは置き換えの枠を返す。"""
        if blip is None:
            return self._placeholder(box, "other", ctx)
        rid = blip.get(R + "embed")
        if not rid:
            kind = "image_linked" if blip.get(R + "link") else "other"
            return self._placeholder(box, kind, ctx)
        try:
            image_part = part.related_part(rid)
        except (KeyError, AttributeError):
            return self._placeholder(box, "other", ctx)
        content_type = (getattr(image_part, "content_type", "") or "").lower()
        if content_type not in _IMAGE_EXT:
            return self._placeholder(box, "image_format", ctx)
        blob = image_part.blob
        digest = hashlib.sha256(blob).hexdigest()
        key = self._image_keys.get(digest)
        if key is None:
            if len(self.out.images) >= self.limits.max_images or (
                len(blob) > self.limits.max_image_bytes
            ):
                return self._placeholder(box, "image_limit", ctx)
            viewable = viewable_image(blob, self.limits.max_image_pixels)
            if isinstance(viewable, str):
                return self._placeholder(box, viewable, ctx)
            blob, content_type, ext = viewable
            if (
                len(blob) > self.limits.max_image_bytes
                or self._image_bytes + len(blob) > self.limits.max_total_image_bytes
            ):
                return self._placeholder(box, "image_limit", ctx)
            key = f"img-{len(self.out.images) + 1}"
            self._image_keys[digest] = key
            self._image_bytes += len(blob)
            self.out.images.append(
                {
                    "key": key,
                    "content_type": content_type,
                    "ext": ext,
                    "data_base64": base64.b64encode(blob).decode("ascii"),
                }
            )
        crop = {k: (int_attr(src_rect, k, 0) or 0) / 100000 for k in ("l", "t", "r", "b")}
        vis_w = max(1 - crop["l"] - crop["r"], 0.01)
        vis_h = max(1 - crop["t"] - crop["b"], 0.01)
        css = (
            f"position:absolute;left:{_n(box.left - crop['l'] / vis_w * box.width)}px;"
            f"top:{_n(box.top - crop['t'] / vis_h * box.height)}px;"
            f"width:{_n(box.width / vis_w)}px;height:{_n(box.height / vis_h)}px;"
            "max-width:none;object-fit:fill;border-radius:0;display:block"
        )
        return f'<img data-shiki-import="{key}" alt="" style="{css}">'

    def _placeholder(self, box: Box, kind: str, ctx: SlideCtx) -> str:
        self._skip(kind, ctx.number)
        label = _PLACEHOLDER_LABEL.get(kind, _PLACEHOLDER_LABEL["other"])
        return (
            f'<div style="{box.css()};display:flex;align-items:center;justify-content:center;'
            "border:2px dashed #94a3b8;background:#f1f5f9;color:#64748b;font-size:16px;"
            f'line-height:1.4;text-align:center;overflow:hidden">{_esc(label)}（取り込めませんでした）</div>'
        )

    # ── 表・グラフなど（graphicFrame） ────────────────────────────────────────

    def _frame(self, frame, xf: Xf, ctx: SlideCtx, part) -> str:
        xfrm = child(frame, "p:xfrm")
        if xfrm is None or child(xfrm, "a:off") is None:
            for inherited in self._inherited(frame, ctx):
                x = child(inherited, "p:xfrm") if inherited is not None else None
                if x is not None:
                    xfrm = x
                    break
        if xfrm is None:
            return ""
        box = _box(xfrm, xf)
        data = path(frame, "a:graphic", "a:graphicData")
        uri = data.get("uri", "") if data is not None else ""
        if uri.endswith("/table"):
            tbl = child(data, "a:tbl")
            return self._table(tbl, box, ctx, part) if tbl is not None else ""
        if uri.endswith("/chart"):
            return self._placeholder(box, "chart", ctx)
        if uri.endswith("/diagram"):
            return self._placeholder(box, "smartart", ctx)
        if uri.endswith("/ole"):
            pic = next(data.iter(P + "pic"), None) if data is not None else None
            if pic is not None:
                blip = path(pic, "p:blipFill", "a:blip")
                self._skip("ole", ctx.number)
                img = self._image(blip, part, ctx, Box(0, 0, box.width, box.height), None)
                return f'<div style="{box.css()};overflow:hidden">{img}</div>'
            return self._placeholder(box, "ole", ctx)
        return self._placeholder(box, "other", ctx)

    def _table(self, tbl, box: Box, ctx: SlideCtx, part) -> str:
        from .pptx_import_table import render_table

        return render_table(self, tbl, box, ctx, part)


# ── 補助 ─────────────────────────────────────────────────────────────────

_CSS_SHAPES = {
    "rect",
    "roundRect",
    "ellipse",
    "flowChartProcess",
    "flowChartAlternateProcess",
    "snip1Rect",
    "round2SameRect",
}


def _sp_tree(el) -> etree._Element | None:
    return path(el, "p:cSld", "p:spTree")


def _ph(el) -> etree._Element | None:
    for nv in el:
        if _local(nv).startswith("nv"):
            ph = path(nv, "p:nvPr", "p:ph")
            if ph is not None:
                return ph
    return None


def _master_type(el) -> str:
    ph = _ph(el) if el is not None else None
    ph_type = ph.get("type", "obj") if ph is not None else "obj"
    if ph_type in ("title", "ctrTitle"):
        return "title"
    if ph_type in ("dt", "ftr", "sldNum"):
        return ph_type
    return "body"


def _box(xfrm, xf: Xf) -> Box:
    off = child(xfrm, "a:off")
    ext = child(xfrm, "a:ext")
    x = int_attr(off, "x", 0) or 0
    y = int_attr(off, "y", 0) or 0
    cx = int_attr(ext, "cx", 0) or 0
    cy = int_attr(ext, "cy", 0) or 0
    left, top = xf.x(x), xf.y(y)
    return Box(
        left,
        top,
        max(xf.x(x + cx) - left, 0),
        max(xf.y(y + cy) - top, 0),
        rot=(int_attr(xfrm, "rot", 0) or 0) / 60000,
        flip_h=xfrm.get("flipH") in ("1", "true"),
        flip_v=xfrm.get("flipV") in ("1", "true"),
    )


def _group_xf(grp, xf: Xf) -> Xf:
    xfrm = path(grp, "p:grpSpPr", "a:xfrm")
    if xfrm is None:
        return xf
    off, ext = child(xfrm, "a:off"), child(xfrm, "a:ext")
    ch_off, ch_ext = child(xfrm, "a:chOff"), child(xfrm, "a:chExt")
    if off is None or ext is None or ch_off is None or ch_ext is None:
        return xf
    rx = (
        (int_attr(ext, "cx", 0) or 0) / (int_attr(ch_ext, "cx", 0) or 1)
        if int_attr(ch_ext, "cx", 0)
        else 1.0
    )
    ry = (
        (int_attr(ext, "cy", 0) or 0) / (int_attr(ch_ext, "cy", 0) or 1)
        if int_attr(ch_ext, "cy", 0)
        else 1.0
    )
    ox = (int_attr(off, "x", 0) or 0) - (int_attr(ch_off, "x", 0) or 0) * rx
    oy = (int_attr(off, "y", 0) or 0) - (int_attr(ch_off, "y", 0) or 0) * ry
    return Xf(xf.sx * rx, xf.ox + xf.sx * ox, xf.sy * ry, xf.oy + xf.sy * oy)


def _rotate(x: float, y: float, cx: float, cy: float, deg: float) -> tuple[float, float]:
    rad = math.radians(deg)
    dx, dy = x - cx, y - cy
    return cx + dx * math.cos(rad) - dy * math.sin(rad), cy + dx * math.sin(rad) + dy * math.cos(
        rad
    )


def _css_radius(prst: str, box: Box) -> str | None:
    if prst == "ellipse":
        return "50%"
    if prst in ("roundRect", "flowChartAlternateProcess", "round2SameRect"):
        return f"{_n(min(box.width, box.height) * 0.16667)}px"
    return None


def _hyperlink(rpr, part) -> str | None:
    click = child(rpr, "a:hlinkClick")
    rid = click.get(R + "id") if click is not None else None
    if not rid:
        return None
    try:
        rel = part.rels[rid]
    except (KeyError, AttributeError):
        return None
    if not getattr(rel, "is_external", False):
        return None
    target = str(rel.target_ref).strip()
    lower = target.lower()
    if lower.startswith(("https://", "http://", "mailto:")) and len(target) <= 2000:
        return target
    return None


__all__ = ["DeckConverter", "Limits", "NS", "SLIDE_W", "SLIDE_H"]
