"""見本の pptx を読み、枠に入れる口（/pptx/template/*）のテスト。"""

import base64
import copy
import io
import random
import re
import zipfile
import zlib

import pytest
from lxml import etree
from PIL import Image, ImageChops, ImageCms, ImageOps
from PIL.PngImagePlugin import PngInfo
from pptx import Presentation
from pptx.enum.shapes import MSO_SHAPE
from pptx.opc.constants import RELATIONSHIP_TYPE as RT
from pptx.opc.package import Part
from pptx.opc.packuri import PackURI
from pptx.oxml import parse_xml
from pptx.oxml.ns import nsdecls
from pptx.util import Emu, Mm, Pt
from pptx_samples import (
    PAPERS,
    add_master,
    b64,
    box,
    describe,
    png,
    repack,
    save,
    section_list,
    template,
)

from ingestion_worker.pptx_template import images, marks, measure, routes
from ingestion_worker.settings import get_settings

ROWS = [["10:00", "受付"], ["10:30", "体験"], ["11:30", "交流"], ["12:00", "片付け"]]


def read(client, data: bytes) -> dict:
    r = client.post("/pptx/template/read", json={"tenant_id": "t1", "data_base64": b64(data)})
    assert r.status_code == 200, r.text
    return r.json()


def content(**changes) -> dict:
    base = {
        "page": 1,
        "texts": [{"slot": "lead", "text": "はじめての方も歓迎します。"}],
        "tables": [{"slot": "timetable", "columns": ["開始", "内容"], "rows": ROWS}],
        "values": [{"name": "回数", "value": "4"}],
        "output": True,
    }
    return {**base, **changes}


def fill(client, data: bytes, **changes) -> dict:
    r = client.post(
        "/pptx/template/fill",
        json={"tenant_id": "t1", "data_base64": b64(data), **content(**changes)},
    )
    assert r.status_code == 200, r.text
    return r.json()


def made(result: dict):
    assert result["problems"] == []
    data = base64.b64decode(result["data_base64"])
    return data, Presentation(io.BytesIO(data))


def refused(client, data: bytes) -> dict:
    """読む口と作る口のどちらも、同じ理由で断ること。"""
    out = []
    for path, extra in (("read", {}), ("fill", content())):
        body = {"tenant_id": "t1", "data_base64": b64(data), **extra}
        r = client.post(f"/pptx/template/{path}", json=body)
        assert r.status_code == 422, r.text
        out.append(r.json()["detail"])
    assert out[0] == out[1]
    return out[0]


def shapes_of(slide) -> dict:
    return {s.name: s for s in slide.shapes}


@pytest.mark.parametrize("paper", PAPERS)
def test_every_paper_goes_through_the_same_code(client, paper):
    """紙の大きさ・枠の名前・題材を変えても、同じコードで読めて作れる。"""
    names = {"lead": "はじめに", "table": "価格", "picture": "商品", "value": "種類の数"}
    for args in ({}, names):
        data = save(template(paper, **args))
        info = read(client, data)
        width, height = PAPERS[paper]
        assert (info["width_mm"], info["height_mm"]) == (round(width), round(height))
        page = info["pages"][0]
        assert page["usage"] == "催しの案内に使うページ"
        assert page["problems"] == []
        kinds = {s["kind"]: s for s in page["slots"]}
        assert kinds["text"]["max_chars"] > 20
        assert kinds["table"]["columns"] == ["開始", "内容"]
        assert kinds["table"]["max_rows"] >= 4
        name = args.get("value", "回数")
        assert page["values"] == [{"name": name, "used_in": f"全{{{{{name}}}}}回"}]
        result = fill(
            client,
            data,
            texts=[{"slot": args.get("lead", "lead"), "text": "短い文です。"}],
            tables=[{"slot": args.get("table", "timetable"), "columns": ["a", "b"], "rows": ROWS}],
            values=[{"name": args.get("value", "回数"), "value": "12"}],
        )
        _, prs = made(result)
        shapes = shapes_of(prs.slides[0])
        assert shapes[f"文:{args.get('lead', 'lead')}"].text_frame.text == "短い文です。"
        assert shapes["回数の札"].text_frame.text == "全12回"


def test_filled_file_keeps_the_look_and_stays_editable(client):
    before = template()
    data, prs = made(fill(client, save(before)))
    old, new = shapes_of(before.slides[0]), shapes_of(prs.slides[0])
    assert list(old) == list(new)
    for name in old:  # 位置と大きさ（表は高さも）は見本のまま
        a, b = old[name], new[name]
        assert (a.left, a.top, a.width, a.height) == (b.left, b.top, b.width, b.height), name
    assert etree.tostring(old["題"]._element) == etree.tostring(new["題"]._element)
    run = new["文:lead"].text_frame.paragraphs[0].runs[0]
    assert run.font.size == Pt(14)
    assert str(run.font.color.rgb) == "225588"
    table = new["表:timetable"].table
    cells = [[c.text for c in row.cells] for row in table.rows]
    assert cells == [["開始", "内容"], *ROWS]
    assert table.cell(4, 1).text_frame.paragraphs[0].runs[0].font.size == Pt(12)
    assert sum(r.height for r in table.rows) <= old["表:timetable"].height
    assert old["表:timetable"].table.rows[0].height == table.rows[0].height
    assert len(zipfile.ZipFile(io.BytesIO(data)).namelist()) > 5


def test_leftovers_of_the_template_are_gone(client):
    prs = template()
    section_list(prs)
    slide = prs.slides[0]
    slide._element.set("show", "0")
    # 使わないページへ飛ぶリンク
    shapes_of(slide)["題"].click_action.target_slide = prs.slides[1]
    data = repack(
        save(prs),
        change={
            "_rels/.rels": lambda b: b.replace(
                b"</Relationships>",
                b'<Relationship Id="rIdT" Target="docProps/thumb.jpeg" Type="http://schemas.'
                b'openxmlformats.org/package/2006/relationships/metadata/thumbnail"/></Relationships>',
            )
        },
        add={"docProps/thumb.jpeg": b"\xff\xd8thumb"},
    )
    out, result = made(fill(client, data))
    assert len(result.slides) == 1
    names = zipfile.ZipFile(io.BytesIO(out)).namelist()
    for word in ("notes", "thumb", "app.xml", "slide2", "customXml", "comment"):
        assert not [n for n in names if word in n], word
    everything = b"".join(zipfile.ZipFile(io.BytesIO(out)).read(n) for n in names)
    for text in (
        "見本の作り手",
        "使わないページの秘密の文",
        "催しの案内に使うページ",
        "書き出しの文",
        "{{",
    ):
        assert text.encode() not in everything, text
    assert b"sectionLst" not in everything
    assert b'show="0"' not in everything
    assert len([n for n in names if "/media/" in n]) == 1  # 使ったページの絵だけ


def test_all_problems_come_back_at_once_and_no_file_is_made(client):
    data = save(template())
    result = fill(
        client,
        data,
        texts=[{"slot": "lead", "text": "とても長い文。" * 60}, {"slot": "nothing", "text": "a"}],
        tables=[{"slot": "timetable", "columns": ["開始", "内容"], "rows": []}],
        values=[],
    )
    found = {p["code"]: p for p in result["problems"]}
    assert set(found) == {"overflow", "unknown_slot", "no_rows", "missing_value"}
    assert found["overflow"]["now_chars"] == 420
    assert 0 < found["overflow"]["max_chars"] < 420
    assert result["data_base64"] is None
    missing = fill(client, data, texts=[], tables=[])
    assert [p["slot"] for p in missing["problems"]] == ["lead", "timetable"]


def test_overflow_numbers_tell_exactly_how_much_to_cut(client):
    data = save(template())
    text = "あいうえお、かきくけこ。" * 20
    limit = fill(client, data, texts=[{"slot": "lead", "text": text}])["problems"][0]["max_chars"]
    for length, ok in ((limit, True), (limit + 1, False)):
        result = fill(client, data, texts=[{"slot": "lead", "text": text[:length]}])
        assert (result["problems"] == []) is ok
    capacity = read(client, data)["pages"][0]["slots"][0]["max_chars"]
    assert made(fill(client, data, texts=[{"slot": "lead", "text": "あ" * capacity}]))


def test_table_problems_name_the_rows_and_columns(client):
    data = save(template())
    many = [[f"{i}時", "内容"] for i in range(30)]
    result = fill(client, data, tables=[{"slot": "timetable", "columns": ["a", "b"], "rows": many}])
    problem = result["problems"][0]
    assert (problem["code"], problem["now_rows"]) == ("table_overflow", 30)
    kept = many[: problem["max_rows"]]
    ok = fill(client, data, tables=[{"slot": "timetable", "columns": ["a", "b"], "rows": kept}])
    made(ok)
    assert ok["tables"][0]["columns"] == ["開始", "内容"]  # 返す列の名前は、見本の見出し
    wide = [["1", "2", "3"]]
    result = fill(
        client, data, tables=[{"slot": "timetable", "columns": ["a", "b", "c"], "rows": wide}]
    )
    assert result["problems"][0]["code"] == "column_count"
    long = [["10:00", "とても長い内容" * 40]]
    result = fill(
        client, data, tables=[{"slot": "timetable", "columns": ["a", "内容"], "rows": long}]
    )
    assert "「内容」" in result["problems"][0]["message"]


def test_a_character_wider_than_its_frame_is_refused(client):
    """1 文字より狭い枠では、高さが足りていても「入る」と言わない。"""
    prs = template()
    shapes_of(prs.slides[0])["文:lead"].width = Mm(7)  # 余白を引くと、14pt の 1 文字より狭い
    result = fill(client, save(prs), texts=[{"slot": "lead", "text": "あ"}])
    assert [p["code"] for p in result["problems"]] == ["overflow"]
    assert result["problems"][0]["max_chars"] == 0
    assert not result.get("data_base64")

    prs = template()
    table = shapes_of(prs.slides[0])["表:timetable"].table
    table.columns[0].width = Mm(6)
    rows = [["あ", "はじまり"]]
    result = fill(
        client, save(prs), tables=[{"slot": "timetable", "columns": ["a", "b"], "rows": rows}]
    )
    assert [p["code"] for p in result["problems"]] == ["narrow_column"]
    assert not result.get("data_base64")


def test_indent_counts_when_the_frame_does_not_wrap():
    line = measure.Paragraph(measure.glyphs("案内", 10.0), indent_first=10.0)
    assert not measure.fits([line], measure.Box(25, 80, wraps=False), measure.LINE_HIGH, 1.0)
    assert measure.fits([line], measure.Box(30, 80, wraps=False), measure.LINE_HIGH, 1.0)


def test_one_character_per_line_is_allowed_when_it_fits():
    """縦に 1 文字ずつ並ぶ細い枠は、幅に収まるなら断らない。"""
    column = [measure.Paragraph(measure.glyphs("案内", 18.0))]
    assert measure.fits(column, measure.Box(18.5, 80), measure.LINE_HIGH, 0.9)
    assert not measure.fits(column, measure.Box(5, 200), measure.LINE_HIGH, 0.9)


def test_long_value_reports_its_limit(client):
    data = save(template())
    result = fill(client, data, values=[{"name": "回数", "value": "九" * 300}])
    problem = result["problems"][0]
    assert (problem["code"], problem["now_chars"]) == ("value_overflow", 300)
    made(fill(client, data, values=[{"name": "回数", "value": "九" * problem["max_chars"]}]))


@pytest.mark.parametrize(
    "text",
    [
        "1行目\n\n3行目",
        "a\x00b\x0bc\ufffe",
        "<b>&amp;\"'</b> ]]>",
        "🎉家族👨‍👩‍👧と",
        "\u202eabc\u2066",
        "a" * 80,
    ],
)
def test_awkward_text_still_makes_an_openable_file(client, text):
    data = save(template())
    result = fill(
        client,
        data,
        texts=[{"slot": "lead", "text": text}],
        values=[{"name": "回数", "value": text[:3] + "回"}],
        tables=[{"slot": "timetable", "columns": ["a", "b"], "rows": [[text[:4], "x"]]}],
    )
    _, prs = made(result)
    # 返した「整えた中身」と、ファイルの中身が同じ。
    assert shapes_of(prs.slides[0])["文:lead"].text_frame.text == result["texts"][0]["text"]
    assert not set(result["texts"][0]["text"]) & set("\x00\x0b\ufffe\u202e\u2066")


def test_unused_values_are_not_part_of_the_result(client):
    values = [{"name": "回数", "value": "4"}, {"name": "定員", "value": "30"}]
    result = fill(client, save(template()), values=values)
    # 使った値だけが、入れた後の文と一緒に返る。
    assert result["values"] == [{"name": "回数", "value": "4", "shown": ["全4回"]}]
    assert "定員" in result["notes"][0]


def test_empty_text_and_braces_are_refused(client):
    data = save(template())
    for text, code in (("\u200b\n ", "empty"), ("全{{回数}}回", "value_in_text")):
        result = fill(client, data, texts=[{"slot": "lead", "text": text}])
        assert [p["code"] for p in result["problems"]] == [code]
    result = fill(client, data, values=[{"name": "回数", "value": "{{x}}"}])
    assert result["problems"][0]["code"] == "bad_value"
    twice = [{"name": "回数", "value": "1"}, {"name": "回数", "value": "2"}]
    assert fill(client, data, values=twice)["problems"][0]["code"] == "duplicate_value"


def test_picture_keeps_its_ratio_inside_the_frame(client):
    data = save(template())
    picture = {"slot": "picture", "data_base64": b64(png(400, 100)), "alt": "長い説明" * 200}
    result = fill(client, data, pictures=[picture])
    out, prs = made(result)
    pic = shapes_of(prs.slides[0])["絵:picture"]
    assert abs(pic.width / pic.height - 4) < 0.01
    assert pic.width == Mm(40)
    assert abs((pic.top + pic.height // 2) - Mm(85)) < Emu(10)
    alt = pic._element.xpath(".//p:cNvPr")[0].get("descr")
    assert len(alt) == 200 and alt.endswith("…")
    assert pic.image.blob == png(400, 100)
    media = [n for n in zipfile.ZipFile(io.BytesIO(out)).namelist() if "/media/" in n]
    assert len(media) == 1  # 元の絵は残らない


@pytest.mark.parametrize("blob", [b"not an image", b"GIF89a" + b"\0" * 20])
def test_bad_picture_does_not_fail_the_page(client, blob):
    data = save(template())
    result = fill(client, data, pictures=[{"slot": "picture", "data_base64": b64(blob)}])
    _, prs = made(result)
    assert "見本の絵のまま" in result["notes"][0]
    assert shapes_of(prs.slides[0])["絵:picture"].image.blob == png(60, 60, "green")
    assert "見本の絵のまま" in fill(client, data)["notes"][0]


def test_dry_run_returns_no_file(client):
    result = fill(client, save(template()), output=False)
    assert result["problems"] == []
    assert result["data_base64"] is None


def test_template_mistakes_are_told_in_words(client):
    prs = template()
    slide = prs.slides[0]
    shapes = slide.shapes
    box(shapes, "文:lead", "同じ名前", 120, 10, 30, 10)
    box(shapes, "文:out", "外", 200, 10, 60, 10)
    box(shapes, "文:nodesc", "説明なし", 10, 120, 60, 10, description=None)
    box(shapes, "文:small", "見本の字が多すぎて入りません" * 5, 10, 135, 30, 8)
    mixed = box(shapes, "文:mixed", "前", 10, 150, 60, 10)
    mixed.text_frame.paragraphs[0].add_run().text = "後ろ"
    box(shapes, "絵:text", "絵ではない", 10, 165, 60, 10)
    split = box(shapes, "札", "{{名", 10, 180, 60, 10)
    split.text_frame.paragraphs[0].add_run().text = "前}}"
    box(shapes, "札2", "{{閉じない", 10, 195, 60, 10)
    problems = read(client, save(prs))["pages"][0]["problems"]
    codes = {p["code"]: p["blocking"] for p in problems}
    assert codes == {
        "duplicate_name": True,
        "outside_page": False,
        "no_description": False,
        "sample_overflow": False,
        "mixed_format": True,
        "not_a_picture": True,
        "split_value": True,
        "broken_value": True,
    }
    result = fill(client, save(prs))
    assert {p["code"] for p in result["problems"]} == {"template_error"}
    # 別のページの誤りは、このページを止めない。
    ok = fill(
        client, save(prs), page=2, texts=[{"slot": "other", "text": "a"}], tables=[], values=[]
    )
    assert ok["problems"] == []


def test_stacked_outline_in_a_group_gets_the_same_text(client):
    prs = template()
    group = prs.slides[0].shapes.add_group_shape()
    for size in (0, 0.5):
        box(group.shapes, "文:catch", "飾りの文", 20 + size, 120, 80, 12, 20)
    # グループを半分に縮める（字の大きさは変わらない）。
    group.width, group.height = group.width // 2, group.height
    data = save(prs)
    page = read(client, data)["pages"][0]
    assert page["problems"] == []
    slot = next(s for s in page["slots"] if s["name"] == "catch")
    assert 2 <= slot["max_chars"] <= 5
    lead = {"slot": "lead", "text": "文"}
    _, out = made(fill(client, data, texts=[lead, {"slot": "catch", "text": "集合"}]))
    inner = next(s for s in out.slides[0].shapes if s.shape_type == 6).shapes
    assert [s.text_frame.text for s in inner] == ["集合", "集合"]


def test_value_split_by_the_editor_is_joined(client):
    """校正などで内部だけ分かれた {{名前}} は、書式が同じならつないで扱う。"""
    prs = template()
    label = shapes_of(prs.slides[0])["回数の札"]
    p = label.text_frame.paragraphs[0]
    run = p.runs[0]
    run.text = "全{{回"
    for text in ("数", "}}回"):
        extra = copy.deepcopy(run._r)
        extra.text = text
        extra.get_or_add_rPr().set("lang", "ja-JP")
        p._p.append(extra)
    data = save(prs)
    assert read(client, data)["pages"][0]["values"] == [{"name": "回数", "used_in": "全{{回数}}回"}]
    _, out = made(fill(client, data))
    assert shapes_of(out.slides[0])["回数の札"].text_frame.text == "全4回"


def test_value_on_the_master_is_reported(client):
    prs = template()
    tree = prs.slides[0].slide_layout.shapes._spTree
    tree.append(
        parse_xml(
            f'<p:sp {nsdecls("p", "a")}><p:nvSpPr><p:cNvPr id="99" name="x"/><p:cNvSpPr/><p:nvPr/>'
            "</p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:r><a:t>{{会社}}</a:t></a:r></a:p>"
            "</p:txBody></p:sp>"
        )
    )
    codes = [p["code"] for p in read(client, save(prs))["pages"][0]["problems"]]
    assert codes == ["unreachable_value"]


def test_dangerous_packages_are_refused(client):
    data = save(template())
    types = "[Content_Types].xml"
    rels = "ppt/slides/_rels/slide1.xml.rels"

    def link(kind: str, target: str):
        extra = (
            f'<Relationship Id="rIdX" TargetMode="External" Target="{target}" Type="http://'
            f'schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}"/></Relationships>'
        )
        return lambda b: b.replace(b"</Relationships>", extra.encode())

    macro = lambda b: b.replace(b"presentation.main+xml", b"x").replace(  # noqa: E731
        b"openxmlformats-officedocument.presentationml.x",
        b"ms-powerpoint.presentation.macroEnabled.main+xml",
    )
    entity = b'<?xml version="1.0"?><!DOCTYPE a [<!ENTITY b "c">]><a>&b;</a>'
    cases = {
        "macro": [repack(data, {types: macro}), repack(data, add={"ppt/vbaProject.bin": b"x"})],
        "embedded": [repack(data, add={"ppt/embeddings/oleObject1.bin": b"x"})],
        "external": [
            repack(data, {rels: link("image", "http://example.com/a.png")}),
            repack(data, {rels: link("hyperlink", "file:///etc/passwd")}),
        ],
        "broken": [
            repack(data, add={"ppt/x.xml": entity}),
            repack(data, add={"ppt/y.xml": entity.decode().encode("utf-16")}),
            repack(data, {"ppt/slides/slide1.xml": lambda b: b[: len(b) // 2]}),
        ],
        "too_large": [repack(data, add={"ppt/big.xml": b" " * (21 * 1024 * 1024)})],
        "not_pptx": [
            b"PK\x03\x04 broken",
            b"plain text",
            repack(data, {types: lambda b: b.replace(b"presentation.main", b"slideshow.main")}),
        ],
    }
    for code, blobs in cases.items():
        for i, blob in enumerate(blobs):
            assert refused(client, blob)["error"] == code, (code, i)
    # ふつうのリンクは通す。
    made(fill(client, repack(data, {rels: link("hyperlink", "https://example.com/")})))


def test_animation_of_a_filled_shape_is_removed(client):
    for name, kept in (("文:lead", False), ("題", True)):
        prs = template()
        slide = prs.slides[0]
        spid = shapes_of(slide)[name].shape_id
        slide._element.append(
            parse_xml(
                f'<p:timing {nsdecls("p")}><p:bldLst><p:bldP spid="{spid}" grpId="0"/>'
                "</p:bldLst></p:timing>"
            )
        )
        _, out = made(fill(client, save(prs)))
        assert (out.slides[0]._element.find(".//{*}timing") is not None) is kept


def test_placeholder_slots_inherit_their_size(client):
    prs = Presentation()
    slide = prs.slides.add_slide(prs.slide_layouts[1])
    for shape, name in zip(slide.placeholders, ("title", "body"), strict=True):
        shape.name = f"文:{name}"
        shape.text_frame.text = "見本"
        describe(shape, "説明")
    slots = {s["name"]: s["max_chars"] for s in read(client, save(prs))["pages"][0]["slots"]}
    # 題は 44pt、本文は 32pt（マスターの指定）。本文の方が広く、字も小さい。
    assert 10 <= slots["title"] <= 40 < slots["body"] < 200


def test_missing_page_and_shrunk_text(client):
    data = save(template())
    assert fill(client, data, page=9)["problems"][0]["code"] == "no_page"
    prs = template()
    body = shapes_of(prs.slides[0])["文:lead"].text_frame._txBody
    pr = body.bodyPr
    for child in list(pr):
        pr.remove(child)
    pr.append(parse_xml(f'<a:normAutofit {nsdecls("a")} fontScale="62500"/>'))
    codes = [p["code"] for p in read(client, save(prs))["pages"][0]["problems"]]
    assert codes == ["shrunk"]


# --- 本物の PowerPoint が書く形と、時間のかかる入力 ---

R = 'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"'
MC = 'xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"'
OFFICE = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"


def wrap(element) -> None:
    """要素を mc:AlternateContent（新しい形と、古い版向けの写し）で包む。"""
    parent, at = element.getparent(), element.getparent().index(element)
    outer = etree.fromstring(
        f"<mc:AlternateContent {MC}><mc:Choice Requires='p14'/><mc:Fallback/></mc:AlternateContent>"
    )
    outer[0].append(copy.deepcopy(element))
    outer[1].append(element)
    parent.insert(at, outer)


def parts(data: bytes) -> dict[str, bytes]:
    archive = zipfile.ZipFile(io.BytesIO(data))
    return {n: archive.read(n) for n in archive.namelist()}


def assert_no_dangling(files: dict[str, bytes]) -> None:
    """どの部品も、自分の関係の一覧に無い番号を指していない。"""
    for name, blob in files.items():
        if not name.endswith(".xml") or not name.startswith("ppt/"):
            continue
        folder, _, base = name.rpartition("/")
        rels = files.get(f"{folder}/_rels/{base}.rels", b"")
        known = set(re.findall(rb'Id="([^"]+)"', rels))
        used = set(re.findall(rb'r:(?:id|embed|link|pict)="([^"]+)"', blob))
        assert used <= known, (name, used - known)


def test_value_in_the_sample_row_is_ignored(client):
    prs = template()
    shapes_of(prs.slides[0])["表:timetable"].table.cell(1, 0).text_frame.paragraphs[0].runs[
        0
    ].text = "{{時刻}}"
    data = save(prs)
    assert read(client, data)["pages"][0]["values"] == [{"name": "回数", "used_in": "全{{回数}}回"}]
    made(fill(client, data))


def test_value_inside_a_field_is_reported(client):
    prs = template()
    p = shapes_of(prs.slides[0])["題"].text_frame.paragraphs[0]._p
    p.append(
        parse_xml(
            f'<a:fld {nsdecls("a")} id="{{0}}" type="slidenum"><a:t>{{{{日付}}}}</a:t></a:fld>'
        )
    )
    codes = [p["code"] for p in read(client, save(prs))["pages"][0]["problems"]]
    assert codes == ["broken_value"]


def test_comments_and_links_from_the_layout_leave_nothing(client):
    prs = template()
    slide = prs.slides[0]
    comments = Part(
        PackURI("/ppt/comments/c1.xml"), "application/xml", prs.part.package, b"<c>secret</c>"
    )
    rid = slide.part.relate_to(
        comments, "http://schemas.microsoft.com/office/2018/10/relationships/comments"
    )
    slide._element.append(
        parse_xml(
            f'<p:extLst {nsdecls("p")} {R}><p:ext uri="{{6950BFC3-D8DA-4A85-94F7-54DA5524770B}}">'
            f'<p188:commentRel xmlns:p188="http://schemas.microsoft.com/office/powerpoint/2018/8/main" r:id="{rid}"/>'  # noqa: E501
            "</p:ext></p:extLst>"
        )
    )
    # レイアウトに置いた「使わないページへ飛ぶボタン」と、マスターに付いたタグ
    layout, master = slide.slide_layout, slide.slide_layout.slide_master
    jump = layout.part.relate_to(prs.slides[1].part, f"{OFFICE}/slide")
    layout.shapes._spTree.append(
        parse_xml(
            f'<p:sp {nsdecls("p", "a")} {R}><p:nvSpPr><p:cNvPr id="90" name="b"><a:hlinkClick r:id="{jump}" '  # noqa: E501
            'action="ppaction://hlinksldjump"/></p:cNvPr><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/></p:sp>'
        )
    )
    tags = Part(
        PackURI("/ppt/tags/tag1.xml"), "application/xml", prs.part.package, b"<t>secret</t>"
    )
    tag = master.part.relate_to(tags, f"{OFFICE}/tags")
    master._element.find(".//{*}cSld").append(
        parse_xml(f'<p:custDataLst {nsdecls("p")} {R}><p:tags r:id="{tag}"/></p:custDataLst>')
    )
    out, _ = made(fill(client, save(prs)))
    files = parts(out)
    assert not [n for n in files if "slide2" in n or "tag" in n or "comment" in n]
    assert "使わないページの秘密の文".encode() not in b"".join(files.values())
    assert_no_dangling(files)


@pytest.mark.parametrize("kind,share", [("DIAMOND", 0.25), ("RIGHT_ARROW", 0.35), ("CLOUD", 0.25)])
def test_shapes_with_less_room_hold_less_text(client, kind, share):
    def capacity(shape_kind) -> tuple[int, list[str]]:
        prs = Presentation()
        slide = prs.slides.add_slide(prs.slide_layouts[6])
        shape = slide.shapes.add_shape(shape_kind, Mm(10), Mm(10), Mm(120), Mm(80))
        shape.name = "文:x"
        describe(shape, "説明")
        shape.text_frame.text = "見本"
        page = read(client, save(prs))["pages"][0]
        return page["slots"][0]["max_chars"], [p["code"] for p in page["problems"]]

    whole, _ = capacity(MSO_SHAPE.RECTANGLE)
    less, problems = capacity(getattr(MSO_SHAPE, kind))
    assert 0 < less <= whole * share
    assert problems == (["unknown_area"] if kind == "CLOUD" else [])


def test_phone_photo_in_a_multi_picture_file(client):
    out = io.BytesIO()
    frames = [Image.new("RGB", (80, 40), c) for c in ("red", "blue")]
    frames[0].save(out, "MPO", save_all=True, append_images=frames[1:])
    picture = {"slot": "picture", "data_base64": b64(out.getvalue())}
    _, prs = made(fill(client, save(template()), pictures=[picture]))
    assert shapes_of(prs.slides[0])["絵:picture"].image.content_type == "image/jpeg"


def photo(kind: str, orientation: int = 1) -> bytes:
    """撮った人・場所・縮小画像・コメントの付いた写真。"""
    image = Image.new("RGB", (80, 40), "red")
    image.putpixel((0, 0), (0, 0, 255))
    exif = Image.Exif()
    exif[0x013B] = "SECRET-artist"
    exif[0x0112] = orientation
    exif.get_ifd(0x8825)[1] = "SECRET-gps"
    out = io.BytesIO()
    if kind == "PNG":
        info = PngInfo()
        info.add_text("Author", "SECRET-text")
        info.add_itxt("XML:com.adobe.xmp", "SECRET-xmp")
        image.save(out, "PNG", pnginfo=info, exif=exif, dpi=(300, 300))
    else:
        image.save(out, "JPEG", exif=exif, comment="SECRET-comment", dpi=(300, 300))
    return out.getvalue() + b"SECRET-trailer"


@pytest.mark.parametrize("kind", ["JPEG", "PNG"])
@pytest.mark.parametrize("orientation", [1, 6])
def test_pictures_carry_no_personal_information(client, kind, orientation):
    """差し替えた絵にも、見本から残る絵にも、撮った人や場所の情報が残らない。"""
    data = photo(kind, orientation)
    assert data.count(b"SECRET") >= 4
    prs = template()
    left = prs.slides[0].shapes.add_picture(io.BytesIO(data), Mm(120), Mm(110), Mm(40), Mm(20))
    left.name = "飾り"
    prs.slide_layouts[6].part.get_or_add_image_part(io.BytesIO(data))
    picture = {"slot": "picture", "data_base64": b64(data)}
    out, done = made(fill(client, save(prs), pictures=[picture]))
    for name, blob in parts(out).items():
        assert b"SECRET" not in blob, name
    shapes = shapes_of(done.slides[0])
    with Image.open(io.BytesIO(data)) as before:
        before.load()
        # 見本の絵は、画素・解像度・向きの印がそのまま。
        with Image.open(io.BytesIO(shapes["飾り"].image.blob)) as after:
            assert after.tobytes() == before.tobytes()
            assert after.info["dpi"] == pytest.approx(before.info["dpi"], abs=0.1)
            assert after.getexif().get(0x0112, 1) == orientation
    with Image.open(io.BytesIO(shapes["絵:picture"].image.blob)) as placed:
        assert placed.size == ((80, 40) if orientation == 1 else (40, 80))


def _wide_profile() -> bytes:
    """sRGB と違う色になる ICC プロファイル（赤と緑の元の値を入れ替える）。"""
    raw = bytearray(ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes())
    at = {bytes(raw[132 + 12 * i : 136 + 12 * i]): 132 + 12 * i for i in range(raw[131])}
    red, green = at[b"rXYZ"], at[b"gXYZ"]
    raw[red + 4 : red + 12], raw[green + 4 : green + 12] = (
        raw[green + 4 : green + 12],
        raw[red + 4 : red + 12],
    )
    return bytes(raw)


def _seen(blob: bytes) -> Image.Image:
    """向きと ICC を当てた後の、人に見える絵（sRGB）。"""
    with Image.open(io.BytesIO(blob)) as image:
        image.load()
        profile = ImageCms.ImageCmsProfile(io.BytesIO(image.info["icc_profile"]))
        upright = ImageOps.exif_transpose(image)
        return ImageCms.profileToProfile(upright, profile, ImageCms.createProfile("sRGB"))


@pytest.mark.parametrize("kind", ["JPEG", "PNG"])
@pytest.mark.parametrize("orientation", [1, 6])
def test_pictures_look_the_same_in_the_finished_file(client, kind, orientation):
    """向きの印と広い色域を持つ絵が、できたファイルでも同じ向き・同じ色に見える。"""
    image = Image.new("RGB", (80, 40), (200, 40, 40))
    image.paste((40, 60, 200), (0, 0, 40, 40))
    exif = Image.Exif()
    exif[0x0112] = orientation
    out = io.BytesIO()
    options = {"quality": 100, "subsampling": 0} if kind == "JPEG" else {}
    image.save(out, kind, exif=exif, icc_profile=_wide_profile(), **options)
    data = out.getvalue()
    expected = _seen(data)
    with Image.open(io.BytesIO(data)) as raw:  # この見本では、ICC を落とすと色が変わる
        plain = ImageOps.exif_transpose(raw.convert("RGB"))
    assert max(ImageChops.difference(expected, plain).getextrema()[0]) > 30

    prs = template()
    kept = prs.slides[0].shapes.add_picture(io.BytesIO(data), Mm(120), Mm(110), Mm(40), Mm(20))
    kept.name = "飾り"
    picture = {"slot": "picture", "data_base64": b64(data)}
    _, done = made(fill(client, save(prs), pictures=[picture]))
    shapes = shapes_of(done.slides[0])
    for name in ("飾り", "絵:picture"):
        after = _seen(shapes[name].image.blob)
        assert after.size == expected.size
        # 保存し直した JPEG は色の境目がにじむので、2 つの色の面の真ん中どうしを比べる。
        width, height = after.size
        for at in ((width // 4, height // 4), (width * 3 // 4, height * 3 // 4)):
            pairs = zip(after.getpixel(at), expected.getpixel(at), strict=True)
            assert max(abs(a - b) for a, b in pairs) <= 6, (name, at)


def test_png_gamma_survives_turning(client):
    body = (100_000).to_bytes(4, "big")
    gamma = b"\0\0\0\x04gAMA" + body + zlib.crc32(b"gAMA" + body).to_bytes(4, "big")
    exif = Image.Exif()
    exif[0x0112] = 6
    out = io.BytesIO()
    Image.new("RGB", (80, 40), "red").save(out, "PNG", exif=exif)
    data = out.getvalue()[:33] + gamma + out.getvalue()[33:]
    picture = {"slot": "picture", "data_base64": b64(data)}
    _, done = made(fill(client, save(template()), pictures=[picture]))
    with Image.open(io.BytesIO(shapes_of(done.slides[0])["絵:picture"].image.blob)) as image:
        image.load()
        assert image.size == (40, 80) and image.info["gamma"] == 1.0


def test_marks_in_unused_layouts_are_not_left(client):
    """使わないレイアウト・マスターの {{ }} は、断らずに、できたファイルから落とす。"""
    prs = template()
    layouts = prs.slide_layouts
    names = [layout.name for layout in layouts]
    layouts[0].placeholders[0].text_frame.text = "{{年度}}の報告"
    p = layouts[1].placeholders[0].text_frame.paragraphs[0]
    p.text = "{"
    p.add_run().text = "{担当}}"
    layouts[2].placeholders[0]._element.find(".//{*}cNvPr").set("descr", "{{メモ}}")
    describe(layouts[6].placeholders[0], "{{使っているレイアウトの説明}}")
    data = save(prs)
    assert read(client, data)["pages"][0]["problems"] == []
    out, done = made(fill(client, data))
    kept = [layout.name for layout in done.slide_layouts]
    assert kept == names[3:], "{{ }} の無いレイアウトは残す"
    files = parts(out)
    assert_no_dangling(files)
    for name, blob in files.items():
        if name.endswith((".xml", ".rels")):
            root = etree.fromstring(blob)
            assert "{{" not in "".join(root.itertext()), name
            assert not any("{{" in v for el in root.iter() for v in el.attrib.values()), name


def test_marked_unused_master_is_dropped(client):
    prs = template()
    add_master(prs, "{{会社名}}")
    data = save(prs)
    assert len(Presentation(io.BytesIO(data)).slide_masters) == 2
    out, done = made(fill(client, data))
    assert len(done.slide_masters) == 1
    files = parts(out)
    assert_no_dangling(files)
    assert "会社名".encode() not in b"".join(files.values())


def _chart_on(holder, title: list[str]) -> None:
    """埋め込みの無いグラフ（データは持たない）を付ける。`title` は、書式で分かれた文字列。"""
    runs = "".join(f"<a:r><a:rPr b='{i % 2}'/><a:t>{t}</a:t></a:r>" for i, t in enumerate(title))
    blob = (
        '<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" '
        f"{nsdecls('a')}><c:chart><c:title><c:tx><c:rich><a:bodyPr/><a:p>{runs}</a:p></c:rich>"
        "</c:tx></c:title><c:plotArea/></c:chart></c:chartSpace>"
    ).encode()
    number = len([p for p in holder.part.package.iter_parts() if "/charts/" in p.partname])
    chart = Part(
        PackURI(f"/ppt/charts/chart{number + 1}.xml"),
        "application/vnd.openxmlformats-officedocument.drawingml.chart+xml",
        holder.part.package,
        blob,
    )
    rid = holder.part.relate_to(
        chart, "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart"
    )
    holder.shapes._spTree.append(
        parse_xml(
            f'<p:graphicFrame {nsdecls("p", "a")} {R}><p:nvGraphicFramePr>'
            f'<p:cNvPr id="{900 + number}" name="グラフ"/><p:cNvGraphicFramePr/><p:nvPr/>'
            '</p:nvGraphicFramePr><p:xfrm><a:off x="0" y="0"/><a:ext cx="9" cy="9"/></p:xfrm>'
            '<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart">'
            '<c:chart xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" '
            f'r:id="{rid}"/></a:graphicData></a:graphic></p:graphicFrame>'
        )
    )


@pytest.mark.parametrize("title", [["{{年度}}"], ["{", "{年度}}"]])
def test_marks_in_charts_are_found(client, title):
    """グラフの題の {{ }} も、使うページ・レイアウト・マスターなら断り、使わないものなら落とす。"""
    for pick in (
        lambda prs: prs.slides[0],
        lambda prs: prs.slides[0].slide_layout,
        lambda prs: prs.slide_master,
    ):
        prs = template()
        _chart_on(pick(prs), title)
        data = save(prs)
        problems = read(client, data)["pages"][0]["problems"]
        assert [(p["code"], p["blocking"]) for p in problems] == [("unreachable_value", True)]
        assert fill(client, data, output=False)["problems"][0]["code"] == "template_error"

    prs = template()
    _chart_on(prs.slide_layouts[0], title)
    add_master(prs, "ふつうの文")
    _chart_on(prs.slide_masters[1], title)
    out, done = made(fill(client, save(prs)))
    assert len(done.slide_masters) == 1 and len(done.slide_layouts) == 10
    assert not [name for name in parts(out) if "/charts/" in name]


def test_a_mark_anywhere_else_is_refused_before_approval(client):
    """読むときに見ない所（表のスタイルの名前）の {{ }} も、承認の前の検査で断る。"""
    prs = template()
    styles = prs.part.part_related_by(RT.TABLE_STYLES)
    root = etree.fromstring(styles.blob)
    root.append(parse_xml(f'<a:tblStyle {nsdecls("a")} styleId="{{0}}" styleName="{{{{x}}}}"/>'))
    styles._blob = etree.tostring(root)
    data = save(prs)
    assert read(client, data)["pages"][0]["problems"] == []
    result = fill(client, data, output=False)
    assert [p["code"] for p in result["problems"]] == ["template_error"]
    assert "表のスタイルの名前" in result["problems"][0]["message"]


@pytest.mark.parametrize("where", ["slide", "layout", "master"])
def test_a_mark_in_a_shape_name_is_told_when_reading(client, where):
    """図形の名前に書いた {{ }} は、「見本を確かめて」の時点で、どの図形かを付けて返す。"""
    prs = template()
    slide = prs.slides[0]
    layout = slide.slide_layout
    owner = {"slide": slide, "layout": layout, "master": layout.slide_master}[where]
    shape = owner.shapes[0]
    shape.name = "{{件数}}"
    data = save(prs)
    problems = read(client, data)["pages"][0]["problems"]
    assert [(p["shape"], p["code"], p["blocking"]) for p in problems] == [
        ("{{件数}}", "unreachable_value", True)
    ]
    assert "図形「{{件数}}」の名前" in problems[0]["message"]
    assert fill(client, data, output=False)["problems"][0]["code"] == "template_error"


def test_a_mistake_in_a_shared_layout_is_told_once(client):
    """共有するレイアウトの誤りは 1 回だけ返し、使うページをまとめて示す。どのページも作れない。"""
    prs = template()
    layout = prs.slides[0].slide_layout
    layout.shapes[0].name = "{{件数}}"
    layout.shapes[1].text_frame.text = "{{日付}}"
    for _ in range(2):
        prs.slides.add_slide(layout)
    last = len(prs.slides)
    shapes_of(prs.slides[0])["題"].name = "{{題}}"
    data = save(prs)
    users = [n for n, s in enumerate(prs.slides, 1) if s.slide_layout.part is layout.part]
    pages = read(client, data)["pages"]
    first = pages[users[0] - 1]["problems"]
    assert sorted(p["shape"] for p in first) == ["", "{{件数}}", "{{題}}"]
    together = f"（{'・'.join(map(str, users))} ページに共通）"
    assert [together in p["message"] for p in first if p["shape"] != "{{題}}"] == [True, True]
    assert all(page["problems"] == [] for page in pages[1:])
    refused = fill(client, data, output=False, page=last)["problems"]
    assert {p["code"] for p in refused} == {"template_error"}


def test_a_mark_in_alt_text_is_not_an_error(client):
    """代替テキストはできたファイルから消すので、{{ }} があっても誤りにしない。"""
    prs = template()
    shapes_of(prs.slides[0])["題"]._element.nvSpPr.cNvPr.set("descr", "{{題}}")
    data = save(prs)
    assert read(client, data)["pages"][0]["problems"] == []
    out, _ = made(fill(client, data))
    assert not [n for n, blob in parts(out).items() if b"{{" in blob]


def test_a_shared_chart_is_searched_once(client, monkeypatch):
    """同じレイアウトのグラフは、ページの数だけ調べ直さない。"""
    prs = template()
    layout = prs.slides[0].slide_layout
    _chart_on(layout, "ふつうの題")
    for _ in range(5):
        prs.slides.add_slide(layout)
    searched = []
    real = marks.has_mark
    monkeypatch.setattr(marks, "has_mark", lambda root: searched.append(root.tag) or real(root))
    assert len(read(client, save(prs))["pages"]) == len(prs.slides)
    assert len([tag for tag in searched if tag.endswith("chartSpace")]) == 1


def _xmp(orientation: int) -> str:
    return (
        '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf='
        '"http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:tiff='
        f'"http://ns.adobe.com/tiff/1.0/" tiff:Orientation="{orientation}" '
        'creator="SECRET"/></rdf:RDF></x:xmpmeta>'
    )


@pytest.mark.parametrize("kind", ["JPEG", "PNG"])
def test_orientation_only_in_xmp_is_kept(client, kind):
    """向きが XMP にだけある絵も、XMP を落とした後に同じ向きで見える。"""
    image = Image.new("RGB", (80, 40), "red")
    out = io.BytesIO()
    if kind == "JPEG":
        image.save(out, "JPEG")
        body = b"http://ns.adobe.com/xap/1.0/\0" + _xmp(6).encode()
        data = out.getvalue()
        data = data[:2] + b"\xff\xe1" + (len(body) + 2).to_bytes(2, "big") + body + data[2:]
    else:
        info = PngInfo()
        info.add_itxt("XML:com.adobe.xmp", _xmp(6), zip=True)
        image.save(out, "PNG", pnginfo=info)
        data = out.getvalue()
    prs = template()
    kept = prs.slides[0].shapes.add_picture(io.BytesIO(data), Mm(120), Mm(110), Mm(20), Mm(40))
    kept.name = "飾り"
    picture = {"slot": "picture", "data_base64": b64(data)}
    file, done = made(fill(client, save(prs), pictures=[picture]))
    for name in ("飾り", "絵:picture"):
        blob = shapes_of(done.slides[0])[name].image.blob
        assert b"xmp" not in blob.lower() and b"SECRET" not in blob
        with Image.open(io.BytesIO(blob)) as after:
            assert ImageOps.exif_transpose(after).size == (40, 80), name


def test_padded_jpeg_is_scanned_quickly_enough():
    """区切りに見える並びで埋めた画像も、1 バイトずつは見ない（正規表現の 1 回の検索で進む）。"""
    out = io.BytesIO()
    Image.new("RGB", (8, 8)).save(out, "JPEG")
    blob = out.getvalue()
    padded = blob[:-2] + b"\xff\x00" * 5_000_000 + b"\xff\xd9"
    calls = []

    class Counting:
        def search(self, *args):
            calls.append(args)
            return marker.search(*args)

    marker = images._JPEG_MARKER
    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(images, "_JPEG_MARKER", Counting())
        assert len(images.strip(padded)) >= 10_000_000
    assert len(calls) == 1


def test_colour_profile_survives():
    profile = ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes()
    for kind in ("JPEG", "PNG"):
        out = io.BytesIO()
        Image.new("RGB", (8, 8), "red").save(out, kind, icc_profile=profile)
        with Image.open(io.BytesIO(images.strip(out.getvalue()))) as image:
            image.load()
            assert image.info["icc_profile"] == profile


def test_progressive_and_second_picture():
    out = io.BytesIO()
    frames = [Image.effect_noise((64, 64), 80).convert("RGB") for _ in range(2)]
    frames[0].save(out, "JPEG", progressive=True, restart_marker_blocks=2)
    with Image.open(io.BytesIO(images.strip(out.getvalue()))) as a, Image.open(out) as b:
        assert a.tobytes() == b.tobytes()
    both = io.BytesIO()
    frames[0].save(both, "MPO", save_all=True, append_images=frames[1:])
    assert len(images.strip(both.getvalue())) < len(both.getvalue()) * 0.6
    heads = (b"\xff\xd8\xff", b"\xff\xd8\x00\x00\x00", b"\x89PNG\r\n\x1a\n\0", b"GIF89a", b"")
    for broken in heads:
        assert images.strip(broken) is None


def test_picture_kept_with_its_information_is_reported(client):
    """落とせない形式の見本の画像は、黙って残さずに知らせる。"""
    prs = template()
    gif = io.BytesIO()
    Image.new("P", (8, 8)).save(gif, "GIF", comment=b"someone")
    gif.seek(0)
    prs.slides[0].shapes.add_picture(gif, Mm(120), Mm(110))
    notes = fill(client, save(prs), output=False)["notes"]
    assert any("GIF" in n and "消せていません" in n for n in notes)


def test_slot_wrapped_by_powerpoint_is_reported(client):
    prs = template()
    wrap(shapes_of(prs.slides[0])["文:lead"]._element)
    problems = read(client, save(prs))["pages"][0]["problems"]
    assert [(p["code"], p["blocking"]) for p in problems] == [("unsupported_shape", True)]


def test_replaced_picture_and_links_are_not_left_behind(client):
    prs = template()
    slide = prs.slides[0]
    pic = shapes_of(slide)["絵:picture"]
    describe(pic, "長い使い方" * 200)
    photo = Part(
        PackURI("/ppt/media/hdphoto1.wdp"), "image/vnd.ms-photo", prs.part.package, b"original"
    )
    rid = slide.part.relate_to(
        photo, "http://schemas.microsoft.com/office/2007/relationships/hdphoto"
    )
    pic._element.find(".//{*}blip").append(
        parse_xml(
            f'<a:extLst {nsdecls("a")} {R}><a:ext uri="{{BEBA8EAE-BF5A-486C-A8C5-ECC9F3942E4B}}">'
            '<a14:imgProps xmlns:a14="http://schemas.microsoft.com/office/drawing/2010/main">'
            f'<a14:imgLayer r:embed="{rid}"/></a14:imgProps></a:ext></a:extLst>'
        )
    )
    run = shapes_of(slide)["文:lead"].text_frame.paragraphs[0].runs[0]
    run.hyperlink.address = "https://example.com/old-customer"
    data = save(prs)
    out, _ = made(fill(client, data, pictures=[{"slot": "picture", "data_base64": b64(png())}]))
    files = parts(out)
    assert not [n for n in files if "hdphoto" in n]
    assert b"old-customer" not in b"".join(files.values())
    assert_no_dangling(files)
    # 差し替えない絵にも、AI への使い方は残さない。
    out, _ = made(fill(client, data))
    assert "長い使い方".encode() not in b"".join(parts(out).values())


def test_wrapped_animation_is_removed(client):
    prs = template()
    slide = prs.slides[0]
    spid = shapes_of(slide)["文:lead"].shape_id
    slide._element.append(
        parse_xml(
            f'<p:timing {nsdecls("p")}><p:bldLst><p:bldP spid="{spid}" grpId="0"/></p:bldLst></p:timing>'  # noqa: E501
        )
    )
    wrap(slide._element.find("{*}timing"))
    out, _ = made(fill(client, save(prs)))
    slide_xml = next(b for n, b in parts(out).items() if n.startswith("ppt/slides/slide"))
    assert b"timing" not in slide_xml and b"AlternateContent" not in slide_xml


def test_format_comes_from_the_visible_text(client):
    prs = template()
    p = shapes_of(prs.slides[0])["文:lead"].text_frame.paragraphs[0]._p
    p.insert(0, parse_xml(f'<a:r {nsdecls("a")}><a:rPr sz="4000"/><a:t/></a:r>'))
    _, out = made(fill(client, save(prs)))
    assert shapes_of(out.slides[0])["文:lead"].text_frame.paragraphs[0].runs[0].font.size == Pt(14)


def test_too_many_shapes_are_refused_quickly(client):
    prs = template()
    sample = shapes_of(prs.slides[0])["題"]._element
    for _ in range(1000):
        prs.slides[0].shapes._spTree.append(copy.deepcopy(sample))
    assert refused(client, save(prs))["error"] == "too_large"

    prs = template()
    for i in range(100):
        box(prs.slides[0].shapes, f"文:s{i}", "見本", 10, 10, 40, 10)
    assert refused(client, save(prs))["error"] == "too_large"



def test_very_long_text_is_measured_only_up_to_the_limit(client, monkeypatch):
    """長い文でも、測る字数と回数が決まった範囲に収まる（時間ではなく、仕事の量で見る）。"""
    measured = []
    original = measure.fits_with_sample

    def count(paragraphs, box, sample):
        measured.append(sum(len(p.glyphs) for p in paragraphs))
        return original(paragraphs, box, sample)

    monkeypatch.setattr(measure, "fits_with_sample", count)
    texts = [{"slot": "lead", "text": "あ\n" * 10_000}]
    result = fill(client, save(template()), texts=texts)
    assert result["problems"][0]["code"] == "overflow"
    assert max(measured) <= 4000
    assert len(measured) <= 15


def test_every_place_of_a_value_is_returned(client):
    """同じ値を 2 か所に置いたら、読むときも入れた後も、両方の文を返す。"""
    prs = template()
    box(prs.slides[0].shapes, "合計の札", "合計{{回数}}回です", 110, 40, 60, 12, 16, None)
    data = save(prs)
    assert read(client, data)["pages"][0]["values"] == [
        {"name": "回数", "used_in": "全{{回数}}回 ／ 合計{{回数}}回です"}
    ]
    result = fill(client, data, values=[{"name": "回数", "value": "4"}])
    assert result["values"][0]["shown"] == ["全4回", "合計4回です"]


def test_shrunk_text_is_reported_even_for_a_repeated_value(client):
    prs = template()
    again = box(prs.slides[0].shapes, "合計の札", "合計{{回数}}回", 110, 40, 60, 12, 16, None)
    body = again._element.find(".//{*}bodyPr")
    for child in list(body):
        body.remove(child)
    body.append(parse_xml(f'<a:normAutofit {nsdecls("a")} fontScale="70000"/>'))
    problems = read(client, save(prs))["pages"][0]["problems"]
    assert [(p["shape"], p["code"]) for p in problems] == [("合計の札", "shrunk")]


def test_blank_heading_stays_blank(client):
    """見本の空欄の見出しを、SQL の列の名前で埋めて見せない。"""
    prs = template()
    shapes_of(prs.slides[0])["表:timetable"].table.cell(0, 1).text = ""
    result = fill(client, save(prs))
    made(result)
    assert result["tables"][0]["columns"] == ["開始", ""]


def test_size_of_the_result_is_checked_before_approval(client, monkeypatch):
    """ファイルを返さない検査でも、できる大きさが上限を超えるなら問題として返す。"""
    data = save(template())
    noise = Image.frombytes("RGB", (200, 200), random.Random(1).randbytes(120_000))
    out = io.BytesIO()
    noise.save(out, "PNG")
    picture = [{"slot": "picture", "data_base64": b64(out.getvalue())}]
    limit = max(len(data), len(out.getvalue())) + 1000
    monkeypatch.setattr(get_settings(), "max_edit_bytes", limit)
    for output in (False, True):
        result = fill(client, data, pictures=picture, output=output)
        assert [p["code"] for p in result["problems"]] == ["too_large"]
        assert result["data_base64"] is None
    result = fill(client, data, output=False)
    assert result["problems"] == [] and result["data_base64"] is None
    # 検査で返した大きさは、作ったファイルの大きさを下回らない（呼び出し側が保存の上限と見比べる）。
    # 作るたびに少しずれうるので、検査では余裕を足して返す。
    size = len(made(fill(client, data))[0])
    assert size < result["size_bytes"] <= size + 1100


def test_renamed_parts_do_not_escape_the_checks(client):
    """部品の拡張子や置き場所の名前を変えても、中身の種類で検査する。"""
    data = repack(
        save(template()),
        change={
            "[Content_Types].xml": lambda b: b.replace(b"/slide1.xml", b"/slide1.dat"),
            "ppt/_rels/presentation.xml.rels": lambda b: b.replace(b"slide1.xml", b"slide1.dat"),
        },
    )
    source = zipfile.ZipFile(io.BytesIO(data))
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as target:
        for name in source.namelist():
            blob = source.read(name)
            if name == "ppt/slides/slide1.xml":
                blob = blob.replace(b"</p:spTree>", b"<p:cNvPr/>" * 1001 + b"</p:spTree>")
            target.writestr(name.replace("slides/slide1.xml", "slides/slide1.dat"), blob)
    assert refused(client, out.getvalue())["error"] == "too_large"

    rel = (
        b'<Relationship Id="rId99" Target="../media/x.bin" Type="http://schemas.'
        b'openxmlformats.org/officeDocument/2006/relationships/oleObject"/></Relationships>'
    )
    data = repack(
        save(template()),
        change={
            "ppt/slides/_rels/slide1.xml.rels": lambda b: b.replace(b"</Relationships>", rel)
        },
    )
    assert refused(client, data)["error"] == "embedded"


def test_busy_worker_answers_at_once(client, monkeypatch):
    monkeypatch.setattr(get_settings(), "max_concurrent_templates", 0)
    body = {"tenant_id": "t1", "data_base64": b64(save(template()))}
    busy = client.post("/pptx/template/read", json=body)
    # 呼び出し側（crates/office/src/pptx.rs）は、この 2 つを見て待ってから送り直す。
    assert (busy.status_code, busy.json()["detail"]["error"]) == (503, "busy")
    assert int(busy.headers["Retry-After"]) > 0


def test_unexpected_failure_logs_where_but_not_what(client, monkeypatch, caplog):
    def broken(*_):
        raise AttributeError("秘密の文")

    monkeypatch.setattr(routes, "read_page", broken)
    body = {"tenant_id": "t1", "data_base64": b64(save(template()))}
    assert client.post("/pptx/template/read", json=body).status_code == 422
    assert "AttributeError at routes.py:" in caplog.text and "秘密の文" not in caplog.text
