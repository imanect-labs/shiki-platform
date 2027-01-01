"""解析の出来を数える（`ParseQuality`・#44）。

表が崩れた・見出しが取れなかった・文字化けした、といった解析の失敗は、黙ってチャンクに
なって誤回答の原因になる。ここでは本文を一切持ち出さず、数とラベルだけを数える。

- Docling 経路は `DoclingDocument`（ページ・表・本文の prov）と `ConversionResult`
  （status・ページ別の OCR 信頼度）から数える。
- 見出しと置換文字は、Rust 側が実際に受け取るブロック列から数える（経路によらず同じ定義）。
"""

from __future__ import annotations

import math
import re
from collections import Counter
from collections.abc import Iterable
from typing import Any

from .schemas import BlockType, ParsedBlock, ParseFallback, ParseQuality, ParserKind

# U+FFFD と制御文字（Unicode の Cc = U+0000–001F・U+007F–009F）。本文に普通に現れる
# 改行・タブ（\t \n \r）は除く。1 文字ずつの Python ループではなく正規表現（C 実装）で
# 数え、大きな文書でも呼び出し側を長く止めない。
_BROKEN_CHARS = re.compile("[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f\ufffd]")


def replacement_char_ratio(texts: Iterable[str]) -> float:
    """U+FFFD と制御文字が本文の文字に占める割合（文字が無ければ 0）。"""
    total = broken = 0
    for text in texts:
        total += len(text)
        broken += sum(1 for _ in _BROKEN_CHARS.finditer(text))
    return broken / total if total else 0.0


def _block_counts(blocks: list[ParsedBlock]) -> dict[str, Any]:
    """ブロック列から数える値（見出し・置換文字）。"""
    levels = Counter(b.level or 1 for b in blocks if b.type == BlockType.HEADING)
    return {
        "heading_count": sum(levels.values()),
        "heading_levels": dict(sorted(levels.items())),
        "replacement_char_ratio": replacement_char_ratio(b.text for b in blocks),
    }


def block_quality(
    blocks: list[ParsedBlock],
    parser: ParserKind,
    synthetic: set[int] | None = None,
    fallback: ParseFallback = ParseFallback.NONE,
) -> ParseQuality:
    """Docling を経由しない経路（平文・スライド）の品質。

    ページはブロックの `page`（スライドはスライド番号）から数える。平文はページを持たない。
    `synthetic` は文書から取れた文字ではなく補ったブロックの番号（文字の無いスライドの
    「スライド N」見出し）。総ページ数には数えるが、文字が取れたページ・見出し・文字化けには
    数えない（文字が取れなかったページを品質から判別できるようにする）。
    """
    synthetic = synthetic or set()
    extracted = [b for i, b in enumerate(blocks) if i not in synthetic]
    return ParseQuality(
        parser=parser,
        fallback=fallback,
        page_count=len({b.page for b in blocks if b.page is not None}),
        pages_with_text=len({b.page for b in extracted if b.page is not None}),
        **_block_counts(extracted),
    )


def _cells(table: Any) -> list[Any]:
    return list(getattr(getattr(table, "data", None), "table_cells", None) or [])


def _table_has_cells(table: Any) -> bool:
    return any((getattr(c, "text", "") or "").strip() for c in _cells(table))


def _pages_with_text(document: Any) -> int:
    """本文（または中身のある表）の prov があるページの数。

    ページ一覧（`document.pages`）にあるページだけを数える。一覧に無いページを指す prov が
    あっても、文字が取れたページ数が総ページ数を超えないようにする。
    """
    from docling_core.types.doc import TableItem

    pages: set[int] = set()
    for item, _level in document.iterate_items():
        if isinstance(item, TableItem):
            has_text = _table_has_cells(item)
        else:
            has_text = bool((getattr(item, "text", "") or "").strip())
        if has_text:
            pages.update(int(p.page_no) for p in getattr(item, "prov", None) or [])
    return len(pages & {int(no) for no in getattr(document, "pages", None) or {}})


def _ocr_scores(result: Any, page_nos: set[int]) -> list[float]:
    """OCR したセルがあるページの OCR 信頼度（Docling はセルが無いページを NaN にする）。

    ページ一覧（`page_nos`、Docling の文書と同じ 1 始まり）にあるページだけを使い、
    有限でない値（NaN・無限大）は捨てる（割合が 1 を超えず、JSON にできない値を出さない）。
    """
    confidence = getattr(result, "confidence", None)
    pages = getattr(confidence, "pages", None) or {}
    scores = []
    for page_no, page in pages.items():
        score = getattr(page, "ocr_score", None)
        if int(page_no) not in page_nos or score is None:
            continue
        if math.isfinite(float(score)):
            scores.append(float(score))
    return scores


def _fallback(result: Any) -> ParseFallback:
    status = getattr(result, "status", None)
    value = getattr(status, "value", status)
    if value == "partial_success":
        return ParseFallback.PARTIAL_SUCCESS
    return ParseFallback.NONE


def docling_quality(document: Any, result: Any, blocks: list[ParsedBlock]) -> ParseQuality:
    """Docling の変換結果の品質。`result` は `ConversionResult`（status・confidence を読む）。"""
    page_nos = {int(no) for no in getattr(document, "pages", None) or {}}
    page_count = len(page_nos)
    tables = list(getattr(document, "tables", None) or [])
    ocr = _ocr_scores(result, page_nos)
    return ParseQuality(
        parser=ParserKind.DOCLING,
        fallback=_fallback(result),
        page_count=page_count,
        pages_with_text=_pages_with_text(document),
        ocr_page_ratio=len(ocr) / page_count if page_count else 0.0,
        ocr_confidence=sum(ocr) / len(ocr) if ocr else None,
        table_count=len(tables),
        table_cell_count=sum(len(_cells(t)) for t in tables),
        tables_without_cells=sum(1 for t in tables if not _table_has_cells(t)),
        **_block_counts(blocks),
    )
