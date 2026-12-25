"""解析品質（`quality`）のテスト（#44）。

- 偽の Docling 文書（docling_core で組み立てた文書＋偽の ConversionResult）で各値を確かめる。
- 表を含む PDF・スキャン PDF・2 段組み PDF の見本はテストの中で生成し、Docling を実走させて
  確かめる（slow・WORKER_MODEL_TESTS=1。レイアウトモデルの DL と tesseract が要る）。
- どの経路でも `quality` の JSON に本文の文字列が入らないことを確かめる。
"""

from __future__ import annotations

import base64
import io
import json
import math
import os
import unicodedata
from types import SimpleNamespace

import pytest
from docling_core.types.doc import (
    BoundingBox,
    DocItemLabel,
    DoclingDocument,
    ProvenanceItem,
    Size,
    TableCell,
    TableData,
)
from fastapi.testclient import TestClient
from pydantic import ValidationError

from ingestion_worker import parse as parse_mod
from ingestion_worker.quality import (
    _BROKEN_CHARS,
    block_quality,
    docling_quality,
    replacement_char_ratio,
)
from ingestion_worker.schemas import ParsedBlock, ParseFallback, ParseResponse, ParserKind

# --- 偽の Docling 文書 ---------------------------------------------------------------

# 見本の本文（quality に漏れていないかを確かめる対象）。
SECRET_TITLE = "極秘の事業計画書"
SECRET_HEADING = "売上見込みの内訳"
SECRET_BODY = "取引先との契約金額は非公開です"
SECRET_CELL = "機密セルの値"


def _prov(page: int) -> ProvenanceItem:
    return ProvenanceItem(
        page_no=page, bbox=BoundingBox(l=10, t=20, r=200, b=40), charspan=(0, 1)
    )


def _table(texts: list[list[str]]) -> TableData:
    cells = [
        TableCell(
            text=text,
            start_row_offset_idx=r,
            end_row_offset_idx=r + 1,
            start_col_offset_idx=c,
            end_col_offset_idx=c + 1,
        )
        for r, row in enumerate(texts)
        for c, text in enumerate(row)
    ]
    return TableData(table_cells=cells, num_rows=len(texts), num_cols=len(texts[0]))


def _fake_document() -> DoclingDocument:
    """4 ページ: 1 は見出しと本文、2 は表 2 つ（中身あり／全セル空）、3 は空の表、4 は何も無い。"""
    doc = DoclingDocument(name="fake")
    for page in range(1, 5):
        doc.add_page(page_no=page, size=Size(width=595, height=842))
    doc.add_title(SECRET_TITLE, prov=_prov(1))
    doc.add_heading(SECRET_HEADING, level=1, prov=_prov(1))
    doc.add_heading("小見出しA", level=2, prov=_prov(1))
    doc.add_heading("小見出しB", level=2, prov=_prov(1))
    doc.add_text(DocItemLabel.TEXT, f"{SECRET_BODY}�\x00", prov=_prov(1))
    doc.add_table(data=_table([["項目", "金額"], [SECRET_CELL, "100"]]), prov=_prov(2))
    # セル照合に失敗した表（枠はあるが文字が取れなかった）。
    doc.add_table(data=_table([["", ""], ["", ""]]), prov=_prov(2))
    # 構造が取れなかった表（セル 0 件）。この表しか無いページは「文字が取れた」に数えない。
    doc.add_table(data=TableData(table_cells=[], num_rows=0, num_cols=0), prov=_prov(3))
    return doc


def _fake_result(status: str, ocr_scores: dict[int, float]) -> SimpleNamespace:
    pages = {no: SimpleNamespace(ocr_score=score) for no, score in ocr_scores.items()}
    return SimpleNamespace(
        status=SimpleNamespace(value=status), confidence=SimpleNamespace(pages=pages)
    )


def test_docling_quality_counts_pages_tables_headings_and_ocr() -> None:
    doc = _fake_document()
    blocks = parse_mod._docling_blocks(doc)
    # 4 ページ中 2 ページで OCR したセルがある（NaN は OCR していないページ）。
    result = _fake_result("success", {1: 0.9, 2: math.nan, 3: 0.7, 4: math.nan})

    q = docling_quality(doc, result, blocks)

    assert q.parser == ParserKind.DOCLING
    assert q.fallback == ParseFallback.NONE
    assert q.page_count == 4
    assert q.pages_with_text == 2  # 1（本文）と 2（中身のある表）。3 の空の表・4 は数えない。
    assert q.ocr_page_ratio == pytest.approx(0.5)
    assert q.ocr_confidence == pytest.approx(0.8)
    assert q.table_count == 3
    assert q.table_cell_count == 8
    assert q.tables_without_cells == 2
    # TITLE はレベル 1、SECTION_HEADER は level+1（ブロック列と同じ定義）。
    assert q.heading_count == 4
    assert q.heading_levels == {1: 1, 2: 1, 3: 2}
    assert q.replacement_char_ratio > 0


def test_docling_quality_without_ocr_or_pages() -> None:
    """OCR したページが無ければ信頼度は null、ページの無い形式（docx 等）は 0。"""
    doc = DoclingDocument(name="no-pages")
    doc.add_text(DocItemLabel.TEXT, "本文")
    blocks = parse_mod._docling_blocks(doc)

    q = docling_quality(doc, _fake_result("partial_success", {}), blocks)

    assert q.fallback == ParseFallback.PARTIAL_SUCCESS
    assert (q.page_count, q.pages_with_text, q.ocr_page_ratio) == (0, 0, 0.0)
    assert q.ocr_confidence is None
    assert (q.table_count, q.heading_count, q.heading_levels) == (0, 0, {})
    # confidence を持たない結果（他形式・古い Docling）でも落ちない。
    assert docling_quality(doc, SimpleNamespace(), blocks).ocr_confidence is None


def test_quality_json_has_no_document_text() -> None:
    doc = _fake_document()
    blocks = parse_mod._docling_blocks(doc)
    q = docling_quality(doc, _fake_result("success", {1: 0.9}), blocks)

    dumped = q.model_dump_json()

    for text in (SECRET_TITLE, SECRET_HEADING, SECRET_BODY, SECRET_CELL, "小見出しA", "項目"):
        assert text not in dumped
    # 値は数とラベルだけ（文字列の値は parser と fallback のラベルのみ）。
    strings = {v for v in q.model_dump(mode="json").values() if isinstance(v, str)}
    assert strings == {"docling", "none"}


def test_ocr_scores_ignore_pages_outside_page_list_and_non_finite_values() -> None:
    """ページ一覧に無いページの OCR スコアと、有限でない値（NaN・無限大）は集計に使わない。"""
    doc = DoclingDocument(name="ocr")
    for page in (1, 2):
        doc.add_page(page_no=page, size=Size(width=595, height=842))
    doc.add_text(DocItemLabel.TEXT, "本文", prov=_prov(1))
    scores = {1: 0.6, 2: math.inf, 7: 0.2, 8: 0.4}
    q = docling_quality(doc, _fake_result("success", scores), parse_mod._docling_blocks(doc))

    assert q.ocr_page_ratio == pytest.approx(0.5)
    assert q.ocr_confidence == pytest.approx(0.6)
    assert "Infinity" not in q.model_dump_json()


def test_parse_response_requires_quality() -> None:
    with pytest.raises(ValidationError):
        ParseResponse(blocks=[])
    with pytest.raises(ValidationError):
        ParseResponse(blocks=[], quality=None)


def test_replacement_char_ratio_counts_fffd_and_controls_only() -> None:
    assert replacement_char_ratio([]) == 0.0
    assert replacement_char_ratio(["改行\nとタブ\tは数えない\r"]) == 0.0
    assert replacement_char_ratio(["ab�\x07"]) == pytest.approx(0.5)
    assert replacement_char_ratio(["�", "abc"]) == pytest.approx(0.25)


def test_replacement_chars_match_unicode_control_category() -> None:
    """正規表現の文字集合が「U+FFFD ＋ 改行・タブ以外の Cc」と一致する（BMP 全体で照合）。"""
    expected = {
        ch
        for ch in map(chr, range(0x10000))
        if ch == "\ufffd" or (ch not in "\n\r\t" and unicodedata.category(ch) == "Cc")
    }
    got = {ch for ch in map(chr, range(0x10000)) if _BROKEN_CHARS.fullmatch(ch)}
    assert got == expected


def test_pages_with_text_ignores_pages_missing_from_page_list() -> None:
    """ページ一覧に無いページを指す prov は数えない（文字のあるページ数 ≦ 総ページ数）。"""
    doc = DoclingDocument(name="stray")
    doc.add_page(page_no=1, size=Size(width=595, height=842))
    doc.add_text(DocItemLabel.TEXT, "一枚目", prov=_prov(1))
    doc.add_text(DocItemLabel.TEXT, "一覧に無いページ", prov=_prov(9))

    q = docling_quality(doc, SimpleNamespace(), parse_mod._docling_blocks(doc))

    assert (q.page_count, q.pages_with_text) == (1, 1)


def test_block_quality_counts_slide_pages_and_headings() -> None:
    blocks = [
        ParsedBlock(type="heading", level=1, text="題"),
        ParsedBlock(type="heading", level=2, text="一枚目", page=1),
        ParsedBlock(type="paragraph", text="本文", page=1),
        ParsedBlock(type="heading", level=2, text="二枚目", page=2),
    ]
    q = block_quality(blocks, ParserKind.SLIDE)
    assert (q.parser, q.fallback) == (ParserKind.SLIDE, ParseFallback.NONE)
    assert (q.page_count, q.pages_with_text) == (2, 2)
    assert q.heading_levels == {1: 1, 2: 2}
    assert (q.table_count, q.ocr_page_ratio, q.ocr_confidence) == (0, 0.0, None)


# --- /parse の応答 -------------------------------------------------------------------


def _post(client: TestClient, data: bytes, content_type: str, name: str) -> dict:
    resp = client.post(
        "/parse",
        json={
            "tenant_id": "a-corp",
            "content_base64": base64.b64encode(data).decode(),
            "content_type": content_type,
            "file_name": name,
        },
    )
    assert resp.status_code == 200, resp.text
    return resp.json()


def test_parse_plain_text_returns_quality(client: TestClient) -> None:
    body = _post(client, f"{SECRET_BODY}\n\n二段落目�".encode(), "text/plain", "a.txt")
    assert body["used_ocr"] is False
    q = body["quality"]
    assert (q["parser"], q["fallback"], q["page_count"], q["heading_count"]) == (
        "plain_text",
        "none",
        0,
        0,
    )
    assert q["replacement_char_ratio"] > 0
    assert SECRET_BODY not in str(q)


def test_parse_slide_returns_quality(client: TestClient) -> None:
    slide = {
        "meta": {"title": SECRET_TITLE},
        "slides": [{"html": f"<h1>一枚目</h1><p>{SECRET_BODY}</p>"}, {"html": "<h1>二枚目</h1>"}],
    }
    body = _post(client, json.dumps(slide).encode(), "application/vnd.shiki.slide+json", "a.slide")
    q = body["quality"]
    assert (q["parser"], q["page_count"], q["pages_with_text"]) == ("slide", 2, 2)
    assert q["heading_levels"] == {"1": 1, "2": 2}
    assert SECRET_TITLE not in str(q) and SECRET_BODY not in str(q)


def test_parse_slide_without_text_is_not_counted_as_extracted(client: TestClient) -> None:
    """画像だけのスライドに補う「スライド N」見出しは、文字が取れたページ・見出しに数えない。"""
    slide = {"slides": [{"html": '<img src="chart.png">'}, {"html": "<h1>二枚目</h1><p>本文</p>"}]}
    body = _post(client, json.dumps(slide).encode(), "application/vnd.shiki.slide+json", "b.slide")
    assert body["blocks"][0]["text"] == "スライド 1"  # ブロック列は従来どおり。
    q = body["quality"]
    assert (q["page_count"], q["pages_with_text"]) == (2, 1)
    assert (q["heading_count"], q["heading_levels"]) == (1, {"2": 1})


# --- PDF の見本（Docling 実走） --------------------------------------------------------


def _pdf(pages: list[str]) -> bytes:
    """ページごとの描画命令（PDF の content stream）から最小の PDF を組み立てる。

    フォントは標準 14 フォント（Helvetica）なので埋め込み不要。見本のバイナリを置かない。
    """
    n = len(pages)
    objs: list[bytes] = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [%s] /Count %d >>"
        % (b" ".join(b"%d 0 R" % (5 + 2 * i) for i in range(n)), n),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>",
    ]
    for i, content in enumerate(pages):
        stream = content.encode()
        objs.append(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] "
            b"/Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents %d 0 R >>" % (6 + 2 * i)
        )
        objs.append(b"<< /Length %d >>\nstream\n%s\nendstream" % (len(stream), stream))
    out = io.BytesIO()
    out.write(b"%PDF-1.4\n")
    offsets = []
    for no, obj in enumerate(objs, start=1):
        offsets.append(out.tell())
        out.write(b"%d 0 obj\n%s\nendobj\n" % (no, obj))
    xref = out.tell()
    out.write(b"xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1))
    for off in offsets:
        out.write(b"%010d 00000 n \n" % off)
    trailer = b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n"
    out.write(trailer % (len(objs) + 1, xref))
    return out.getvalue()


def _text(x: float, y: float, text: str, size: int = 11, font: str = "F1") -> str:
    return f"BT /{font} {size} Tf {x} {y} Td ({text}) Tj ET\n"


# 表の見本: 罫線つきの 4 行 × 3 列（ヘッダ行つき）。
TABLE_ROWS = [
    ["Region", "Quarter", "Revenue"],
    ["Tokyo", "Q1", "1200"],
    ["Osaka", "Q2", "980"],
    ["Nagoya", "Q3", "760"],
]


def _table_pdf() -> bytes:
    x0, y0, w, h = 72, 600, 150, 24
    ops = _text(72, 720, "Quarterly Revenue Report", 18, "F2")
    ops += _text(72, 690, "The table below lists revenue by region and quarter.")
    ops += "0.5 w\n"
    for r in range(len(TABLE_ROWS) + 1):
        ops += f"{x0} {y0 - r * h} m {x0 + 3 * w} {y0 - r * h} l S\n"
    for c in range(4):
        ops += f"{x0 + c * w} {y0} m {x0 + c * w} {y0 - len(TABLE_ROWS) * h} l S\n"
    for r, row in enumerate(TABLE_ROWS):
        for c, cell in enumerate(row):
            ops += _text(x0 + c * w + 6, y0 - (r + 1) * h + 8, cell)
    return _pdf([ops])


TWO_COLUMN_WORDS = (
    "Section {n} paragraph {p} describes the onboarding procedure for new members "
    "and the expected review steps"
)


def _two_column_pdf() -> bytes:
    pages = []
    for n in (1, 2):
        ops = _text(72, 770, f"Chapter {n} Overview", 18, "F2")
        for col, x in enumerate((72, 320)):
            y = 730
            for p in range(1, 4):
                words = TWO_COLUMN_WORDS.format(n=n, p=col * 3 + p).split()
                for i in range(0, len(words), 5):
                    ops += _text(x, y, " ".join(words[i : i + 5]), 10)
                    y -= 13
                y -= 12
        pages.append(ops)
    return _pdf(pages)


SCANNED_LINES = ["Scanned Notice", "Office closes at 6 pm", "Submit forms by Friday"]


def _scanned_pdf() -> bytes:
    """文字を画像として焼き込んだ 1 ページ（テキスト層なし＝スキャン PDF）。"""
    from PIL import Image, ImageDraw, ImageFont

    image = Image.new("RGB", (1240, 1754), "white")
    draw = ImageDraw.Draw(image)
    font = ImageFont.load_default(size=48)
    for i, line in enumerate(SCANNED_LINES):
        draw.text((120, 160 + i * 110), line, fill="black", font=font)
    out = io.BytesIO()
    image.save(out, format="PDF", resolution=150)
    return out.getvalue()


requires_models = pytest.mark.skipif(
    os.environ.get("WORKER_MODEL_TESTS") != "1",
    reason="PDF 変換はレイアウトモデル DL と tesseract を要するため opt-in",
)


def _assert_no_text(quality: dict, texts: list[str]) -> None:
    dumped = str(quality)
    for text in texts:
        assert text not in dumped


@pytest.mark.slow
@requires_models
def test_pdf_with_table_counts_tables_and_cells(client: TestClient) -> None:
    q = _post(client, _table_pdf(), "application/pdf", "table.pdf")["quality"]
    assert q["parser"] == "docling"
    assert (q["page_count"], q["pages_with_text"]) == (1, 1)
    assert q["table_count"] == 1
    assert q["table_cell_count"] == len(TABLE_ROWS) * len(TABLE_ROWS[0])
    assert q["tables_without_cells"] == 0
    assert q["ocr_page_ratio"] == 0.0  # テキスト層のある PDF は OCR しない。
    _assert_no_text(q, ["Tokyo", "Revenue", "Quarterly"])


@pytest.mark.slow
@requires_models
def test_scanned_pdf_reports_ocr_pages(client: TestClient) -> None:
    q = _post(client, _scanned_pdf(), "application/pdf", "scan.pdf")["quality"]
    assert (q["page_count"], q["pages_with_text"]) == (1, 1)
    assert q["ocr_page_ratio"] == 1.0
    assert q["ocr_confidence"] is not None and 0 < q["ocr_confidence"] <= 1
    _assert_no_text(q, ["Scanned", "Office", "Friday"])


@pytest.mark.slow
@requires_models
def test_two_column_pdf_counts_pages_and_headings(client: TestClient) -> None:
    q = _post(client, _two_column_pdf(), "application/pdf", "columns.pdf")["quality"]
    assert (q["page_count"], q["pages_with_text"]) == (2, 2)
    assert q["heading_count"] >= 2  # 各ページの章見出し。
    assert q["table_count"] == 0
    assert q["ocr_page_ratio"] == 0.0
    assert q["replacement_char_ratio"] == 0.0
    _assert_no_text(q, ["Chapter", "onboarding", "Overview"])
