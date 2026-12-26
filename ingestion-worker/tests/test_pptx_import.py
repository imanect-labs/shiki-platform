"""/import/pptx（#2038）のテスト。

pptx は python-pptx でその場生成する（バイナリの golden ファイルを持たない）。入力は敵対的に
扱うので、壊れた zip・zip 爆弾・項目数・上限超え・HTML の混入も確かめる。
"""

import base64
import io
import re
import zipfile

import pytest
from fastapi.testclient import TestClient
from lxml import etree
from PIL import Image
from pptx import Presentation
from pptx.chart.data import CategoryChartData
from pptx.dml.color import RGBColor
from pptx.enum.chart import XL_CHART_TYPE
from pptx.enum.shapes import MSO_CONNECTOR, MSO_SHAPE
from pptx.opc.constants import RELATIONSHIP_TYPE as RT
from pptx.util import Emu, Inches, Pt

from ingestion_worker import pptx_import
from ingestion_worker.pptx_import_convert import DeckConverter, Limits
from ingestion_worker.pptx_style import Theme, color_of

A_NS = "http://schemas.openxmlformats.org/drawingml/2006/main"
R_NS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
RT_IMAGE = RT.IMAGE


def _b64(data: bytes) -> str:
    return base64.b64encode(data).decode("ascii")


def _png(color: tuple[int, int, int]) -> io.BytesIO:
    buf = io.BytesIO()
    Image.new("RGB", (8, 4), color).save(buf, "PNG")
    buf.seek(0)
    return buf


def _save(prs) -> bytes:
    out = io.BytesIO()
    prs.save(out)
    return out.getvalue()


def _wide() -> Presentation:
    prs = Presentation()
    prs.slide_width, prs.slide_height = Inches(13.333), Inches(7.5)
    return prs


def _post(client: TestClient, data: bytes):
    return client.post(
        "/import/pptx",
        json={"tenant_id": "a-corp", "file_name": "deck.pptx", "data_base64": _b64(data)},
    )


def _sample_deck() -> bytes:
    prs = _wide()
    prs.core_properties.title = "四半期レビュー"
    s1 = prs.slides.add_slide(prs.slide_layouts[1])
    s1.shapes.title.text = "売上は前年比 120%"
    tf = s1.placeholders[1].text_frame
    tf.text = "新規顧客が 30 社増えた"
    second = tf.add_paragraph()
    second.text = "解約率は下がった"
    second.level = 1
    run = tf.add_paragraph().add_run()
    run.text = "太字の赤"
    run.font.bold = True
    run.font.size = Pt(30)
    run.font.color.rgb = RGBColor(0xC0, 0, 0)
    s1.notes_slide.notes_text_frame.text = "ここで数字を強調する"

    s2 = prs.slides.add_slide(prs.slide_layouts[6])
    box = s2.shapes.add_shape(
        MSO_SHAPE.ROUNDED_RECTANGLE, Inches(1), Inches(1), Inches(3), Inches(1.5)
    )
    box.text = "角丸"
    s2.shapes.add_shape(MSO_SHAPE.RIGHT_ARROW, Inches(5), Inches(1), Inches(2), Inches(1))
    s2.shapes.add_picture(_png((0, 128, 255)), Inches(1), Inches(3), Inches(4), Inches(2))
    # 同じ画像は 1 つにまとめる（ドライブに同じ画像を何枚も置かない）。
    s2.shapes.add_picture(_png((0, 128, 255)), Inches(6), Inches(3), Inches(2), Inches(1))
    table = s2.shapes.add_table(2, 2, Inches(8.5), Inches(3), Inches(4), Inches(1)).table
    for r in range(2):
        for c in range(2):
            table.cell(r, c).text = f"{r}-{c}"
    chart_data = CategoryChartData()
    chart_data.categories = ["A", "B"]
    chart_data.add_series("S", (1, 2))
    s2.shapes.add_chart(
        XL_CHART_TYPE.COLUMN_CLUSTERED, Inches(1), Inches(5.5), Inches(3), Inches(1.5), chart_data
    )
    s2.shapes.add_connector(MSO_CONNECTOR.STRAIGHT, Inches(5), Inches(6), Inches(9), Inches(6))
    s2.background.fill.solid()
    s2.background.fill.fore_color.rgb = RGBColor(0x10, 0x20, 0x30)
    s2._element.set("show", "0")
    return _save(prs)


def test_import_keeps_position_and_size_as_absolute_layout(client: TestClient) -> None:
    resp = _post(client, _sample_deck())
    assert resp.status_code == 200, resp.text
    body = resp.json()
    assert body["title"] == "四半期レビュー"
    s1, s2 = body["slides"]

    assert s1["html"].startswith('<section class="layout-free">')
    assert "売上は前年比 120%" in s1["html"]
    assert s1["notes"] == "ここで数字を強調する"
    # 箇条書きの記号と段落の字下げ、文字の書式（30pt = 40px・太字・色）。
    assert "•" in s1["html"]
    assert "font-size:40px;font-weight:700;color:#c00000" in s1["html"]
    assert s1["hidden"] is False

    # 1 インチ = 96px（16:9 の 13.333 インチが 1280px）。角丸は左 96px・上 96px・幅 288px。
    assert "left:96.02px;top:96px;width:288px;height:144px" in s2["html"]
    assert "border-radius:24px" in s2["html"]
    # 図形の文字は図形のスタイルの色（塗りの上の白）。
    assert re.search(r"color:#ffffff[^>]*>角丸<", s2["html"])
    # 矢印は SVG の path で描く。
    assert '<path d="M0 24 L144 24 L144 0 L192 48' in s2["html"]
    # 画像は目印だけを置き、同じ画像は 1 つにまとめる。
    assert s2["html"].count('data-shiki-import="img-1"') == 2
    assert [i["key"] for i in body["images"]] == ["img-1"]
    assert body["images"][0]["content_type"] == "image/png"
    assert body["images"][0]["ext"] == "png"
    # 表は <table> のまま（既定の表スタイルの見出し行は白の太字・アクセントの塗り）。
    assert "<table" in s2["html"] and ">1-1<" in s2["html"]
    assert "background-color:#4f81bd" in s2["html"]
    # グラフは点線の枠で場所を残し、レポートに載せる。
    assert "グラフ（取り込めませんでした）" in s2["html"]
    assert {"kind": "chart", "label": "グラフ", "slides": [2]} in body["report"]["skipped"]
    # 線（コネクタ）は回転させた罫線の箱。
    assert "border-top:1.33px solid #4f81bd" in s2["html"]
    assert s2["bg"] == {"color": "#102030"}
    assert s2["hidden"] is True
    assert body["report"]["slides"] == 2
    assert body["report"]["images"] == 1


def test_4_3_deck_is_letterboxed() -> None:
    prs = Presentation()  # 10 × 7.5 インチ
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    slide.shapes.add_shape(MSO_SHAPE.RECTANGLE, 0, 0, prs.slide_width, prs.slide_height)
    html = DeckConverter(prs).convert().slides[0]["html"]
    # 720 / 7.5in = 96px/in → 幅 960px、左右に 160px ずつ空ける。
    assert "left:160px;top:0px;width:960px;height:720px" in html


def test_group_children_map_to_parent_space() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    group = slide.shapes.add_group_shape()
    group.shapes.add_shape(MSO_SHAPE.RECTANGLE, Inches(1), Inches(1), Inches(1), Inches(1))
    # グループを 2 倍に引き伸ばす（子の座標系はそのまま）。
    xfrm = group._element.grpSpPr.find(f"{{{A_NS}}}xfrm")
    xfrm.find(f"{{{A_NS}}}ext").set("cx", str(Inches(2)))
    xfrm.find(f"{{{A_NS}}}ext").set("cy", str(Inches(2)))
    html = DeckConverter(prs).convert().slides[0]["html"]
    assert "left:96.02px;top:96px;width:192px;height:192px" in html


def _font_sizes(html: str) -> list[float]:
    return [float(v) for v in re.findall(r"<span style=\"font-size:([\d.]+)px", html)]


def test_group_scale_applies_to_text_size() -> None:
    def convert(stretch: bool) -> str:
        prs = _wide()
        slide = prs.slides.add_slide(prs.slide_layouts[6])
        group = slide.shapes.add_group_shape()
        box = group.shapes.add_textbox(Inches(1), Inches(1), Inches(2), Inches(1))
        box.text_frame.text = "グループの文字"
        box.text_frame.paragraphs[0].runs[0].font.size = Pt(20)
        if stretch:
            xfrm = group._element.grpSpPr.find(f"{{{A_NS}}}xfrm")
            xfrm.find(f"{{{A_NS}}}ext").set("cx", str(Inches(4)))
            xfrm.find(f"{{{A_NS}}}ext").set("cy", str(Inches(2)))
        return DeckConverter(prs).convert().slides[0]["html"]

    plain, stretched = _font_sizes(convert(False)), _font_sizes(convert(True))
    assert plain and stretched
    assert stretched[0] == pytest.approx(plain[0] * 2, rel=0.01)


def test_paragraph_default_run_props_are_inherited() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    box = slide.shapes.add_textbox(Inches(1), Inches(1), Inches(6), Inches(1))
    box.text_frame.text = "段落で指定した見出し"
    p = box.text_frame.paragraphs[0]._p
    ppr = p.get_or_add_pPr()
    d = etree.SubElement(ppr, f"{{{A_NS}}}defRPr", sz="4400", b="1")
    fill = etree.SubElement(d, f"{{{A_NS}}}solidFill")
    etree.SubElement(fill, f"{{{A_NS}}}srgbClr", val="FF0000")
    html = DeckConverter(prs).convert().slides[0]["html"]
    scale = 1280 / Inches(13.333)
    assert _font_sizes(html)[0] == pytest.approx(44 * 12700 * scale, abs=0.02)
    assert "font-weight:700" in html
    assert "color:#ff0000" in html


def test_slide_html_stays_within_editor_limit() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    for i in range(10):
        slide.shapes.add_textbox(Emu(i * 1000), 0, Inches(2), Inches(1)).text = f"文字 {i}"
    out = DeckConverter(prs, Limits(max_slide_html_chars=1500)).convert()
    html = out.slides[0]["html"]
    assert 0 < len(html) <= 1500 + 200  # 枠（section）と背景の分だけ上に乗る
    assert "文字 0" in html and "文字 9" not in html
    assert any(s["kind"] == "element_limit" for s in out.report()["skipped"])


def test_bmp_is_converted_to_png_and_huge_images_are_skipped() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    bmp = io.BytesIO()
    Image.new("RGB", (6, 3), (0, 128, 0)).save(bmp, "BMP")
    bmp.seek(0)
    slide.shapes.add_picture(bmp, 0, 0, Inches(1), Inches(1))
    out = DeckConverter(prs).convert()
    assert [i["content_type"] for i in out.images] == ["image/png"]
    data = base64.b64decode(out.images[0]["data_base64"])
    assert data.startswith(b"\x89PNG")
    assert Image.open(io.BytesIO(data)).size == (6, 3)

    # 表示側が描けない大きさ（画素数）は取り込まずに枠にする。
    out = DeckConverter(prs, Limits(max_image_pixels=10)).convert()
    assert out.images == []
    assert any(s["kind"] == "image_limit" for s in out.report()["skipped"])


def test_theme_color_modifiers() -> None:
    theme = Theme(scheme={"accent1": "4F81BD", "dk1": "000000"}, color_map={"tx1": "dk1"})
    el = etree.fromstring(
        f'<a:solidFill xmlns:a="{A_NS}"><a:schemeClr val="accent1">'
        '<a:lumMod val="50000"/></a:schemeClr></a:solidFill>'
    )
    assert color_of(el, theme).css() == "#254061"
    el = etree.fromstring(
        f'<a:solidFill xmlns:a="{A_NS}"><a:schemeClr val="tx1"><a:alpha val="50000"/>'
        "</a:schemeClr></a:solidFill>"
    )
    assert color_of(el, theme).css() == "rgba(0, 0, 0, 0.5)"


def test_text_links_and_font_names_cannot_inject_html() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    tb = slide.shapes.add_textbox(Inches(1), Inches(1), Inches(4), Inches(1))
    run = tb.text_frame.paragraphs[0].add_run()
    run.text = '<script>alert(1)</script>"><img src=x onerror=alert(2)>'
    run.font.name = "Evil'; background:url(http://x)"
    run.hyperlink.address = "javascript:alert(3)"
    ok = tb.text_frame.add_paragraph().add_run()
    ok.text = "社外のページ"
    ok.hyperlink.address = "https://example.com/a?b=1&c=2"
    html = DeckConverter(prs).convert().slides[0]["html"]
    assert "<script" not in html and "<img src" not in html
    assert "&lt;script&gt;" in html
    assert "javascript:" not in html
    assert "url(" not in html and "Evil';" not in html
    assert 'href="https://example.com/a?b=1&amp;c=2"' in html


def test_images_over_limit_become_placeholders() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    slide.shapes.add_picture(_png((255, 0, 0)), 0, 0, Inches(1), Inches(1))
    slide.shapes.add_picture(_png((0, 255, 0)), Inches(2), 0, Inches(1), Inches(1))
    out = DeckConverter(prs, Limits(max_images=1)).convert()
    assert len(out.images) == 1
    assert "画像（上限超え）（取り込めませんでした）" in out.slides[0]["html"]
    assert {
        "kind": "image_limit",
        "label": "数・大きさの上限を超えた画像",
        "slides": [1],
    } in out.report()["skipped"]


def test_unrenderable_image_format_becomes_placeholder() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    pic = slide.shapes.add_picture(_png((255, 0, 0)), 0, 0, Inches(1), Inches(1))
    slide.part.related_part(pic._element.blipFill.blip.rEmbed)._content_type = "image/x-emf"
    out = DeckConverter(prs).convert()
    assert out.images == []
    assert "画像（表示できない形式）" in out.slides[0]["html"]


def test_linked_external_image_is_never_fetched() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    pic = slide.shapes.add_picture(_png((0, 0, 255)), 0, 0, Inches(1), Inches(1))
    url = "http://169.254.169.254/latest/meta-data"
    rid = slide.part.relate_to(url, RT_IMAGE, is_external=True)
    blip = pic._element.blipFill.blip
    del blip.attrib[f"{{{R_NS}}}embed"]
    blip.set(f"{{{R_NS}}}link", rid)
    out = DeckConverter(prs).convert()
    assert out.images == []
    assert "169.254" not in out.slides[0]["html"]
    assert "画像（外部リンク）" in out.slides[0]["html"]
    assert any(s["kind"] == "image_linked" for s in out.report()["skipped"])


def test_too_many_elements_are_cut_and_reported() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    for i in range(5):
        slide.shapes.add_shape(MSO_SHAPE.RECTANGLE, Emu(i * 1000), 0, Inches(1), Inches(1))
    out = DeckConverter(prs, Limits(max_elements_per_slide=3)).convert()
    assert out.slides[0]["html"].count("background-color") == 3
    assert any(s["kind"] == "element_limit" for s in out.report()["skipped"])


def test_table_cells_count_toward_element_limit() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    slide.shapes.add_table(10, 10, 0, 0, Inches(6), Inches(3))
    out = DeckConverter(prs, Limits(max_elements_per_slide=50)).convert()
    assert "<table" not in out.slides[0]["html"]
    assert any(s["kind"] == "element_limit" for s in out.report()["skipped"])


def test_output_over_html_budget_is_rejected(
    client: TestClient, monkeypatch: pytest.MonkeyPatch
) -> None:
    import ingestion_worker.pptx_import_convert as conv

    prs = _wide()
    for _ in range(3):
        slide = prs.slides.add_slide(prs.slide_layouts[6])
        slide.shapes.add_textbox(0, 0, Inches(2), Inches(1)).text = "x" * 200
    with pytest.raises(conv.OutputTooLargeError):
        DeckConverter(prs, Limits(max_html_chars=500)).convert()

    # 経路では 422 too_large に正規化される（膨らむ前に打ち切る）。
    monkeypatch.setattr(conv, "Limits", lambda: Limits(max_html_chars=500))
    buf = io.BytesIO()
    prs.save(buf)
    res = client.post(
        "/import/pptx",
        json={"tenant_id": "t", "file_name": "a.pptx", "data_base64": _b64(buf.getvalue())},
    )
    assert res.status_code == 422
    assert res.json()["detail"]["error"] == "too_large"


def test_malformed_numbers_fall_back_to_defaults() -> None:
    prs = _wide()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    box = slide.shapes.add_textbox(0, 0, Inches(2), Inches(1))
    box.text = "数字の壊れた属性"
    body = box.text_frame._txBody.find(f"{{{A_NS}}}bodyPr")
    body.set("lIns", "--5")
    run = box.text_frame.paragraphs[0].runs[0]._r
    run.get_or_add_rPr().set("sz", "²")
    out = DeckConverter(prs).convert()
    assert "数字の壊れた属性" in out.slides[0]["html"]


def test_broken_input_is_422(client: TestClient) -> None:
    resp = _post(client, b"not a zip")
    assert resp.status_code == 422
    assert resp.json()["detail"]["error"] == "invalid_pptx"

    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as zf:
        zf.writestr("hello.txt", "zip だが pptx ではない")
    resp = _post(client, buf.getvalue())
    assert resp.status_code == 422
    assert resp.json()["detail"]["error"] == "invalid_pptx"

    resp = client.post(
        "/import/pptx",
        json={"tenant_id": "a-corp", "file_name": "x.pptx", "data_base64": "!!!"},
    )
    assert resp.status_code == 422
    assert resp.json()["detail"]["error"] == "invalid_base64"


def test_zip_bomb_and_too_many_entries_are_rejected_before_open(client: TestClient) -> None:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("ppt/slides/slide1.xml", b"\0" * (8 * 1024 * 1024))
    resp = _post(client, buf.getvalue())
    assert resp.status_code == 422
    assert resp.json()["detail"]["error"] == "too_large"

    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as zf:
        for i in range(pptx_import.MAX_ZIP_ENTRIES + 1):
            zf.writestr(f"x/{i}", b"")
    resp = _post(client, buf.getvalue())
    assert resp.status_code == 422
    assert resp.json()["detail"]["error"] == "too_large"


def test_over_size_limit_is_422(client: TestClient, monkeypatch: pytest.MonkeyPatch) -> None:
    from ingestion_worker.settings import get_settings

    monkeypatch.setenv("MAX_IMPORT_BYTES", "100")
    get_settings.cache_clear()
    resp = _post(client, _sample_deck())
    assert resp.status_code == 422
    assert resp.json()["detail"]["error"] == "too_large"


def test_busy_returns_503_without_waiting(client: TestClient) -> None:
    held = [pptx_import._slots.acquire(blocking=False) for _ in range(2)]
    try:
        assert all(held)
        resp = _post(client, _sample_deck())
        assert resp.status_code == 503
    finally:
        for _ in held:
            pptx_import._slots.release()


def test_missing_worker_token_is_401(client: TestClient) -> None:
    resp = client.post(
        "/import/pptx",
        headers={"Authorization": ""},
        json={"tenant_id": "a-corp", "file_name": "x.pptx", "data_base64": _b64(_sample_deck())},
    )
    assert resp.status_code == 401
