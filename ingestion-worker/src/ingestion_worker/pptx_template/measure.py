"""文字の幅と折り返しの計算。書体のファイルは使わず、文字の種類から幅を見積もる。

書体や開くソフトによって実際の幅は少し変わるので、入れる文は枠の幅の 9 割で折り返して数える。
"""

import unicodedata
from dataclasses import dataclass, field

# 入れる文に残す余裕（枠の幅に対する割合）。
FILL_WIDTH_RATIO = 0.9
# 「行間 1 行」の高さ（字の大きさに対する割合）。書体で変わるので、低めと高めの 2 つで見る。
LINE_LOW = 1.2
LINE_HIGH = 1.45

# 行の頭に置かない字・行の末に置かない字（日本語の組版の決まり）。
_NO_START = set(
    "、。，．・：；？！゛゜ヽヾゝゞ々ー－’”）〕］｝〉》」』】°′″℃％‰"
    "ぁぃぅぇぉっゃゅょゎゕゖァィゥェォッャュョヮヵヶ｡､･ｰﾞﾟ｣ｧｨｩｪｫｬｭｮｯ"
    ",.:;?!)]}%…‥〜～–"
)
_NO_END = set("‘“（〔［｛〈《「『【￥＄£｢([{¥$#＃№")

# 半角の字の幅（1000 分の 1 em）。ふつうのゴシック体の英数字に合わせた値。
_NARROW = {
    **dict.fromkeys("ijl'|", 240),
    **dict.fromkeys(" ,.:;!/\\ftI()[]", 300),
    **dict.fromkeys('r-`"{}', 360),
    **dict.fromkeys("Jcksvxyz*^", 520),
    **dict.fromkeys("ABEKPSVXY&", 690),
    **dict.fromkeys("CDHNRUw", 740),
    **dict.fromkeys("GOQMmT", 840),
    **dict.fromkeys("W@%", 1000),
}


def char_width(ch: str) -> float:
    """1 文字の幅（字の大きさに対する割合）。"""
    if ch in ("\u200d", "\ufe0e", "\ufe0f") or unicodedata.category(ch) in ("Mn", "Me", "Cf"):
        return 0.0
    if ord(ch) < 0x80:
        return _NARROW.get(ch, 560) / 1000
    if 0x1F000 <= ord(ch) <= 0x1FAFF:
        return 1.3
    width = unicodedata.east_asian_width(ch)
    if width in ("W", "F", "A"):
        return 1.0
    return 0.55 if width == "H" else 0.65


@dataclass
class Glyph:
    """幅の付いた 1 文字（長さの単位は pt）。"""

    ch: str
    width: float
    size: float


@dataclass
class Paragraph:
    """段落。`exact_line` は行間を固定値で決めているときの値。"""

    glyphs: list[Glyph] = field(default_factory=list)
    base_size: float = 18.0
    line_ratio: float = 1.0
    exact_line: float | None = None
    before: float = 0.0
    after: float = 0.0
    indent_first: float = 0.0
    indent_rest: float = 0.0


@dataclass
class Box:
    """字を入れられる大きさ（pt）。余白を引いた後の値。"""

    width: float
    height: float
    wraps: bool = True


def glyphs(text: str, size: float, spacing: float = 0.0, bold: bool = False) -> list[Glyph]:
    """文を、大きさ `size` の文字の列にする。"""
    out = []
    for ch in text:
        em = char_width(ch)
        if bold and em < 1.0:
            em *= 1.07
        out.append(Glyph(ch, max(em * size + (spacing if em else 0.0), 0.0), size))
    return out


def _breakable(prev: str, nxt: str) -> bool:
    """`prev` と `nxt` の間で行を分けてよいか。"""
    if nxt in _NO_START or prev in _NO_END or char_width(nxt) == 0.0 or prev == "\u200d":
        return False
    if prev in " -\u3000":
        return True

    def in_word(ch: str) -> bool:
        return ord(ch) < 0x250 and not ch.isspace()

    return not (in_word(prev) and in_word(nxt))


def wrap(paragraph: Paragraph, width: float) -> list[list[Glyph]]:
    """1 段落を行に分ける。1 行の中に入らない長い語は、途中で分ける。"""
    items = paragraph.glyphs
    lines: list[list[Glyph]] = []
    start = 0
    while start < len(items):
        limit = width - (paragraph.indent_rest if lines else paragraph.indent_first)
        used, end, last_break = 0.0, start, None
        while end < len(items):
            if end > start and _breakable(items[end - 1].ch, items[end].ch):
                last_break = end
            # 行の末の空白は、はみ出しても見えない。
            if used + items[end].width > limit + 1e-6 and not items[end].ch.isspace():
                break
            used += items[end].width
            end += 1
        if end < len(items):
            end = last_break or max(end, start + 1)
        lines.append(items[start:end])
        start = end
    return lines or [[]]


def layout(paragraphs: list[Paragraph], box: Box, line: float, ratio: float) -> tuple[int, float]:
    """行の数と、要る高さ（pt）を返す。折り返さない枠では、はみ出す行を無限の高さにする。"""
    count, height = 0, 0.0
    width = box.width * ratio
    for index, paragraph in enumerate(paragraphs):
        if box.wraps:
            lines = wrap(paragraph, width)
        else:
            lines = [paragraph.glyphs]
            used = paragraph.indent_first + sum(g.width for g in paragraph.glyphs)
            if used > width + 1e-6:
                return count + 1, float("inf")
        if index:
            height += paragraph.before
        for items in lines:
            size = max((g.size for g in items), default=paragraph.base_size)
            if paragraph.exact_line is not None:
                height += paragraph.exact_line
            else:
                # 1 行目は書体の差が小さい側で見る（1 行だけの枠を、誤って「入らない」にしない）。
                height += size * (LINE_LOW if count == 0 else line) * paragraph.line_ratio
            count += 1
        if index < len(paragraphs) - 1:
            height += paragraph.after
    return count, height


def too_wide(paragraphs: list[Paragraph], box: Box) -> bool:
    """1 文字だけでも枠の幅を超えるか。

    折り返しは 1 行に少なくとも 1 文字を置くので、幅が足りなくても行の数と高さには出ない。
    これ以上は折り返せないので、余裕の割合は掛けずに、枠の幅そのものと比べる。
    """
    if not box.wraps:
        return False  # 折り返さない枠の横のはみ出しは layout が見る。
    for paragraph in paragraphs:
        for index, items in enumerate(wrap(paragraph, box.width * FILL_WIDTH_RATIO)):
            limit = box.width - (paragraph.indent_rest if index else paragraph.indent_first)
            if any(g.width > limit + 0.5 and not g.ch.isspace() for g in items):
                return True
    return False


def fits(paragraphs: list[Paragraph], box: Box, line: float, ratio: float) -> bool:
    """枠に収まるか（丸めの差は 0.5pt まで許す）。"""
    if too_wide(paragraphs, box):
        return False
    return layout(paragraphs, box, line, ratio)[1] <= box.height + 0.5


def fits_with_sample(paragraphs: list[Paragraph], box: Box, sample: list[Paragraph]) -> bool:
    """入れる文が枠に収まるか。

    行の高さは書体で変わるので、ふだんは高めで見る。見本の字がもともと何行か入っているなら、
    その行数までは入ると分かっているので、低めで見る。
    """
    if fits(paragraphs, box, LINE_HIGH, FILL_WIDTH_RATIO):
        return True
    if not fits(paragraphs, box, LINE_LOW, FILL_WIDTH_RATIO):
        return False
    needed = layout(paragraphs, box, LINE_LOW, FILL_WIDTH_RATIO)[0]
    sample_lines = layout(sample, box, LINE_LOW, 1.0)[0]
    return needed <= sample_lines and fits(sample, box, LINE_LOW, 1.0)
