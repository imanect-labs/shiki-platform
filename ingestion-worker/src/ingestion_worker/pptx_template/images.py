"""できたファイルに残す画像から、撮った人・場所・縮小画像などの付随する情報を落とす。

画素は触らない（圧縮し直さない）。表示に要るもの（色の情報・向き・解像度）だけを残す。
"""

import io
import re
import zlib
from collections.abc import Iterator
from typing import Any

from PIL import Image

_ORIENTATION = 0x0112
_PNG_HEAD = b"\x89PNG\r\n\x1a\n"
# 表示に要る PNG の部品。ほか（文字・時刻・EXIF など）は落とす。
_PNG_KEPT = {
    b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT",
    b"pHYs", b"bKGD", b"cICP", b"mDCV", b"cLLI",
}  # fmt: skip


_PNG_COLOUR = (b"gAMA", b"cHRM", b"sRGB", b"cICP")
# 画素の並びの中で、次の区切りの始まり（`FF 00` と RSTn は画素の一部）。
_JPEG_MARKER = re.compile(rb"\xff[^\x00\xd0-\xd7]", re.DOTALL)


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
    chunks = list(_png_chunks(blob))
    exif = next((raw[8:-4] for kind, raw in chunks if kind == b"eXIf"), b"")
    turned = _only_orientation(exif)
    out = bytearray(_PNG_HEAD)
    for kind, raw in chunks:
        if kind in _PNG_KEPT:
            out += raw
        if kind == b"IHDR" and turned:
            out += _png_chunk(b"eXIf", turned.removeprefix(b"Exif\0\0"))
    return bytes(out)


def _png_chunks(blob: bytes) -> Iterator[tuple[bytes, bytes]]:
    """部品の種類と中身（長さと検査の値も含む）を、終わりの印まで順に返す。後ろに足された物は返さない。"""
    at, kind = len(_PNG_HEAD), b""
    while kind != b"IEND":
        size, kind = int.from_bytes(blob[at : at + 4], "big"), blob[at + 4 : at + 8]
        end = at + 12 + size
        if len(kind) != 4 or end > len(blob):
            raise ValueError("png")
        yield kind, blob[at:end]
        at = end


def _png_chunk(kind: bytes, body: bytes) -> bytes:
    crc = zlib.crc32(kind + body).to_bytes(4, "big")
    return len(body).to_bytes(4, "big") + kind + body + crc


def keep_png_colour(original: bytes, saved: bytes) -> bytes:
    """画素を並べ直して保存した PNG に、元の色の見え方の指定を戻す（保存では引き継がれない）。"""
    colour = b"".join(raw for kind, raw in _png_chunks(original) if kind in _PNG_COLOUR)
    head = len(_PNG_HEAD) + 25  # 印と IHDR
    return saved[:head] + colour + saved[head:]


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
            found = _JPEG_MARKER.search(blob, end)
            if found is None:
                raise ValueError("jpeg")
            end = found.start()
        if marker == 0xE0 and body.startswith(b"JFIF\0") and len(body) >= 14:
            # 解像度だけを残し、縮小画像は落とす。
            out += b"\xff\xe0\x00\x10" + body[:12] + b"\0\0"
        elif _needed(marker, body):
            out += blob[at:end]
        at = end


def _needed(marker: int, body: bytes) -> bool:
    if marker == 0xFE:  # コメント
        return False
    if not 0xE0 <= marker <= 0xEF:
        return True
    # ICC（色）・Adobe（色の並び）だけを残す。
    return (marker == 0xE2 and body.startswith(b"ICC_PROFILE\0")) or (
        marker == 0xEE and body.startswith(b"Adobe")
    )


def _orientation(blob: bytes) -> bytes | None:
    """JPEG の、向きの印だけを持つ EXIF（まっすぐなら None）。"""
    try:
        with Image.open(io.BytesIO(blob), formats=["JPEG", "MPO"]) as image:
            return _only_orientation(image.info.get("exif", b""))
    except Exception:  # 読めない EXIF は無いものとして扱う（どのみち落とす）。
        return None


def _only_orientation(raw: bytes) -> bytes | None:
    if not raw:
        return None
    exif = Image.Exif()
    try:
        exif.load(raw)
        value = exif.get(_ORIENTATION, 1)
    except Exception:
        return None
    if value not in range(2, 9):
        return None
    only = Image.Exif()
    only[_ORIENTATION] = value
    return only.tobytes()
