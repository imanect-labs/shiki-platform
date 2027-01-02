"""テスト用の見本を、その場で組み立てる（題材はどれも架空）。"""

import base64
import copy
import io
import zipfile

from PIL import Image
from pptx import Presentation
from pptx.dml.color import RGBColor
from pptx.opc.constants import RELATIONSHIP_TYPE as RT
from pptx.opc.packuri import PackURI
from pptx.oxml import parse_xml
from pptx.oxml.ns import nsdecls, qn
from pptx.util import Mm, Pt

PAPERS = {"a4-portrait": (210, 297), "a4-landscape": (297, 210), "wide": (338.667, 190.5)}


def png(width: int = 40, height: int = 20, color: str = "navy") -> bytes:
    out = io.BytesIO()
    Image.new("RGB", (width, height), color).save(out, "PNG")
    return out.getvalue()


def describe(shape, text: str) -> None:
    shape._element.xpath(".//p:cNvPr")[0].set("descr", text)


def box(shapes, name, text, x, y, w, h, size=14, description="説明", line=None):
    """大きさの決まったテキスト ボックス（mm）。"""
    shape = shapes.add_textbox(Mm(x), Mm(y), Mm(w), Mm(h))
    shape.name = name
    frame = shape.text_frame
    frame.word_wrap = True
    run = frame.paragraphs[0].add_run()
    run.text = text
    run.font.size = Pt(size)
    run.font.color.rgb = RGBColor(0x22, 0x55, 0x88)
    if line:
        frame.paragraphs[0].line_spacing = Pt(line)
    if description:
        describe(shape, description)
    return shape


def template(paper="a4-portrait", lead="lead", table="timetable", picture="picture", value="回数"):
    """文・表・絵・値の枠を 1 つずつ持つページと、使わないページの 2 ページ。"""
    width, height = PAPERS[paper]
    prs = Presentation()
    prs.slide_width, prs.slide_height = Mm(width), Mm(height)
    prs.core_properties.author = "見本の作り手"
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    slide.notes_slide.notes_text_frame.text = "催しの案内に使うページ"
    title = box(slide.shapes, "題", "決まった題", 10, 8, 100, 12, 20, None)
    title.rotation = 0
    box(slide.shapes, f"文:{lead}", "見本の文が入ります。", 10, 25, 90, 30, 14, "書き出しの文", 20)
    box(slide.shapes, "回数の札", f"全{{{{{value}}}}}回", 110, 25, 60, 12, 16, None)
    frame = slide.shapes.add_table(4, 2, Mm(10), Mm(65), Mm(100), Mm(52))
    frame.name = f"表:{table}"
    describe(frame, "時間割")
    for r, row in enumerate([("開始", "内容"), ("10:00", "受付"), ("11:00", "体験"), ("", "")]):
        for c, text in enumerate(row):
            cell = frame.table.cell(r, c)
            cell.text = text
            if cell.text_frame.paragraphs[0].runs:
                cell.text_frame.paragraphs[0].runs[0].font.size = Pt(12)
    pic = slide.shapes.add_picture(
        io.BytesIO(png(60, 60, "green")), Mm(120), Mm(65), Mm(40), Mm(40)
    )
    pic.name = f"絵:{picture}"
    describe(pic, "会場の様子が分かる絵")
    unused = prs.slides.add_slide(prs.slide_layouts[6])
    box(unused.shapes, "文:other", "使わないページの秘密の文", 10, 10, 100, 20)
    unused.shapes.add_picture(io.BytesIO(png(30, 30, "red")), Mm(10), Mm(40))
    return prs


def section_list(prs) -> None:
    """PowerPoint のセクションの一覧（ページの番号を持つ）を付ける。"""
    ids = "".join(f'<p14:sldId id="{s.slide_id}"/>' for s in prs.slides)
    prs.part._element.append(
        parse_xml(
            f'<p:extLst {nsdecls("p")}><p:ext uri="{{521415D9-36F7-43E2-AB2F-B90AF26B5E84}}">'
            '<p14:sectionLst xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main">'
            f'<p14:section name="s" id="{{00000000-0000-0000-0000-000000000001}}">'
            f"<p14:sldIdLst>{ids}"
            "</p14:sldIdLst></p14:section></p14:sectionLst></p:ext></p:extLst>"
        )
    )


def save(prs) -> bytes:
    out = io.BytesIO()
    prs.save(out)
    return out.getvalue()


def b64(data: bytes) -> str:
    return base64.b64encode(data).decode("ascii")


def repack(data: bytes, change=None, add=None) -> bytes:
    """zip の中身を書き換える（`change[name]` は中身を受け取って返す関数）。"""
    out = io.BytesIO()
    with (
        zipfile.ZipFile(io.BytesIO(data)) as src,
        zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as dst,
    ):
        for info in src.infolist():
            blob = src.read(info)
            dst.writestr(info.filename, (change or {}).get(info.filename, lambda b: b)(blob))
        for name, blob in (add or {}).items():
            dst.writestr(name, blob)
    return out.getvalue()


def add_master(prs, text: str) -> None:
    """マスターを 1 つ足す（最初のマスターとレイアウト 1 つの写し）。`text` はマスターに書く。"""
    package, main = prs.part.package, prs.part
    source = prs.slide_masters[0]
    kinds = {"layout": source.slide_layouts[5].part, "master": source.part}
    layout, master = (
        type(part).load(PackURI(f"/ppt/{uri}"), part.content_type, package, part.blob)
        for part, uri in (
            (kinds["layout"], "slideLayouts/slideLayout90.xml"),
            (kinds["master"], "slideMasters/slideMaster90.xml"),
        )
    )
    layout.relate_to(master, RT.SLIDE_MASTER)
    ids = master._element.find(qn("p:sldLayoutIdLst"))
    for item in list(ids)[1:]:
        ids.remove(item)
    ids[0].set(qn("r:id"), master.relate_to(layout, RT.SLIDE_LAYOUT))
    ids[0].set("id", "2147483900")
    master.relate_to(source.part.part_related_by(RT.THEME), RT.THEME)
    master.slide_master.placeholders[0].text_frame.text = text
    entry = copy.deepcopy(main._element.find(qn("p:sldMasterIdLst"))[0])
    entry.set("id", "2147483899")
    entry.set(qn("r:id"), main.relate_to(master, RT.SLIDE_MASTER))
    main._element.find(qn("p:sldMasterIdLst")).append(entry)
