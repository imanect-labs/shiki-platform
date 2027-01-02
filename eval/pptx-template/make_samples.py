"""評価とテストに使う見本の pptx を作る（題材・店・商品・人はどれも架空）。

使い方: cd ingestion-worker && uv run python ../eval/pptx-template/make_samples.py

できる見本は、人が PowerPoint で作るものと同じ形（枠は図形の名前、説明は代替テキスト、使い方は
発表者ノート）。絵は、このスクリプトが描く図形の模様だけで、よそから持ってきた素材は使わない。
"""

import io
import math
import random
from pathlib import Path

from PIL import Image, ImageDraw
from pptx import Presentation
from pptx.dml.color import RGBColor
from pptx.enum.shapes import MSO_SHAPE
from pptx.enum.text import MSO_ANCHOR, MSO_AUTO_SIZE, PP_ALIGN
from pptx.oxml.ns import qn
from pptx.util import Mm, Pt

OUT = Path(__file__).parent / "samples"
FONT = "Yu Gothic"


def rgb(code: str) -> RGBColor:
    return RGBColor.from_string(code)


class Sheet:
    """1 ページ分の見本を組む小さな道具（長さは mm）。"""

    def __init__(self, width: float, height: float, usage: str) -> None:
        self.prs = Presentation()
        self.prs.slide_width, self.prs.slide_height = Mm(width), Mm(height)
        self.slide = self.prs.slides.add_slide(self.prs.slide_layouts[6])
        self.slide.notes_slide.notes_text_frame.text = usage

    def describe(self, shape, text: str) -> None:
        shape._element.xpath(".//p:cNvPr")[0].set("descr", text)

    def block(self, x, y, w, h, color, shape=MSO_SHAPE.RECTANGLE, name="地"):
        s = self.slide.shapes.add_shape(shape, Mm(x), Mm(y), Mm(w), Mm(h))
        s.name = name
        s.fill.solid()
        s.fill.fore_color.rgb = rgb(color)
        s.line.fill.background()
        s.shadow.inherit = False
        return s

    def text(self, name, sample, x, y, w, h, size, line, color="222222", bold=False,
             align=PP_ALIGN.LEFT, anchor=MSO_ANCHOR.TOP, about=None):  # fmt: skip
        s = self.slide.shapes.add_textbox(Mm(x), Mm(y), Mm(w), Mm(h))
        s.name = name
        f = s.text_frame
        f.word_wrap, f.auto_size, f.vertical_anchor = True, MSO_AUTO_SIZE.NONE, anchor
        f.margin_left = f.margin_right = Mm(1)
        f.margin_top = f.margin_bottom = Mm(0.5)
        p = f.paragraphs[0]
        p.alignment, p.line_spacing = align, Pt(line)
        self.style(p.add_run(), sample, size, color, bold)
        if about:
            self.describe(s, about)
        return s

    def style(self, run, text, size, color, bold=False) -> None:
        run.text = text
        run.font.size, run.font.bold = Pt(size), bold
        run.font.color.rgb = rgb(color)
        run.font.name = FONT
        run._r.get_or_add_rPr().append(
            run._r.makeelement(qn("a:ea"), {"typeface": FONT})
        )

    def table(self, name, header, sample, widths, x, y, row, rows, color, about, size=11):
        frame = self.slide.shapes.add_table(
            rows, len(header), Mm(x), Mm(y), Mm(sum(widths)), Mm(row * rows)
        )
        frame.name = name
        self.describe(frame, about)
        table = frame.table
        table.horz_banding = False
        for i, w in enumerate(widths):
            table.columns[i].width = Mm(w)
        for r in range(rows):
            table.rows[r].height = Mm(row)
            for c in range(len(header)):
                cell = table.cell(r, c)
                cell.fill.solid()
                cell.fill.fore_color.rgb = rgb(color if r == 0 else "FFFFFF")
                cell.margin_top = cell.margin_bottom = Mm(0.8)
                cell.margin_left = cell.margin_right = Mm(2)
                cell.vertical_anchor = MSO_ANCHOR.MIDDLE
                p = cell.text_frame.paragraphs[0]
                p.line_spacing = Pt(size * 1.35)
                text = header[c] if r == 0 else sample[c]
                self.style(p.add_run(), text, size, "FFFFFF" if r == 0 else "222222", r == 0)
        return frame

    def picture(self, name, image, x, y, w, h, about):
        out = io.BytesIO()
        image.save(out, "PNG", optimize=True)
        s = self.slide.shapes.add_picture(io.BytesIO(out.getvalue()), Mm(x), Mm(y), Mm(w), Mm(h))
        s.name = name
        self.describe(s, about)

    def save(self, name: str) -> None:
        self.prs.save(OUT / name)


def pattern(width: int, height: int, colors: list[str], seed: int) -> Image.Image:
    """丸と弧だけの模様（決まった乱数なので、何度作っても同じ絵になる）。"""
    rnd = random.Random(seed)
    image = Image.new("RGB", (width, height), f"#{colors[0]}")
    draw = ImageDraw.Draw(image)
    cell = height // 4
    for row in range(5):
        for col in range(math.ceil(width / cell) + 1):
            x, y = col * cell, row * cell
            color = f"#{rnd.choice(colors[1:])}"
            if rnd.random() < 0.5:
                pad = cell // 6
                draw.ellipse((x + pad, y + pad, x + cell - pad, y + cell - pad), fill=color)
            else:
                turn = rnd.choice((0, 90, 180, 270))
                draw.pieslice((x, y, x + cell * 2, y + cell * 2), turn, turn + 90, fill=color)
    return image


def event() -> None:
    """店の催し（A4 縦）。"""
    s = Sheet(
        210,
        297,
        "お店の催しを知らせる 1 枚もの。1 つの日だけを載せる。はじめての人にも分かる、やさしい言葉で書く。",
    )
    s.block(0, 0, 210, 74, "2F5D50")
    s.text("題", "お店の催しのご案内", 15, 12, 120, 9, 14, 20, "CFE3DA", True)
    s.text("文:見出し", "手を動かす一日を、あなたのお店で", 15, 23, 180, 30, 28, 38, "FFFFFF", True,
           about="いちばん大きな見出し。その日に何ができるかを短く言い切る。句点は付けない")  # fmt: skip
    s.text("日と場所", "{{開催日}}　{{会場}}", 15, 57, 180, 10, 15, 22, "FFFFFF", True)
    s.text("文:誘い", "はじめての方もお子さんも、道具はお店で用意します。気になる時間に、手ぶらでお立ち寄りください。",
           15, 81, 104, 40, 13, 22,
           about="誘いの文。だれに向けた催しか、どう参加できるかを 2〜3 文で書く")  # fmt: skip
    s.picture("絵:会場", pattern(720, 450, ["F3EFE4", "2F5D50", "E0A458", "8FB8A4"], 7),
              125, 81, 70, 43.75, "催しの様子が伝わる絵")  # fmt: skip
    s.block(15, 131, 180, 11, "F3EFE4")
    s.text("催しの数", "この日の催しは全部で {{催しの数}} 件。参加費は {{参加費の下限}} 円から。", 17, 132.5, 176, 8, 13, 20,
           "2F5D50", True)  # fmt: skip
    s.table("表:時間割", ["時間", "催し", "場所", "定員", "参加費"],
            ["10:00〜11:00", "催しの名前", "場所の名前", "10名", "500円"], [36, 68, 34, 18, 24],
            15, 148, 11, 9, "2F5D50", "その日の催しを、始まる時間の順に並べる")  # fmt: skip
    s.text("文:ひとこと", "作ったものは、その日のうちにお持ち帰りいただけます。", 15, 254, 180, 16, 12, 20, "444444",
           about="結びのひとこと。来てほしい気持ちか、知っておくと助かることを 1〜2 文で書く")  # fmt: skip
    s.block(0, 279, 210, 18, "2F5D50")
    s.text("決まった題", "お申し込みは店頭で　／　雑貨店 こもれび", 15, 284, 180, 9, 12, 18, "FFFFFF", False,
           PP_ALIGN.CENTER)  # fmt: skip
    s.save("event-a4-portrait.pptx")


def training() -> None:
    """社内研修（A4 横）。"""
    s = Sheet(297, 210, "社内研修の案内。1 つの研修だけを載せる。社員が読むので、ですます調で短く書く。")
    s.block(0, 0, 86, 210, "1F3A5F")
    s.text("題", "社内研修のご案内", 10, 14, 66, 9, 13, 19, "A9C3E0", True)
    s.text("研修名", "{{研修名}}", 10, 26, 66, 34, 24, 33, "FFFFFF", True)
    s.text("ひづけ", "開催日", 10, 70, 66, 7, 10, 15, "A9C3E0", True)
    s.text("ひづけの値", "{{開催日}}", 10, 77, 66, 10, 16, 23, "FFFFFF", True)
    s.text("部屋の題", "会場", 10, 93, 66, 7, 10, 15, "A9C3E0", True)
    s.text("部屋の値", "{{部屋}}", 10, 100, 66, 17, 16, 23, "FFFFFF", True)
    s.text("合計の題", "あわせて", 10, 123, 66, 7, 10, 15, "A9C3E0", True)
    s.text("合計の値", "全{{コマ数}}コマ・{{合計時間}}分", 10, 130, 66, 10, 16, 23, "FFFFFF", True)
    s.picture("絵:飾り", pattern(660, 420, ["1F3A5F", "2E5586", "F2B84B", "7FA6D1"], 3),
              10, 154, 66, 42, "研修の内容が伝わる絵")  # fmt: skip
    s.text("文:ねらい", "明日の仕事ですぐ使えるように、手を動かしながら学びます。", 98, 14, 186, 23, 19, 28, "1F3A5F", True,
           about="研修のねらい。受けると何ができるようになるかを 1 文で書く")  # fmt: skip
    s.text("文:内容", "前半は基本の考え方を確かめ、後半はふだんの仕事を題材に練習します。はじめての方も、そのまま参加できます。",
           98, 41, 186, 26, 13, 21, about="研修の中身と、だれに向いているかを 2〜3 文で書く")  # fmt: skip
    s.table("表:進行", ["時刻", "内容", "進め方", "分"], ["10:00", "内容の名前", "講義", "30"],
            [28, 98, 40, 20], 98, 74, 12, 8, "1F3A5F", "当日の進行を、時刻の順に並べる", 12)  # fmt: skip
    s.text("文:お願い", "当日は、ふだん使っているパソコンをお持ちください。", 98, 178, 186, 18, 13, 21, "444444",
           about="参加する人へのお願い。持ち物の欄に書かれていることだけを 1〜2 文で書く")  # fmt: skip
    s.save("training-a4-landscape.pptx")


def product() -> None:
    """新商品の紹介（16:9）。"""
    s = Sheet(
        338.667,
        190.5,
        "新商品を 1 つだけ紹介するスライド。売り場の担当者に見せる。良さを大げさに言わず、資料にある特長で書く。",
    )
    s.block(0, 0, 338.667, 6, "B8502F")
    s.text("題", "新商品のご紹介", 16, 14, 120, 9, 14, 20, "B8502F", True)
    s.text("商品名", "{{商品名}}", 16, 24, 190, 18, 32, 42, "222222", True)
    s.text("文:ひとこと", "朝の一杯を、もっと手軽に", 16, 44, 190, 13, 20, 29, "B8502F", True,
           about="商品をひとことで表す文。句点は付けない")  # fmt: skip
    s.text("文:特長", "特長を書く文が入ります。\n特長を書く文が入ります。\n特長を書く文が入ります。", 16, 63, 190, 33, 15, 27,
           about="特長を 3 つ、1 行に 1 つずつ書く。資料の特長の欄にあることだけを使う")  # fmt: skip
    s.table("表:品ぞろえ", ["色", "大きさ", "価格（税込）", "発売日"], ["色の名前", "大きさ", "1,000円", "1月10日"],
            [46, 46, 52, 46], 16, 102, 11, 6, "B8502F", "色と大きさごとの価格と発売日を、価格の安い順に並べる", 13)  # fmt: skip
    s.picture("絵:商品", pattern(660, 720, ["FBF3EC", "B8502F", "F0C08A", "7A8B69"], 11),
              222, 20, 100, 109.1, "商品の写真か、雰囲気の伝わる絵")  # fmt: skip
    s.block(222, 137, 100, 31, "FBF3EC", MSO_SHAPE.ROUNDED_RECTANGLE)
    s.text("価格の題", "全{{種類の数}}種類", 224, 140, 96, 9, 13, 19, "B8502F", True, PP_ALIGN.CENTER)
    s.text("価格の値", "{{価格の下限}}円から", 224, 149, 96, 16, 24, 33, "222222", True, PP_ALIGN.CENTER)
    s.text("脚注", "価格は税込みです。", 16, 174, 190, 8, 10, 15, "777777")
    s.save("product-wide.pptx")


if __name__ == "__main__":
    OUT.mkdir(exist_ok=True)
    event()
    training()
    product()
