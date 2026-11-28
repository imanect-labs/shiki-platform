"""解析の出来を数える（`ParseQuality`・#44）。

表が崩れた・見出しが取れなかった・文字化けした、といった解析の失敗は、黙ってチャンクに
なって誤回答の原因になる。ここでは本文を一切持ち出さず、数とラベルだけを数える。

- Docling 経路は `DoclingDocument`（ページ・表・本文の prov）と `ConversionResult`
  （status・ページ別の OCR 信頼度）から数える。
- 見出しと置換文字は、Rust 側が実際に受け取るブロック列から数える（経路によらず同じ定義）。
"""

from __future__ import annotations

import math
import unicodedata
from collections import Counter
from collections.abc import Iterable
from typing import Any

from .schemas import BlockType, ParsedBlock, ParseFallback, ParseQuality, ParserKind

# 制御文字のうち、本文に普通に現れるもの（数えない）。
_ALLOWED_CONTROLS = frozenset("\n\r\t")


def _is_broken_char(ch: str) -> bool:
    if ch == "�":
        return True
    return ch not in _ALLOWED_CONTROLS and unicodedata.category(ch) == "Cc"


def replacement_char_ratio(texts: Iterable[str]) -> float:
    """U+FFFD と制御文字が本文の文字に占める割合（文字が無ければ 0）。"""
    total = broken = 0
    for text in texts:
        total += len(text)
        broken += sum(1 for ch in text if _is_broken_char(ch))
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
    blocks: list[ParsedBlock], parser: ParserKind, synthetic: set[int] | None = None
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
        page_count=len({b.page for b in blocks if b.page is not None}),
        pages_with_text=len({b.page for b in extracted if b.page is not None}),
        **_block_counts(extracted),
    )


def _cells(table: Any) -> list[Any]:
    return list(getattr(getattr(table, "data", None), "table_cells", None) or [])


def _table_has_cells(table: Any) -> bool:
    return any((getattr(c, "text", "") or "").strip() for c in _cells(table))


def _pages_with_text(document: Any) -> int:
    """本文（または中身のある表）の prov があるページの数。"""
    from docling_core.types.doc import TableItem

    pages: set[int] = set()
    for item, _level in document.iterate_items():
        if isinstance(item, TableItem):
            has_text = _table_has_cells(item)
        else:
            has_text = bool((getattr(item, "text", "") or "").strip())
        if has_text:
            pages.update(int(p.page_no) for p in getattr(item, "prov", None) or [])
    return len(pages)


def _ocr_scores(result: Any) -> list[float]:
    """OCR したセルがあるページの OCR 信頼度（Docling はセルが無いページを NaN にする）。"""
    confidence = getattr(result, "confidence", None)
    pages = getattr(confidence, "pages", None) or {}
    scores = []
    for page in pages.values():
        score = getattr(page, "ocr_score", math.nan)
        if score is not None and not math.isnan(float(score)):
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
    page_count = len(getattr(document, "pages", None) or {})
    tables = list(getattr(document, "tables", None) or [])
    ocr = _ocr_scores(result)
    return ParseQuality(
        parser=ParserKind.DOCLING,
        fallback=_fallback(result),
        page_count=page_count,
        pages_with_text=_pages_with_text(document),
        ocr_page_ratio=min(1.0, len(ocr) / page_count) if page_count else 0.0,
        ocr_confidence=sum(ocr) / len(ocr) if ocr else None,
        table_count=len(tables),
        table_cell_count=sum(len(_cells(t)) for t in tables),
        tables_without_cells=sum(1 for t in tables if not _table_has_cells(t)),
        **_block_counts(blocks),
    )
