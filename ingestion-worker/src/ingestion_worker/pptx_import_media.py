"""pptx 取り込みの画像を、スライドの表示側が描ける形にする（#2038）。

表示側（`web/src/lib/slides/drive-image-load.ts`）は中身のバイト列で形式を判定し、PNG・JPEG・GIF・WebP
だけを描く。宣言された content type を信じず、ここでも中身で決め直す。
"""

from __future__ import annotations

import io

# 中身の形式（拡張子や宣言ではなくバイト列）→ 表示側がそのまま描ける形式。BMP は PNG に直す。
_VIEWABLE = {
    "PNG": ("image/png", "png"),
    "JPEG": ("image/jpeg", "jpg"),
    "GIF": ("image/gif", "gif"),
    "WEBP": ("image/webp", "webp"),
}


def viewable_image(blob: bytes, max_pixels: int) -> tuple[bytes, str, str] | str:
    """表示側（drive-image-load.ts）が描ける形にする。描けなければ置き換えの理由（kind）を返す。

    形式は中身で決める（表示側も中身で判定する）。寸法はヘッダだけで読み、上限を超えるものは
    デコードしない（画像爆弾）。
    """
    from PIL import Image, UnidentifiedImageError

    try:
        with Image.open(io.BytesIO(blob)) as img:
            fmt = img.format or ""
            w, h = img.size
            if w <= 0 or h <= 0 or w * h > max_pixels:
                return "image_limit"
            if fmt in _VIEWABLE:
                content_type, ext = _VIEWABLE[fmt]
                return blob, content_type, ext
            if fmt != "BMP":
                return "image_format"
            out = io.BytesIO()
            img.convert("RGBA" if "A" in img.getbands() else "RGB").save(out, "PNG")
            return out.getvalue(), "image/png", "png"
    except (UnidentifiedImageError, OSError, ValueError, Image.DecompressionBombError):
        return "image_format"
