"""見本の pptx を読み、枠に入れる口（/pptx/template/*）のテスト。"""

import base64
import copy
import io
import zipfile

import pytest
from lxml import etree
from pptx import Presentation
from pptx.oxml import parse_xml
from pptx.oxml.ns import nsdecls
from pptx.util import Emu, Mm, Pt
from pptx_samples import PAPERS, b64, box, describe, png, repack, save, section_list, template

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
        assert page["values"] == [args.get("value", "回数")]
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
    assert result["values"] == values[:1]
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
    assert read(client, data)["pages"][0]["values"] == ["回数"]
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
