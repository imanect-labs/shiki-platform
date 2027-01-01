"""見本を読む。枠・値の名前・使い方と、見本の誤り（人が PowerPoint で直せる言葉）を集める。"""

import copy
import io
import re
from dataclasses import dataclass, field
from typing import Any

from lxml import etree
from pptx import Presentation
from pptx.oxml.ns import qn

from . import measure
from .inherit import EMU_PER_PT, Placed, TextContext, text_area, text_box, walk
from .marks import Marks
from .package import TemplateError, check_package

VALUE = re.compile(r"\{\{\s*([^{}\n]+?)\s*\}\}")
_KINDS = {"文": "text", "表": "table", "絵": "picture"}
_IGNORED_RUN_ATTRS = {
    "lang", "altLang", "dirty", "err", "smtClean", "smtId", "noProof", "kumimoji", "bmk",
}  # fmt: skip
_MAX_CHARS = 3000
_MAX_SLOTS = 100
_MAX_CONTEXT = 100
_MAX_NOTE = 4000
_MAX_DESCRIPTION = 500


@dataclass
class Problem:
    """見本の誤り。`blocking` のあるページは、直すまで作れない。"""

    page: int
    shape: str
    code: str
    message: str
    blocking: bool = True
    # いくつものページで使うレイアウトやマスターの誤りなら、その部品の名前。
    shared: str = ""


@dataclass
class Slot:
    """枠。`placed` が 2 つ以上あるのは、縁取りのために同じ文を重ねたもの。"""

    kind: str
    name: str
    description: str
    placed: list[Placed]


@dataclass
class Page:
    number: int
    slide: Any
    usage: str
    slots: list[Slot] = field(default_factory=list)
    others: list[Placed] = field(default_factory=list)
    # 値の名前と、それが入る文（「全{{件数}}件」など。単位を二重に付けないために使う側へ見せる）。
    values: dict[str, list[str]] = field(default_factory=dict)
    problems: list[Problem] = field(default_factory=list)

    def slot(self, kind: str, name: str) -> Slot | None:
        return next((s for s in self.slots if (s.kind, s.name) == (kind, name)), None)


def open_template(data: bytes) -> Any:
    """検査してから開く。"""
    check_package(data)
    try:
        prs = Presentation(io.BytesIO(data))
        if not len(prs.slides) or not prs.slide_width or not prs.slide_height:
            raise TemplateError("no_pages", "ページがありません。1 ページ以上作ってください。")
        return prs
    except TemplateError:
        raise
    except Exception as exc:  # 壊れた文書は、どこで壊れているかに依らず同じ言葉で返す。
        raise TemplateError(
            "broken", "ファイルが壊れています。PowerPoint で開いて保存し直してください。"
        ) from exc


def text_contexts(placed: Placed, part: Any) -> list[TextContext]:
    """図形の中の文の枠（表ならセルごと）。"""
    shape = placed.shape
    if getattr(shape, "has_table", False) and shape.has_table:
        cells = shape._element.iter(qn("a:tc"))  # noqa: SLF001
        return [TextContext(tc, part) for tc in cells]
    if getattr(shape, "has_text_frame", False) and shape.has_text_frame:
        return [TextContext(shape._element, part, shape)]  # noqa: SLF001
    return []


def runs_of(p: Any) -> list[tuple[str, Any]]:
    """段落の中の（文, 書式）の並び。改行は `\\n`。"""
    out = []
    for child in p:
        if child.tag == qn("a:br"):
            out.append(("\n", child.find(qn("a:rPr"))))
        elif child.tag in (qn("a:r"), qn("a:fld")):
            out.append((child.findtext(qn("a:t")) or "", child.find(qn("a:rPr"))))
    return out


def measured(ctx: TextContext) -> list[measure.Paragraph]:
    """今入っている字を、計算できる形にする。"""
    return [q for p in ctx.body.iter(qn("a:p")) for q in ctx.paragraphs(p, runs_of(p))]


def _format_key(rpr: Any) -> bytes:
    """書式が同じかを比べる鍵（言語や校正の印は見ない）。"""
    if rpr is None:
        return b""
    el = copy.deepcopy(rpr)
    el.tag = "f"
    for name in _IGNORED_RUN_ATTRS:
        el.attrib.pop(name, None)
    for ext in el.findall(qn("a:extLst")):
        el.remove(ext)
    # 何も指定していない書式は、書式の無いものと同じ。
    return etree.tostring(el, method="c14n") if len(el) or el.attrib else b""


def _run_groups(p: Any) -> list[list[Any]]:
    """途切れずに続く run のまとまり。"""
    groups: list[list[Any]] = [[]]
    for child in p:
        if child.tag == qn("a:r"):
            groups[-1].append(child)
        elif groups[-1]:
            groups.append([])
    return [g for g in groups if g]


def value_names(p: Any) -> list[str]:
    """段落の `{{名前}}`（[`replace_values`] が替えられるものだけ）。"""
    return [
        m[1]
        for group in _run_groups(p)
        for m in VALUE.finditer("".join(r.findtext(qn("a:t")) or "" for r in group))
    ]


def replace_values(p: Any, values: dict[str, str]) -> None:
    """段落の `{{名前}}` を値に替える（字の書式は残す。値の無い名前はそのまま）。"""
    for group in _run_groups(p):
        texts = [r.findtext(qn("a:t")) or "" for r in group]
        owner = [i for i, t in enumerate(texts) for _ in t]
        out = [""] * len(group)
        joined, last = "".join(texts), 0

        def keep(start: int, stop: int, joined=joined, owner=owner, out=out) -> None:
            for at in range(start, stop):
                out[owner[at]] += joined[at]

        for m in VALUE.finditer(joined):
            if m[1] not in values:
                continue
            keep(last, m.start())
            out[owner[m.start()]] += values[m[1]]
            last = m.end()
        keep(last, len(joined))
        for run, text in zip(group, out, strict=True):
            run.find(qn("a:t")).text = text


class _Reader:
    def __init__(self, prs: Any, number: int, slide: Any, marks: Marks) -> None:
        self.prs = prs
        self.marks = marks
        notes = ""
        if slide.has_notes_slide and slide.notes_slide.notes_text_frame is not None:
            notes = slide.notes_slide.notes_text_frame.text.strip()
        self.page = Page(number, slide, notes[:_MAX_NOTE])

    def problem(
        self, shape: str, code: str, message: str, blocking: bool = True, shared: str = ""
    ) -> None:
        found = Problem(self.page.number, shape, code, message, blocking, shared)
        if found not in self.page.problems:
            self.page.problems.append(found)

    def read(self) -> Page:
        walked = list(walk(self.page.slide.shapes))
        self._check_wrapped(walked)
        for placed in walked:
            prefix, colon, name = placed.shape.name.replace("：", ":", 1).partition(":")
            kind = _KINDS.get(prefix.strip()) if colon else None
            if kind and len(self.page.slots) >= _MAX_SLOTS:
                raise TemplateError(
                    "too_large", f"1 ページの枠が多すぎます。{_MAX_SLOTS} 個までにしてください。"
                )
            if kind:
                self._add_slot(kind, name.strip(), placed)
            else:
                self.page.others.append(placed)
        for slot in self.page.slots:
            self._check_slot(slot)
        for placed in self.page.others:
            self._read_values(placed, skip_sample_row=False)
        self._check_unreachable()
        return self.page

    def _check_wrapped(self, walked: list[Placed]) -> None:
        """数式などを含み、PowerPoint が特別な形で保存した枠は読めないので知らせる。"""
        seen = {placed.shape._element for placed in walked}  # noqa: SLF001
        for props in self.page.slide._element.iter(qn("p:cNvPr")):  # noqa: SLF001
            name = (props.get("name") or "").replace("：", ":", 1)
            prefix, colon, _ = name.partition(":")
            if colon and prefix.strip() in _KINDS and props.getparent().getparent() not in seen:
                self.problem(
                    name,
                    "unsupported_shape",
                    f"「{name}」は数式などを含むため、枠として使えません。"
                    "新しいテキスト ボックスに作り直してください。",
                )

    def _add_slot(self, kind: str, name: str, placed: Placed) -> None:
        label = placed.shape.name
        if not name:
            self.problem(
                label, "no_name", f"「{label}」の「:」の後ろに、枠の名前を付けてください。"
            )
            return
        same = self.page.slot(kind, name)
        if same is None:
            self.page.slots.append(Slot(kind, name, self._description(placed), [placed]))
            return
        stacked = (
            kind == "text" and placed.group is not None and placed.group is same.placed[0].group
        )
        if not stacked:
            self.problem(
                label,
                "duplicate_name",
                f"「{label}」という名前の図形が 2 つ以上あります。別の名前にしてください"
                "（同じ文を重ねて縁取りにするときは、重ねる図形だけを 1 つのグループにします）。",
            )
            return
        same.placed.append(placed)
        same.description = same.description or self._description(placed)

    @staticmethod
    def _description(placed: Placed) -> str:
        props = placed.shape._element.find(f".//{qn('p:cNvPr')}")  # noqa: SLF001
        return (props.get("descr") or "").strip()[:_MAX_DESCRIPTION]

    def _check_slot(self, slot: Slot) -> None:
        label = slot.placed[0].shape.name
        if not slot.description:
            self.problem(
                label,
                "no_description",
                f"「{label}」に説明がありません。図形の「代替テキスト」に、"
                "何を入れる枠かを書いてください。",
                blocking=False,
            )
        for placed in slot.placed:
            self._check_bounds(placed)
            if slot.kind == "text":
                self._check_text(placed)
            elif slot.kind == "table":
                self._check_table(placed)
            elif placed.shape._element.tag != qn("p:pic"):  # noqa: SLF001
                self.problem(
                    label,
                    "not_a_picture",
                    f"「{label}」が画像ではありません。仮の画像を挿入して、"
                    "その画像にこの名前を付けてください。",
                )

    def _check_bounds(self, placed: Placed) -> None:
        shape = placed.shape
        right = placed.x + (shape.width or 0) * placed.sx
        bottom = placed.y + (shape.height or 0) * placed.sy
        slack = EMU_PER_PT
        inside = (
            placed.x >= -slack
            and placed.y >= -slack
            and right <= self.prs.slide_width + slack
            and bottom <= self.prs.slide_height + slack
        )
        if not inside:
            self.problem(
                shape.name,
                "outside_page",
                f"「{shape.name}」が紙の外にはみ出しています。紙の中に収めてください。",
                blocking=False,
            )

    def _check_text(self, placed: Placed) -> None:
        shape = placed.shape
        if not text_contexts(placed, self.page.slide.part) or shape._element.tag != qn("p:sp"):  # noqa: SLF001
            self.problem(
                shape.name,
                "not_a_text",
                f"「{shape.name}」に文字を入れられません。テキスト ボックスか図形に、"
                "この名前を付けてください。",
            )
            return
        ctx = TextContext(shape._element, self.page.slide.part, shape)  # noqa: SLF001
        self._check_autofit(shape.name, ctx)
        if text_area(shape) is None:
            self.problem(
                shape.name,
                "unknown_area",
                f"「{shape.name}」の形は、字の入る広さを正しく計算できないので、少なめに見ています。"
                "四角形かテキスト ボックスを重ねて使うと、広く使えます。",
                blocking=False,
            )
        body = shape._element  # noqa: SLF001
        keys = {
            _format_key(r.find(qn("a:rPr"))) for r in body.iter(qn("a:r")) if r.findtext(qn("a:t"))
        }
        para_keys = {
            _format_key(p.find(qn("a:pPr")))
            for p in body.iter(qn("a:p"))
            if p.find(qn("a:r")) is not None
        }
        if len(keys) > 1 or len(para_keys) > 1 or body.find(f".//{qn('a:fld')}") is not None:
            self.problem(
                shape.name,
                "mixed_format",
                f"「{shape.name}」の中で、字の書式（大きさ・色・太さ・行間など）が分かれています。"
                "1 つの書式にそろえるか、枠を分けてください。",
            )
        elif not measure.fits(measured(ctx), text_box(ctx, placed), measure.LINE_LOW, 1.0):
            self.problem(
                shape.name,
                "sample_overflow",
                f"「{shape.name}」の見本の字が、枠に入りきっていません。枠を広げるか、"
                "字を小さくしてください。",
                blocking=False,
            )

    def _check_autofit(self, label: str, ctx: TextContext) -> None:
        if ctx.scale != 1.0:
            self.problem(
                label,
                "shrunk",
                f"「{label}」の字が自動で縮んでいます。「自動調整なし」にして、"
                "字の大きさを決めてください。",
            )

    def _check_table(self, placed: Placed) -> None:
        shape = placed.shape
        if not getattr(shape, "has_table", False) or not shape.has_table:
            self.problem(
                shape.name,
                "not_a_table",
                f"「{shape.name}」が表ではありません。表を挿入して、この名前を付けてください。",
            )
            return
        rows = list(shape._element.iter(qn("a:tr")))  # noqa: SLF001
        merged = ("gridSpan", "rowSpan", "hMerge", "vMerge")
        if len(rows) < 2:
            self.problem(
                shape.name,
                "no_sample_row",
                f"「{shape.name}」に行が足りません。1 行目を見出し、"
                "2 行目を中身の見本にしてください。",
            )
        elif any(tc.get(a) for tc in rows[1].iter(qn("a:tc")) for a in merged):
            self.problem(
                shape.name,
                "merged_cells",
                f"「{shape.name}」の 2 行目でセルが結合されています。結合を解いてください。",
            )
        self._read_values(placed, skip_sample_row=True)

    def _read_values(self, placed: Placed, skip_sample_row: bool) -> None:
        """図形の文の `{{名前}}` を集める。`表:` の 2 行目からは、行ごと入れ替わるので見ない。"""
        contexts = text_contexts(placed, self.page.slide.part)
        if skip_sample_row:
            first = placed.shape._element.find(f".//{qn('a:tr')}")  # noqa: SLF001
            contexts = [c for c in contexts if c.body.getparent() is first]
        for ctx in contexts:
            for p in ctx.body.iter(qn("a:p")):
                self._read_paragraph(placed.shape.name, p)
            if any(value_names(p) for p in ctx.body.iter(qn("a:p"))):
                self._check_autofit(placed.shape.name, ctx)

    def _read_paragraph(self, label: str, p: Any) -> None:
        if any("{{" in (f.findtext(qn("a:t")) or "") for f in p.iter(qn("a:fld"))):
            self.problem(
                label,
                "broken_value",
                f"「{label}」の {{{{ }}}} が、日付やページ番号などの自動で変わる字の中にあります。"
                "ふつうの字で書き直してください。",
            )
        for group in _run_groups(p):
            texts = [r.findtext(qn("a:t")) or "" for r in group]
            owner = [i for i, t in enumerate(texts) for _ in t]
            joined = "".join(texts)
            for m in VALUE.finditer(joined):
                keys = {_format_key(group[i].find(qn("a:rPr"))) for i in owner[m.start() : m.end()]}
                if len(keys) > 1:
                    self.problem(
                        label,
                        "split_value",
                        f"「{label}」の {{{{{m[1]}}}}} の途中で、字の書式が変わっています。"
                        "同じ書式にそろえてください。",
                    )
                uses = self.page.values.setdefault(m[1], [])
                sentence = joined.strip()[:_MAX_CONTEXT]
                if sentence not in uses:
                    uses.append(sentence)
            if "{{" in VALUE.sub("", joined):
                self.problem(
                    label,
                    "broken_value",
                    f"「{label}」の {{{{ }}}} が閉じていないか、途中で改行されています。"
                    f"{{{{名前}}}} の形に直してください。",
                )

    def _check_unreachable(self) -> None:
        """値を入れられない所（マスター・レイアウト・SmartArt など）に書いた `{{` を知らせる。"""
        slide = self.page.slide
        reached = {
            p
            for placed in (*self.page.others, *(x for s in self.page.slots for x in s.placed))
            for ctx in text_contexts(placed, slide.part)
            for p in ctx.body.iter(qn("a:p"))
        }
        layout = slide.slide_layout
        parts = (slide.part, layout.part, layout.slide_master.part)
        shared = {part: str(part.partname) for part in parts[1:]}

        def unreachable(part: Any) -> bool:
            return self.marks.related(part) or any(
                "{{" in "".join(t.text or "" for t in p.iter(qn("a:t")))
                for p in part._element.iter(qn("a:p"))  # noqa: SLF001
                if p not in reached
            )

        found = next(filter(unreachable, parts), None)
        if found is not None:
            self.problem(
                "",
                "unreachable_value",
                "スライド マスター、SmartArt、グラフなど、値を入れられない所に {{ }} があります。"
                "ページの上のテキスト ボックスに書いてください。",
                shared=shared.get(found, ""),
            )
        for part in parts:
            for name in self.marks.shapes(part):
                where = f"図形「{name}」の名前か設定" if name else "ページやレイアウトの名前か設定"
                self.problem(
                    name,
                    "unreachable_value",
                    f"{where}に {{{{ }}}} があります。"
                    "{{ }} を消して、値は図形の中の文に書いてください。",
                    shared=shared.get(part, ""),
                )


def read_page(prs: Any, number: int, marks: Marks) -> Page | None:
    """`number`（1 から）のページを読む。無ければ None。

    `marks` は、同じ見本の続きのページを読むときに使い回す。
    """
    if not 1 <= number <= len(prs.slides):
        return None
    return _Reader(prs, number, prs.slides[number - 1], marks).read()


def text_capacity(slot: Slot, part: Any) -> int:
    """文の枠に入る全角の字数。"""
    best = _MAX_CHARS
    for placed in slot.placed:
        ctx = TextContext(placed.shape._element, part, placed.shape)  # noqa: SLF001
        box, sample = text_box(ctx, placed), measured(ctx)
        p = sample_paragraph(ctx)
        make = ctx.line_maker(p, sample_format(p))
        best = longest(
            best,
            lambda n, m=make, b=box, s=sample: measure.fits_with_sample([m("あ" * n)], b, s),
        )
    return best


def longest(upper: int, ok: Any) -> int:
    """`ok(n)` が成り立つ最大の n（0 から upper。短いほど成り立つ）。"""
    low, high = 0, upper
    while low < high:
        middle = (low + high + 1) // 2
        if ok(middle):
            low = middle
        else:
            high = middle - 1
    return low


def sample_paragraph(ctx: TextContext) -> Any:
    """書式を写す元の段落（字のある最初の段落。無ければ最初の段落）。"""
    return sample_of(list(ctx.body.iter(qn("a:p"))))


def sample_of(paragraphs: list[Any]) -> Any:
    return next((p for p in paragraphs if _written_run(p) is not None), paragraphs[0])


def _written_run(p: Any) -> Any:
    """字のある最初の run（空の run の書式は、画面に見えていないので写さない）。"""
    return next((r for r in p.findall(qn("a:r")) if r.findtext(qn("a:t"))), None)


def sample_format(p: Any) -> Any:
    """書式を写す元の字の書式。"""
    run = _written_run(p)
    return run.find(qn("a:rPr")) if run is not None else p.find(qn("a:endParaRPr"))
