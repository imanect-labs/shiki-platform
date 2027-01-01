"""見本の枠に中身を入れる。入らないものは作らず、悪い所を全部まとめて返す。"""

import copy
import io
import re
import unicodedata
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Any

from PIL import Image, ImageOps
from pptx.oxml import parse_xml
from pptx.oxml.ns import nsdecls, qn

from . import measure
from .clean import drop_animation_of, keep_only
from .images import clean_images, keep_png_colour
from .inherit import EMU_PER_PT, TextContext, text_box
from .marks import Marks, left_in
from .measure import Box
from .model import (
    Page,
    Slot,
    longest,
    measured,
    open_template,
    read_page,
    replace_values,
    runs_of,
    sample_format,
    sample_of,
    sample_paragraph,
    text_contexts,
    value_names,
)

_MAX_ALT = 200
_MAX_PIXELS = 50_000_000
# 1 つの枠に入りうる字数の上限（これより先は、測らずに入らないとする）。
_MAX_FIT = 4000
_SIZE_SLACK = 1024


@dataclass
class Picture:
    slot: str
    data: bytes
    alt: str = ""


@dataclass
class Table:
    slot: str
    columns: list[str]
    rows: list[list[str]]


@dataclass
class Content:
    """枠に入れる中身。`clean()` を通した後の形が、そのままファイルに入る。"""

    texts: list[tuple[str, str]] = field(default_factory=list)
    tables: list[Table] = field(default_factory=list)
    values: list[tuple[str, str]] = field(default_factory=list)
    pictures: list[Picture] = field(default_factory=list)

    def cleaned(self) -> "Content":
        return Content(
            [(slot, clean_text(text)) for slot, text in self.texts],
            [
                Table(t.slot, t.columns, [[clean_text(c) for c in row] for row in t.rows])
                for t in self.tables
            ],
            [(name, " ".join(clean_text(value).split("\n"))) for name, value in self.values],
            [
                Picture(p.slot, p.data, _shorten(" ".join(clean_text(p.alt).split()), _MAX_ALT))
                for p in self.pictures
            ],
        )


@dataclass
class Filled:
    problems: list[dict[str, Any]]
    notes: list[str]
    content: Content
    data: bytes | None = None
    # 値の名前と、入れた後の文（入る箇所ごと）。
    shown: dict[str, list[str]] = field(default_factory=dict)
    # できたファイルの大きさ（`output` でなくても測る。問題があれば 0）。
    size: int = 0


def clean_text(text: str) -> str:
    """XML に入れられない字と、見えない制御の字を除く（改行は残す）。"""
    text = re.sub(r"\r\n?|[\v\f\u0085\u2028\u2029]", "\n", text).replace("\t", " ")

    def usable(ch: str) -> bool:
        if ch == "\n" or ch in "\u200c\u200d":
            return True
        return unicodedata.category(ch) not in ("Cc", "Cf", "Cs", "Co", "Cn")

    return "\n".join(line.rstrip() for line in "".join(filter(usable, text)).strip().split("\n"))


def _shorten(text: str, limit: int) -> str:
    return text if len(text) <= limit else text[: limit - 1] + "…"


def fill(data: bytes, number: int, content: Content, output: bool, max_bytes: int) -> Filled:
    """`number` ページの枠に入れる。問題が無く `output` なら、できたファイルも返す。

    `output` でなくても、作るときと同じ手順で組み立て、大きさまで確かめる（承認の後に断らない）。
    """
    prs = open_template(data)
    content = content.cleaned()
    marks = Marks()
    page = read_page(prs, number, marks)
    if page is None:
        total = len(prs.slides)
        return Filled(
            [
                _problem(
                    "", "no_page", f"見本に {number} ページ目はありません（全 {total} ページ）。"
                )
            ],
            [],
            content,
        )
    broken = [_problem(p.shape, "template_error", p.message) for p in page.problems if p.blocking]
    if broken:
        return Filled(broken, [], content)
    job = _Filler(page, content)
    job.run()
    if job.problems:
        return Filled(job.problems, job.notes, content, None, job.shown)
    drop_animation_of(page.slide, job.touched)
    keep_only(prs, page.slide, marks)
    if left_in(prs.part.package):
        # 読むときの検査で見ない所（表のスタイルの名前など）にも残さない。
        message = (
            "表のスタイルの名前など、値を入れられない所に {{ }} が残っています。"
            "見本から消すか、ページの上のテキスト ボックスに書いてください。"
        )
        problem = _problem("", "template_error", message)
        return Filled([problem], job.notes, content, None, job.shown)
    left = clean_images(prs)
    if left:
        job.notes.append(
            f"見本の画像（{'・'.join(left)}）に付いた作った人などの情報は、消せていません。"
            "気になるときは、見本の画像を png か jpeg に替えてください。"
        )
    out = io.BytesIO()
    prs.save(out)
    made = out.getvalue()
    # 作った時刻の字が変わるだけでも、圧縮した後の大きさは少しずれる。検査では余裕を見ておく。
    size = len(made) + (0 if output else _SIZE_SLACK)
    if size > max_bytes:
        message = (
            f"できるファイルが大きすぎます（最大 {max_bytes // (1024 * 1024)} MB）。"
            "渡す絵を減らすか、小さい画像に替えてください。"
        )
        return Filled([_problem("", "too_large", message)], job.notes, content, None, job.shown)
    return Filled([], job.notes, content, made if output else None, job.shown, size)


def _problem(slot: str, code: str, message: str, **numbers: Any) -> dict[str, Any]:
    return {"slot": slot, "code": code, "message": message, **numbers}


class _Filler:
    def __init__(self, page: Page, content: Content) -> None:
        self.page = page
        self.part = page.slide.part
        self.content = content
        self.problems: list[dict[str, Any]] = []
        self.notes: list[str] = []
        self.touched: set[int] = set()
        self.replaced: set[str] = set()
        self.shown: dict[str, list[str]] = {}

    def bad(self, slot: str, code: str, message: str, **numbers: Any) -> None:
        self.problems.append(_problem(slot, code, message, **numbers))

    def run(self) -> None:
        c = self.content
        texts = self._match("text", [(slot, text) for slot, text in c.texts])
        tables = self._match("table", [(t.slot, t) for t in c.tables])
        pictures = self._match("picture", [(p.slot, p) for p in c.pictures])
        for slot, text in texts:
            self._fill_text(slot, text)
        self._fill_values()
        for slot, table in tables:
            self._fill_table(slot, table)
        for slot, picture in pictures:
            self._fill_picture(slot, picture)
        given = {slot.name for slot, _ in pictures}
        for slot in self.page.slots:
            for placed in slot.placed:
                self._clear_description(slot, placed.shape)
            if slot.kind == "picture" and slot.name not in given:
                self.notes.append(f"絵の枠「{slot.name}」は、見本の絵のままです。")

    def _match(self, kind: str, given: list[tuple[str, Any]]) -> list[tuple[Slot, Any]]:
        """渡された中身を枠に結び付ける。無い枠・二重・足りない枠を集める。"""
        names = [s.name for s in self.page.slots if s.kind == kind]
        label = {"text": "文", "table": "表", "picture": "絵"}[kind]
        listing = "、".join(names) or "なし"
        out, seen = [], set()
        for name, item in given:
            slot = self.page.slot(kind, name)
            if slot is None:
                self.bad(
                    name,
                    "unknown_slot",
                    f"{label}の枠「{name}」はありません（ある枠: {listing}）。",
                )
            elif name in seen:
                self.bad(name, "duplicate_slot", f"{label}の枠「{name}」が 2 回渡されています。")
            else:
                seen.add(name)
                out.append((slot, item))
        if kind != "picture":
            for name in names:
                if name not in seen:
                    self.bad(name, "missing_slot", f"{label}の枠「{name}」の中身がありません。")
        return out

    # --- 文 ---

    def _fill_text(self, slot: Slot, text: str) -> None:
        if not text:
            self.bad(slot.name, "empty", f"文の枠「{slot.name}」が空です。")
            return
        if "{{" in text:
            self.bad(
                slot.name,
                "value_in_text",
                f"文の枠「{slot.name}」に {{{{ }}}} は書けません。文だけを書いてください。",
            )
            return
        limit = len(text)
        for placed in slot.placed:
            ctx = TextContext(placed.shape._element, self.part, placed.shape)  # noqa: SLF001
            box, sample = text_box(ctx, placed), measured(ctx)
            make = _paragraph_maker(ctx, sample_paragraph(ctx))

            def ok(n: int, make=make, box=box, sample=sample) -> bool:
                return measure.fits_with_sample(make(text[:n]), box, sample)

            if len(text) > _MAX_FIT or not ok(len(text)):
                limit = min(limit, longest(min(len(text) - 1, _MAX_FIT), ok))
        if limit < len(text):
            self.bad(
                slot.name,
                "overflow",
                f"文の枠「{slot.name}」に入りません。今 {len(text)} 字で、"
                f"入るのは {limit} 字までです。"
                f"{len(text) - limit} 字以上減らしてください。",
                now_chars=len(text),
                max_chars=limit,
            )
            return
        for placed in slot.placed:
            _write_text(placed.shape._element.find(qn("p:txBody")), text)  # noqa: SLF001
            self.touched.add(placed.shape.shape_id)

    # --- 値 ---

    def _fill_values(self) -> None:
        values: dict[str, str] = {}
        for name, value in self.content.values:
            if name in values:
                self.bad(
                    name,
                    "duplicate_value",
                    f"値「{name}」が 2 回渡されています。1 つにしてください。",
                )
            elif "{{" in value:
                self.bad(name, "bad_value", f"値「{name}」に {{{{ が入っています。")
            values[name] = value
        for name in self.page.values:
            if not values.get(name):
                self.bad(name, "missing_value", f"見本の {{{{{name}}}}} に入れる値がありません。")
                values.setdefault(name, "")
        unused = [name for name in values if name not in self.page.values]
        if unused:
            self.notes.append(f"見本に無いので使わなかった値: {'、'.join(unused)}")
            # 紙に入らない値は、確定した中身に含めない（承認の画面で「入る値」に見えるため）。
            self.content.values = [(n, v) for n, v in self.content.values if n not in unused]
        # `表:` は見出しの行だけを見る（中身の行は、行ごと入れ替わる）。
        targets = [(placed, None) for placed in self.page.others]
        for slot in self.page.slots:
            if slot.kind == "table":
                shape = slot.placed[0].shape
                targets.append((slot.placed[0], shape._element.find(f".//{qn('a:tr')}")))  # noqa: SLF001
        for placed, header in targets:
            boxes = _boxes(placed, self.part)
            if header is not None:
                boxes = [b for b in boxes if b[0].body.getparent() is header]
            for ctx, box in boxes:
                used = [n for p in ctx.body.iter(qn("a:p")) for n in value_names(p)]
                if used:
                    self._fill_value_text(placed.shape, ctx, box, used, values)

    def _fill_value_text(
        self, shape: Any, ctx: TextContext, box: Box, used: list[str], values: dict[str, str]
    ) -> None:
        sample = measured(ctx)
        original = [copy.deepcopy(p) for p in ctx.body.iter(qn("a:p"))]
        biggest = max(used, key=lambda n: len(values[n]))

        def ok(n: int) -> bool:
            trial = {**values, biggest: values[biggest][:n]}
            paragraphs = []
            for p in original:
                q = copy.deepcopy(p)
                replace_values(q, trial)
                paragraphs += ctx.paragraphs(q, runs_of(q))
            return measure.fits_with_sample(paragraphs, box, sample)

        now = len(values[biggest])
        if not ok(now):
            limit = longest(max(now - 1, 0), ok)
            self.bad(
                biggest,
                "value_overflow",
                f"値「{biggest}」が図形「{shape.name}」に入りません。今 {now} 字で、"
                f"入るのは {limit} 字までです。",
                now_chars=now,
                max_chars=limit,
            )
            return
        for p in ctx.body.iter(qn("a:p")):
            names = value_names(p)
            replace_values(p, values)
            for name in names:
                sentence = "".join(text for text, _ in runs_of(p)).strip()
                uses = self.shown.setdefault(name, [])
                if sentence not in uses:
                    uses.append(sentence)
        self.touched.add(shape.shape_id)

    # --- 表 ---

    def _fill_table(self, slot: Slot, table: Table) -> None:
        shape = slot.placed[0].shape
        tbl = shape._element.find(f".//{qn('a:tbl')}")  # noqa: SLF001
        rows = tbl.findall(qn("a:tr"))
        widths = [int(c.get("w")) for c in tbl.iter(qn("a:gridCol"))]
        name = slot.name
        if len(table.columns) != len(widths):
            self.bad(
                name,
                "column_count",
                f"表「{name}」は {len(widths)} 列ですが、"
                f"SQL の結果は {len(table.columns)} 列です。",
                now_columns=len(table.columns),
                max_columns=len(widths),
            )
            return
        # 列の名前は、SQL の式ではなく見本の見出しで見せる（空欄は空欄のまま。紙と同じにする）。
        given = table.columns
        table.columns = [_cell_text(tc) for tc in rows[0].findall(qn("a:tc"))]
        if not table.rows:
            self.bad(name, "no_rows", f"表「{name}」に入れる SQL の結果が 0 行です。")
            return
        if any("{{" in cell for row in table.rows for cell in row):
            self.bad(name, "bad_value", f"表「{name}」の値に {{{{ が入っています。")
            return
        header, sample = int(rows[0].get("h")), rows[1]
        sample_height = int(sample.get("h"))
        room = max(sum(int(r.get("h")) for r in rows), shape.height or 0) - header
        cells = [_Cell(TextContext(tc, self.part), w, sample_height) for tc, w in zip(
            sample.findall(qn("a:tc")), widths, strict=True)]  # fmt: skip
        narrow = [
            table.columns[i] or given[i]
            for i, cell in enumerate(cells)
            if any(cell.too_wide(row[i]) for row in table.rows)
        ]
        if narrow:
            self.bad(
                name,
                "narrow_column",
                f"表「{name}」の列「{'」「'.join(narrow)}」は、幅が 1 文字分より狭く、字が"
                "横にはみ出します。見本の列を広げるか、字を小さくしてもらってください。",
            )
            return
        needed = [
            max(cell.height(text) for cell, text in zip(cells, row, strict=True))
            for row in table.rows
        ]
        if sum(needed) > room + EMU_PER_PT:
            fitting, used = 0, 0
            while fitting < len(needed) and used + needed[fitting] <= room + EMU_PER_PT:
                used += needed[fitting]
                fitting += 1
            row, column = max(
                ((r, c) for r in range(len(needed)) for c in range(len(widths))),
                key=lambda rc: cells[rc[1]].height(table.rows[rc[0]][rc[1]]),
            )
            tallest = cells[column].lines(table.rows[row][column])
            heading = table.columns[column] or given[column]
            hint = (
                f"{row + 1} 行目の「{heading}」は {tallest} 行に折り返しています。"
                if tallest > 1
                else ""
            )
            self.bad(
                name,
                "table_overflow",
                f"表「{name}」に入りません。今 {len(needed)} 行で、"
                f"入るのは {fitting} 行までです。{hint}"
                "SQL で行を絞るか、値を短くしてください。",
                now_rows=len(needed),
                max_rows=fitting,
            )
            return
        heights = _share(needed, sample_height, room)
        for old in rows[1:]:
            tbl.remove(old)
        anchor = rows[0]
        for row, height in zip(table.rows, heights, strict=True):
            tr = copy.deepcopy(sample)
            for ext in tr.findall(qn("a:extLst")):
                tr.remove(ext)
            tr.set("h", str(height))
            for tc, text in zip(tr.findall(qn("a:tc")), row, strict=True):
                _write_text(tc.find(qn("a:txBody")), text, fixed=False)
            anchor.addnext(tr)
            anchor = tr
        self.touched.add(shape.shape_id)

    # --- 絵 ---

    def _fill_picture(self, slot: Slot, picture: Picture) -> None:
        shape = slot.placed[0].shape
        found = _read_picture(picture.data)
        if isinstance(found, str):
            self.notes.append(
                f"絵の枠「{slot.name}」は、渡された画像が{found}ので、見本の絵のままです。"
            )
            return
        blob, (width, height) = found
        _, rid = self.part.get_or_add_image_part(io.BytesIO(blob))
        element = shape._element  # noqa: SLF001
        fill = element.find(qn("p:blipFill"))
        blip = fill.find(qn("a:blip"))
        for ext in blip.findall(qn("a:extLst")):  # SVG など、元の絵の別の形
            blip.remove(ext)
        blip.attrib.pop(qn("r:link"), None)
        blip.set(qn("r:embed"), rid)
        for crop in fill.findall(qn("a:srcRect")):
            fill.remove(crop)
        # 縦横比を変えずに、枠の中央へ収める。
        placed = slot.placed[0]
        left, top, w, h = shape.left, shape.top, shape.width, shape.height
        scale = min(w * placed.sx / width, h * placed.sy / height)
        new_w, new_h = round(width * scale / placed.sx), round(height * scale / placed.sy)
        shape.left, shape.top = left + (w - new_w) // 2, top + (h - new_h) // 2
        shape.width, shape.height = new_w, new_h
        element.find(f".//{qn('p:cNvPr')}").set("descr", picture.alt)
        self.replaced.add(slot.name)

    def _clear_description(self, slot: Slot, shape: Any) -> None:
        """枠の説明は AI への使い方なので、できたファイルには残さない。"""
        props = shape._element.find(f".//{qn('p:cNvPr')}")  # noqa: SLF001
        if slot.kind != "picture" or slot.name not in self.replaced:
            props.attrib.pop("descr", None)


def _paragraph_maker(ctx: TextContext, p: Any) -> Callable[[str], list[measure.Paragraph]]:
    make = ctx.line_maker(p, sample_format(p))
    return lambda text: [make(line) for line in text.split("\n")]


def _write_text(body: Any, text: str, fixed: bool = True) -> None:
    """見本の字の書式を写して、文を入れる。`fixed` なら枠の大きさを変えない設定にする。"""
    paragraphs = body.findall(qn("a:p"))
    sample = sample_of(paragraphs)
    ppr, fmt = sample.find(qn("a:pPr")), sample_format(sample)
    for p in paragraphs:
        body.remove(p)
    for line in text.split("\n"):
        p = parse_xml(f"<a:p {nsdecls('a')}/>")
        if ppr is not None:
            p.append(copy.deepcopy(ppr))
        style = None
        if fmt is not None:
            style = copy.deepcopy(fmt)
            for link in ("a:hlinkClick", "a:hlinkMouseOver"):
                for el in style.findall(qn(link)):
                    style.remove(el)
        if line:
            run = parse_xml(f"<a:r {nsdecls('a')}><a:t/></a:r>")
            run.find(qn("a:t")).text = line
            if style is not None:
                style.tag = qn("a:rPr")
                run.insert(0, style)
            p.append(run)
        elif style is not None:
            style.tag = qn("a:endParaRPr")
            p.append(style)
        body.append(p)
    pr = body.find(qn("a:bodyPr"))
    if fixed and pr is not None:
        for tag in ("a:normAutofit", "a:spAutoFit", "a:noAutofit"):
            for el in pr.findall(qn(tag)):
                pr.remove(el)
        at = 1 if len(pr) and pr[0].tag == qn("a:prstTxWarp") else 0
        pr.insert(at, parse_xml(f"<a:noAutofit {nsdecls('a')}/>"))


class _Cell:
    """`表:` の中身の行の、1 つの列。"""

    def __init__(self, ctx: TextContext, width: int, height: int) -> None:
        self.ctx = ctx
        self.make = _paragraph_maker(ctx, sample_paragraph(ctx))
        self.sample_height = height
        self.margin = _cell_margin(ctx)
        self.box = _cell_box(ctx, width, height)

    def lines(self, text: str) -> int:
        paragraphs = self.make(text)
        return measure.layout(paragraphs, self.box, measure.LINE_HIGH, measure.FILL_WIDTH_RATIO)[0]

    def too_wide(self, text: str) -> bool:
        return measure.too_wide(self.make(text), self.box)

    def height(self, text: str) -> int:
        """この値を入れた行に要る高さ（EMU）。"""
        paragraphs = self.make(text)
        ratio = measure.FILL_WIDTH_RATIO
        count, low = measure.layout(paragraphs, self.box, measure.LINE_LOW, ratio)
        high = measure.layout(paragraphs, self.box, measure.LINE_HIGH, ratio)[1]
        if all(p.exact_line is None for p in paragraphs):
            # 表の行は、書体に合わせて勝手に伸びる。1 行目から高めで見る。
            high += (
                paragraphs[0].base_size
                * paragraphs[0].line_ratio
                * (measure.LINE_HIGH - measure.LINE_LOW)
            )
        low_emu = round(low * EMU_PER_PT) + self.margin
        high_emu = round(high * EMU_PER_PT) + self.margin
        if count == 1:  # 見本の行に 1 行は入っているので、その高さまでは要らない。
            return min(high_emu, max(low_emu, self.sample_height))
        return high_emu


def _cell_margin(ctx: TextContext) -> int:
    pr = ctx.body.find(qn("a:tcPr"))
    get = (lambda k, d: int(pr.get(k, d))) if pr is not None else (lambda k, d: d)
    return get("marT", 45720) + get("marB", 45720)


def _cell_box(ctx: TextContext, width: int, height: int) -> Box:
    pr = ctx.body.find(qn("a:tcPr"))
    get = (lambda k, d: int(pr.get(k, d))) if pr is not None else (lambda k, d: d)
    inner = width - get("marL", 91440) - get("marR", 91440)
    return Box(max(inner / EMU_PER_PT, 1.0), max((height - _cell_margin(ctx)) / EMU_PER_PT, 0.0))


def _boxes(placed: Any, part: Any) -> list[tuple[TextContext, Box]]:
    """図形の中の文の枠と、その大きさ。"""
    contexts = text_contexts(placed, part)
    if not getattr(placed.shape, "has_table", False) or not placed.shape.has_table:
        return [(ctx, text_box(ctx, placed)) for ctx in contexts]
    tbl = placed.shape._element.find(f".//{qn('a:tbl')}")  # noqa: SLF001
    widths = [int(c.get("w")) for c in tbl.iter(qn("a:gridCol"))]
    out = []
    for ctx in contexts:
        tr = ctx.body.getparent()
        rows, cells = tbl.findall(qn("a:tr")), tr.findall(qn("a:tc"))
        r, c = rows.index(tr), cells.index(ctx.body)
        width = sum(widths[c : c + int(ctx.body.get("gridSpan", "1"))])
        height = sum(int(x.get("h")) for x in rows[r : r + int(ctx.body.get("rowSpan", "1"))])
        out.append((ctx, _cell_box(ctx, width, height)))
    return out


def _share(needed: list[int], preferred: int, room: int) -> list[int]:
    """行の高さを決める。見本の行の高さを使い、入りきらないときは全体が枠に収まるまで詰める。"""
    if sum(max(n, preferred) for n in needed) <= room:
        return [max(n, preferred) for n in needed]
    base = longest(preferred, lambda b: sum(max(n, b) for n in needed) <= room)
    return [max(n, base) for n in needed]


def _cell_text(tc: Any) -> str:
    return "".join(t for p in tc.iter(qn("a:p")) for t, _ in runs_of(p)).replace("\n", " ")


def _read_picture(data: bytes) -> tuple[bytes, tuple[int, int]] | str:
    """画像を確かめる。使えないときは理由（「〜ので」に続く形）を返す。"""
    if not data:  # 大きさの上限を超えた画像は、呼び出し側が空にして渡す。
        return "大きすぎる"
    try:
        with Image.open(io.BytesIO(data), formats=["PNG", "JPEG"]) as image:
            if image.width * image.height > _MAX_PIXELS:
                return "大きすぎる"
            image.load()
            # スマホの写真には、複数の絵をまとめた JPEG（MPO）がある。1 枚目だけにする。
            plain = image.format in ("PNG", "JPEG")
            if plain and image.getexif().get(0x0112, 1) == 1:
                return data, image.size
            # 撮った向きの印は読まないソフトがあるので、画素の並びを直しておく。
            kind = image.format if plain else "JPEG"
            upright = ImageOps.exif_transpose(image)
            out = io.BytesIO()
            # 色の情報を引き継ぐ（落とすと、広い色域の写真の色が変わる）。
            icc = image.info.get("icc_profile")
            upright.save(out, kind, icc_profile=icc, **({"quality": 92} if kind == "JPEG" else {}))
            made = out.getvalue()
            return keep_png_colour(data, made) if kind == "PNG" else made, upright.size
    except Exception:  # 壊れた画像の失敗の仕方は形式ごとに違う。どれも「読めない」で足りる。
        return "png か jpeg として読めない"


def table_info(slot: Slot, part: Any) -> tuple[list[str], int]:
    """`表:` の見出しと、1 行ずつの値を入れるときの行数の上限。"""
    shape = slot.placed[0].shape
    tbl = shape._element.find(f".//{qn('a:tbl')}")  # noqa: SLF001
    rows = tbl.findall(qn("a:tr"))
    headers = [_cell_text(tc) for tc in rows[0].findall(qn("a:tc"))]
    widths = [int(c.get("w")) for c in tbl.iter(qn("a:gridCol"))]
    height = int(rows[1].get("h"))
    cells = zip(rows[1].findall(qn("a:tc")), widths, strict=True)
    row = max(_Cell(TextContext(tc, part), w, height).height("あ") for tc, w in cells)
    room = max(sum(int(r.get("h")) for r in rows), shape.height or 0) - int(rows[0].get("h"))
    return headers, max((room + EMU_PER_PT) // row, 0)
