"""見本を読む口と、枠に入れる口（どちらも bytes を受け取って返すだけ）。"""

import base64
import binascii
import logging
import traceback
from collections.abc import Iterator
from pathlib import PurePath
from typing import Any

from fastapi import APIRouter, Depends, HTTPException
from pydantic import BaseModel, Field

from ..parse import ParseSlots
from ..settings import get_settings
from . import fill as filling
from .marks import Marks
from .model import Page, Problem, open_template, read_page, text_capacity
from .package import TemplateError

logger = logging.getLogger(__name__)

router = APIRouter(prefix="/pptx/template")

_MAX_PAGES = 50
_MAX_ROWS = 500
_EMU_PER_MM = 36000


class TemplateRequest(BaseModel):
    tenant_id: str = Field(min_length=1)
    data_base64: str = Field(min_length=1)


class SlotInfo(BaseModel):
    """枠。`max_chars` は全角で数えた字数の目安、`columns`・`max_rows` は表だけ。"""

    name: str
    kind: str
    description: str
    max_chars: int | None = None
    columns: list[str] | None = None
    max_rows: int | None = None


class ProblemInfo(BaseModel):
    page: int
    shape: str
    code: str
    message: str
    blocking: bool


class ValueInfo(BaseModel):
    """`{{名前}}`。`used_in` は、それが入る文（いくつもの所に入るなら「 ／ 」でつなぐ）。"""

    name: str
    used_in: str


class PageInfo(BaseModel):
    page: int
    usage: str
    slots: list[SlotInfo]
    values: list[ValueInfo]
    problems: list[ProblemInfo]


class ReadResponse(BaseModel):
    width_mm: int
    height_mm: int
    total_pages: int
    pages: list[PageInfo]


class TextInput(BaseModel):
    slot: str = Field(max_length=200)
    text: str = Field(max_length=20_000)


class TableInput(BaseModel):
    slot: str = Field(max_length=200)
    columns: list[str] = Field(max_length=100)
    rows: list[list[str]] = Field(max_length=_MAX_ROWS)


class ValueInput(BaseModel):
    name: str = Field(max_length=200)
    value: str = Field(max_length=20_000)
    # 返すときだけ: 値を入れた後の文（入る箇所ごと）。
    shown: list[str] = Field(default_factory=list)


class PictureInput(BaseModel):
    slot: str = Field(max_length=200)
    data_base64: str
    alt: str = ""


class FillRequest(TemplateRequest):
    page: int
    texts: list[TextInput] = Field(default_factory=list, max_length=100)
    tables: list[TableInput] = Field(default_factory=list, max_length=50)
    values: list[ValueInput] = Field(default_factory=list, max_length=500)
    pictures: list[PictureInput] = Field(default_factory=list, max_length=50)
    # false なら、入るかどうかだけを確かめる。
    output: bool = False


class FillResponse(BaseModel):
    """`problems` があればファイルは無い。`texts` などは、実際に入れる形に整えた中身。"""

    problems: list[dict[str, Any]]
    notes: list[str]
    texts: list[TextInput]
    tables: list[TableInput]
    values: list[ValueInput]
    alts: list[str]
    # できる（できた）ファイルの大きさ。呼び出し側が、自分の保存の上限と承認の前に見比べる。
    size_bytes: int = 0
    data_base64: str | None = None


def _refuse(error: str, detail: str) -> HTTPException:
    return HTTPException(status_code=422, detail={"error": error, "detail": detail})


def _decode(raw: str) -> bytes:
    try:
        data = base64.b64decode(raw, validate=True)
    except (binascii.Error, ValueError) as exc:
        raise _refuse("invalid_base64", "データをデコードできません") from exc
    limit = get_settings().max_edit_bytes
    if len(data) > limit:
        raise _refuse("too_large", f"ファイルが大きすぎます（最大 {limit // (1024 * 1024)} MB）。")
    return data


def _place(exc: BaseException) -> str:
    """例外の起きた場所。文言には文書の中身が混ざりうるので、場所だけをログに残す。"""
    frames = traceback.extract_tb(exc.__traceback__)
    ours = [f for f in frames if PurePath(f.filename).parent.name == "pptx_template"] or frames
    return f"{PurePath(ours[-1].filename).name}:{ours[-1].lineno}" if ours else "?"


# 呼び出し側が待つのをやめても計算は続くので、同時に走る数を抑える（超えたら待たせずに 503）。
_slots = ParseSlots()


def _slot() -> Iterator[None]:
    limit = get_settings().max_concurrent_templates
    if not _slots.try_acquire(limit):
        raise HTTPException(
            status_code=503,
            detail={"error": "busy", "detail": f"同時実行が上限 {limit} に達しています。"},
            headers={"Retry-After": "2"},
        )
    try:
        yield
    finally:
        _slots.release()


@router.post("/read", dependencies=[Depends(_slot)])
def read(req: TemplateRequest) -> ReadResponse:
    """見本のページごとに、枠・値の名前・使い方・見本の誤りを返す。"""
    data = _decode(req.data_base64)
    logger.info("pptx template read tenant=%s bytes=%d", req.tenant_id, len(data))
    try:
        prs = open_template(data)
        total = len(prs.slides)
        marks = Marks()
        numbers = range(1, min(total, _MAX_PAGES) + 1)
        found = [read_page(prs, number, marks) for number in numbers]
        problems = _told_once([problem for page in found for problem in page.problems])
        pages = [_page_info(page, problems.get(page.number, [])) for page in found]
    except TemplateError as exc:
        raise _refuse(exc.code, exc.message) from exc
    except (
        Exception
    ) as exc:  # 想定外の形の見本は、内部エラー（再試行）ではなく見本の誤りとして返す。
        logger.warning(
            "pptx template read failed tenant=%s: %s at %s",
            req.tenant_id, type(exc).__name__, _place(exc),
        )  # fmt: skip
        raise _refuse("broken", _UNREADABLE) from exc
    return ReadResponse(
        width_mm=round(prs.slide_width / _EMU_PER_MM),
        height_mm=round(prs.slide_height / _EMU_PER_MM),
        total_pages=total,
        pages=pages,
    )


_UNREADABLE = "見本を読めません。PowerPoint で開いて保存し直してください。"


def _told_once(problems: list[Problem]) -> dict[int, list[ProblemInfo]]:
    """ページごとの誤り。共有するレイアウトやマスターの誤りは、最初のページで 1 回だけ知らせる。"""
    pages: dict[tuple, list[int]] = {}
    for p in problems:
        pages.setdefault((p.shared or p.page, p.shape, p.code, p.message), []).append(p.page)
    told: dict[int, list[ProblemInfo]] = {}
    for p in problems:
        same = pages[p.shared or p.page, p.shape, p.code, p.message]
        if p.page != same[0]:
            continue
        message = p.message
        if len(same) > 1:
            message += f"（{'・'.join(map(str, same))} ページに共通）"
        told.setdefault(p.page, []).append(
            ProblemInfo(
                page=p.page, shape=p.shape, code=p.code, message=message, blocking=p.blocking
            )
        )
    return told


def _page_info(page: Page, problems: list[ProblemInfo]) -> PageInfo:
    broken = {p.shape for p in page.problems if p.blocking}
    slots = []
    for slot in page.slots:
        info = SlotInfo(name=slot.name, kind=slot.kind, description=slot.description)
        if slot.placed[0].shape.name not in broken:
            if slot.kind == "text":
                info.max_chars = text_capacity(slot, page.slide.part)
            elif slot.kind == "table":
                info.columns, info.max_rows = filling.table_info(slot, page.slide.part)
        slots.append(info)
    return PageInfo(
        page=page.number,
        usage=page.usage,
        slots=slots,
        values=[ValueInfo(name=n, used_in=" ／ ".join(c)) for n, c in page.values.items()],
        problems=problems,
    )


@router.post("/fill", dependencies=[Depends(_slot)])
def fill(req: FillRequest) -> FillResponse:
    """枠に入れて、入るか確かめる。`output` なら、できたファイルも返す。"""
    data = _decode(req.data_base64)
    content = filling.Content(
        texts=[(t.slot, t.text) for t in req.texts],
        tables=[filling.Table(t.slot, t.columns, t.rows) for t in req.tables],
        values=[(v.name, v.value) for v in req.values],
        pictures=[filling.Picture(p.slot, _decode(p.data_base64), p.alt) for p in req.pictures],
    )
    if any(len(row) != len(t.columns) for t in req.tables for row in t.rows):
        raise _refuse("invalid_table", "表の行と列の数が合っていません。")
    logger.info(
        "pptx template fill tenant=%s page=%d output=%s", req.tenant_id, req.page, req.output
    )
    try:
        done = filling.fill(data, req.page, content, req.output, get_settings().max_edit_bytes)
    except TemplateError as exc:
        raise _refuse(exc.code, exc.message) from exc
    except Exception as exc:
        logger.warning(
            "pptx template fill failed tenant=%s page=%d output=%s: %s at %s",
            req.tenant_id, req.page, req.output, type(exc).__name__, _place(exc),
        )  # fmt: skip
        raise _refuse("broken", _UNREADABLE) from exc
    return FillResponse(
        problems=done.problems,
        notes=done.notes,
        texts=[TextInput(slot=s, text=t) for s, t in done.content.texts],
        tables=[
            TableInput(slot=t.slot, columns=t.columns, rows=t.rows) for t in done.content.tables
        ],
        values=[
            ValueInput(name=n, value=v, shown=done.shown.get(n, [])) for n, v in done.content.values
        ],
        alts=[p.alt for p in done.content.pictures],
        size_bytes=done.size,
        data_base64=base64.b64encode(done.data).decode("ascii") if done.data else None,
    )
