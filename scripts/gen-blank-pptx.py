"""crates/office/templates/blank.pptx を作る（16:9・表紙 1 枚・テーマ書体は Yu Gothic）。

python-pptx の既定テンプレ（4:3）を土台にする（blank.docx が python-docx の既定であるのと揃える）。
再生成しても同じ bytes になる（zip の日時を固定）。

    cd ingestion-worker && uv run python -I ../scripts/gen-blank-pptx.py \\
        ../crates/office/templates/blank.pptx
"""

import io
import re
import sys
import zipfile

from pptx import Presentation
from pptx.util import Emu

# 見出し・本文とも欧文・和文を Yu Gothic にする（スライドの pptx 書き出しと同じ書体。
# Collabora は Noto Sans CJK JP へ寄せる・#725）。
FONT = "Yu Gothic"


def build() -> bytes:
    prs = Presentation()
    old_w = prs.slide_width
    prs.slide_width, prs.slide_height = Emu(12192000), Emu(6858000)  # 16:9（PowerPoint の既定）
    # 既定テンプレのマスタ・レイアウトは 4:3 の座標なので、枠を横へ同じ比で広げる。
    # 自分の座標を持つ枠だけ（継承した枠まで広げるとマスタの分と二重に広がる）。
    ratio = prs.slide_width / old_w
    for shapes in [prs.slide_master.shapes] + [layout.shapes for layout in prs.slide_layouts]:
        for sh in shapes:
            if sh._element.xpath("./p:spPr/a:xfrm") and sh.left is not None:
                sh.left = Emu(round(sh.left * ratio))
                sh.width = Emu(round(sh.width * ratio))
    prs.slides.add_slide(prs.slide_layouts[0])  # 表紙（タイトルとサブタイトルの枠だけ）
    cp = prs.core_properties
    cp.author = ""
    cp.last_modified_by = ""
    cp.title = ""
    cp.revision = 1
    buf = io.BytesIO()
    prs.save(buf)
    return buf.getvalue()


def fix_theme(xml: str) -> str:
    def sub(m: re.Match[str]) -> str:
        body = m.group(0)
        body = re.sub(r'<a:latin typeface="[^"]*"', f'<a:latin typeface="{FONT}"', body, count=1)
        return re.sub(r'<a:ea typeface="[^"]*"', f'<a:ea typeface="{FONT}"', body, count=1)

    for tag in ("majorFont", "minorFont"):
        xml = re.sub(rf"<a:{tag}>.*?</a:{tag}>", sub, xml, flags=re.S)
    return xml


def main(out: str) -> None:
    src = zipfile.ZipFile(io.BytesIO(build()))
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as dst:
        for info in src.infolist():
            data = src.read(info.filename)
            if info.filename.startswith("ppt/theme/") and info.filename.endswith(".xml"):
                data = fix_theme(data.decode("utf-8")).encode("utf-8")
            elif info.filename == "ppt/presentation.xml":
                # 寸法だけでなく種別も 16:9 にする（PowerPoint の 16:9 は type を持たない）。
                data = data.replace(b' type="screen4x3"', b"")
            elif info.filename == "docProps/app.xml":
                data = data.replace(b"On-screen Show (4:3)", b"Widescreen")
            zi = zipfile.ZipInfo(info.filename, date_time=(1980, 1, 1, 0, 0, 0))
            zi.compress_type = zipfile.ZIP_DEFLATED
            dst.writestr(zi, data)


if __name__ == "__main__":
    main(sys.argv[1])
