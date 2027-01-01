"""できたファイルに残す画像から、撮った人・場所・縮小画像などの付随する情報を落とす。

画素は触らない（圧縮し直さない）。表示に要るもの（色の情報・向き・解像度）だけを残す。
"""

import io
from typing import Any

from PIL import Image

_ORIENTATION = 0x0112
_PNG_HEAD = b"\x89PNG\r\n\x1a\n"
# 表示に要る PNG の部品。ほか（文字・時刻・EXIF など）は落とす。
_PNG_KEPT = {
    b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT",
    b"pHYs", b"bKGD",
}  # fmt: skip


def clean_images(prs: Any) -> list[str]:
    """残る画像をすべて処理し、情報を落とせなかった形式の名前を返す。"""
    left = set()
    for part in prs.part.package.iter_parts():
        if not part.content_type.startswith("image/"):
            continue
        cleaned = strip(part.blob)
        if cleaned is None:
            left.add(part.partname.ext.upper())
        else:
            part._blob = cleaned  # noqa: SLF001
    return sorted(left)


def strip(blob: bytes) -> bytes | None:
    """付随する情報を落とした画像。扱えない形式や壊れた画像は None。"""
    try:
        if blob.startswith(_PNG_HEAD):
            return _strip_png(blob)
        if blob.startswith(b"\xff\xd8"):
            return _strip_jpeg(blob)
    except (IndexError, ValueError):
        pass
    return None


def _strip_png(blob: bytes) -> bytes:
    out, at = bytearray(_PNG_HEAD), len(_PNG_HEAD)
    while True:
        size, kind = int.from_bytes(blob[at : at + 4], "big"), blob[at + 4 : at + 8]
        end = at + 12 + size
        if len(kind) != 4 or end > len(blob):
            raise ValueError("png")
        if kind in _PNG_KEPT:
            out += blob[at:end]
        at = end
        if kind == b"IEND":  # この後ろに足された物は捨てる。
            return bytes(out)


def _strip_jpeg(blob: bytes) -> bytes:
    out, at = bytearray(b"\xff\xd8"), 2
    turned = _orientation(blob)
    if turned is not None:
        out += b"\xff\xe1" + (len(turned) + 2).to_bytes(2, "big") + turned
    while True:
        if blob[at] != 0xFF:
            raise ValueError("jpeg")
        while blob[at + 1] == 0xFF:  # 詰め物
            at += 1
        marker = blob[at + 1]
        if marker == 0xD9:  # 終わり。この後ろ（2 枚目の絵など）は捨てる。
            return bytes(out + b"\xff\xd9")
        end = at + 2 + int.from_bytes(blob[at + 2 : at + 4], "big")
        if end < at + 4 or end > len(blob):
            raise ValueError("jpeg")
        body = blob[at + 4 : end]
        if marker == 0xDA:  # 画素。次の区切りまでをそのまま写す。
            while not (blob[end] == 0xFF and blob[end + 1] not in (0, *range(0xD0, 0xD8))):
                end += 1
        if _needed(marker, body):
            out += blob[at:end]
        at = end


def _needed(marker: int, body: bytes) -> bool:
    if marker == 0xFE:  # コメント
        return False
    if not 0xE0 <= marker <= 0xEF:
        return True
    # JFIF（解像度）・ICC（色）・Adobe（色の並び）だけを残す。縮小画像を抱えた JFIF は落とす。
    if marker == 0xE0:
        return body.startswith(b"JFIF\0") and body[12:14] == b"\0\0"
    return (marker == 0xE2 and body.startswith(b"ICC_PROFILE\0")) or (
        marker == 0xEE and body.startswith(b"Adobe")
    )


def _orientation(blob: bytes) -> bytes | None:
    """向きの印だけを持つ EXIF（まっすぐなら None）。"""
    try:
        with Image.open(io.BytesIO(blob), formats=["JPEG", "MPO"]) as image:
            value = image.getexif().get(_ORIENTATION, 1)
    except Exception:  # 読めない EXIF は無いものとして扱う（どのみち落とす）。
        return None
    if value not in range(2, 9):
        return None
    exif = Image.Exif()
    exif[_ORIENTATION] = value
    return exif.tobytes()
