"""信用できない画像の展開。使い捨ての子プロセスで行う。

利用者がアップロードした画像は敵対的な入力として扱う。展開（libjpeg・libwebp などの C の
コード）は途中で止められず、落ちるとプロセスごと落ちるので、1 枚ごとに子プロセスへ出し、
CPU 時間とメモリに上限を付ける。1 枚が壊れていても、worker と次の画像には響かない。
（ファイルやネットワークへの到達は制限しない。権限の隔離ではなく、資源と異常終了の隔離。）

- 親: `decode_image` が形式を先頭のバイトで決め、子の起動・時間切れ・結果の読み取りを受け持つ
- 子: `python -m ingestion_worker.image_decode`。標準入力の画像を、向きを直した RGB にして返す

子の起動を軽くするため、このモジュールは torch や FastAPI を import しない。
"""

from __future__ import annotations

import asyncio
import json
import logging
import os
import signal
import struct
import sys
import zlib
from dataclasses import dataclass
from io import BytesIO
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from PIL.Image import Image

logger = logging.getLogger(__name__)

# 親へ渡す画像の長辺の上限。モデルは 280 トークンでも約 65 万画素まで縮めて使うので、
# 大きいまま渡しても結果は良くならず、メモリだけを使う。
_OUTPUT_SIDE = 2048

# 展開のコード（C）が画像を読んで落ちたときの終わり方。
_CRASHES = {-signal.SIGSEGV, -signal.SIGBUS, -signal.SIGABRT, -signal.SIGFPE, -signal.SIGILL}

_BROKEN_DETAIL = "画像を読み取れません（壊れているか、途中で切れています）"


class ImageRejectedError(Exception):
    """この画像は処理できない（同じ画像を送り直しても直らない）。"""

    def __init__(self, error: str, detail: str) -> None:
        super().__init__(detail)
        self.error = error
        self.detail = detail


class ImageDecodeUnavailableError(Exception):
    """展開できなかったが、画像のせいとは言えない（後で通ることがある）。"""

    def __init__(self, error: str, detail: str) -> None:
        super().__init__(detail)
        self.error = error
        self.detail = detail


@dataclass(frozen=True)
class DecodeLimits:
    max_side: int
    max_pixels: int
    cpu_seconds: int
    memory_bytes: int
    timeout_seconds: float


def sniff_format(data: bytes) -> str | None:
    """先頭のバイトから Pillow の形式名を決める。対応しない形式は None。"""
    if data.startswith(b"\x89PNG\r\n\x1a\n"):
        return "PNG"
    if data.startswith(b"\xff\xd8\xff"):
        return "JPEG"
    if data.startswith((b"GIF87a", b"GIF89a")):
        return "GIF"
    if data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        return "WEBP"
    return None


async def decode_image(data: bytes, limits: DecodeLimits) -> Image:
    """画像を子プロセスで展開し、向きを直した RGB の画像を返す。"""
    from PIL import Image

    if not data:
        raise ImageRejectedError("empty_image", "画像が 0 バイトです")
    image_format = sniff_format(data)
    if image_format is None:
        raise ImageRejectedError(
            "unsupported_image_type", "PNG・JPEG・GIF・WebP の画像ではありません（中身で判定）"
        )
    args = [image_format, limits.max_side, limits.max_pixels]
    args += [limits.cpu_seconds, limits.memory_bytes]
    process = await asyncio.create_subprocess_exec(
        # -I: 環境変数やカレントディレクトリから余計なコードを読み込まない。
        *(sys.executable, "-I", "-m", "ingestion_worker.image_decode", *map(str, args)),
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
        # 共有トークンなど、親の環境変数を渡さない。
        env={"PATH": os.defpath},
    )
    try:
        async with asyncio.timeout(limits.timeout_seconds):
            output, stderr = await process.communicate(data)
    except TimeoutError as exc:
        raise ImageDecodeUnavailableError(
            "image_decode_stalled", "画像の展開が時間内に終わりませんでした"
        ) from exc
    finally:
        if process.returncode is None:
            process.kill()
            await process.wait()

    if process.returncode == -signal.SIGXCPU:
        raise ImageRejectedError("image_decode_timeout", "画像の展開に時間がかかりすぎます")
    header, _, pixels = output.partition(b"\n")
    if process.returncode != 0 or not header:
        logger.warning(
            "画像の展開の子プロセスが異常終了: code=%s stderr=%r", process.returncode, stderr[-500:]
        )
        if process.returncode in _CRASHES:
            raise ImageRejectedError("invalid_image", _BROKEN_DETAIL)
        # 子は、画像が原因の失敗を必ず JSON で返す。ここに来るのは、メモリ不足で外から止められた、
        # 子が起動できなかったなど、環境の側の理由。
        raise ImageDecodeUnavailableError(
            "image_decoder_failed", "画像の展開の処理が異常終了しました"
        )
    result = json.loads(header)
    if "error" in result:
        raise ImageRejectedError(result["error"], result["detail"])
    return Image.frombytes("RGB", (result["width"], result["height"]), pixels)


# --- ここから子プロセス ---


def _limit_resources(cpu_seconds: int, memory_bytes: int) -> None:
    import resource

    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    # soft の上限で SIGXCPU が届いて終わる。親はこれで「時間切れ」を見分ける。
    resource.setrlimit(resource.RLIMIT_CPU, (cpu_seconds, cpu_seconds + 1))
    resource.setrlimit(resource.RLIMIT_AS, (memory_bytes, memory_bytes))


def _check_size(size: tuple[int, int], max_side: int, max_pixels: int) -> None:
    width, height = size
    if width < 1 or height < 1:
        raise ImageRejectedError("invalid_image", _BROKEN_DETAIL)
    if max(width, height) > max_side or width * height > max_pixels:
        raise ImageRejectedError(
            "image_too_large",
            f"画像が大きすぎます（{width}x{height}。1 辺 {max_side}・{max_pixels} 画素まで）",
        )


def _orientation(image: Any) -> int:
    """EXIF の向き（1〜8）。EXIF が壊れているだけなら、画像は使えるので 1（そのまま）とみなす。"""
    try:
        return int(image.getexif().get(0x0112, 1))
    except Exception:  # noqa: BLE001 — 壊れた EXIF の例外は種類が決まっていない
        return 1


def _to_8bit(image: Image) -> Image:
    """RGB か、透明な所があれば RGBA にする。"""
    if image.mode.startswith("I"):
        # 16 bit のグレースケール。そのまま変換すると、明るい所がすべて 255 に張り付く。
        clear = image.info.get("transparency")
        wide = image.convert("I")
        image = wide.point([v >> 8 for v in range(65536)], "L")
        if isinstance(clear, int):
            # 透明色の値も 16 bit なので、縮める前の値で比べる。
            image.putalpha(wide.point([0 if v == clear else 255 for v in range(65536)], "L"))
    return image.convert("RGBA" if image.has_transparency_data else "RGB")


def _to_rgb(image: Image, orientation: int) -> Image:
    """縮めてから、向きを直し、透明な所を白で埋めた RGB にする。"""
    from PIL import Image as Pillow

    image = _to_8bit(image)
    has_alpha = image.mode == "RGBA"
    image.thumbnail((_OUTPUT_SIDE, _OUTPUT_SIDE), Pillow.Resampling.BICUBIC)
    turns = {
        2: Pillow.Transpose.FLIP_LEFT_RIGHT,
        3: Pillow.Transpose.ROTATE_180,
        4: Pillow.Transpose.FLIP_TOP_BOTTOM,
        5: Pillow.Transpose.TRANSPOSE,
        6: Pillow.Transpose.ROTATE_270,
        7: Pillow.Transpose.TRANSVERSE,
        8: Pillow.Transpose.ROTATE_90,
    }
    if orientation in turns:
        image = image.transpose(turns[orientation])
    if has_alpha:
        canvas = Pillow.new("RGBA", image.size, "white")
        canvas.alpha_composite(image)
        image = canvas.convert("RGB")
    return image


def _apng_first_frame(data: bytes, size: tuple[int, int]) -> Image:
    """動きに含まれない静止画が先頭に付いた APNG から、動きの 1 枚目だけを取り出す。

    Pillow で次のコマへ進むと、透明な所に静止画が透けて残る。そこで 1 枚目のデータだけで
    PNG を組み立て直し、透明な下地に置く。
    """
    from PIL import Image as Pillow

    def chunk(kind: bytes, body: bytes) -> bytes:
        crc = zlib.crc32(kind + body)
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", crc)

    header = b""
    shared: list[bytes] = []  # 色・透明色・EXIF など、コマに共通のもの
    pixels: list[bytes] = []
    control: tuple[int, ...] | None = None
    position = 8
    while True:
        (length,) = struct.unpack_from(">I", data, position)
        kind = data[position + 4 : position + 8]
        body = data[position + 8 : position + 8 + length]
        (crc,) = struct.unpack_from(">I", data, position + 8 + length)
        if crc != zlib.crc32(kind + body):
            raise ValueError("PNG の CRC が合わない")
        position += 12 + length
        if kind == b"IHDR":
            header = body
        elif kind == b"fcTL":
            if control is not None:
                break  # 2 枚目の始まり
            control = struct.unpack_from(">IIII", body, 4)
        elif kind == b"fdAT":
            pixels.append(body[4:])
        elif kind == b"IEND":
            break
        elif kind not in (b"IDAT", b"acTL"):
            shared.append(chunk(kind, body))
    if control is None or not pixels:
        raise ValueError("APNG に動きのコマが無い")
    width, height, left, top = control
    if left + width > size[0] or top + height > size[1]:
        raise ValueError("APNG のコマが画像からはみ出している")
    png = [chunk(b"IHDR", struct.pack(">II", width, height) + header[8:]), *shared]
    png += [chunk(b"IDAT", b"".join(pixels)), chunk(b"IEND", b"")]
    frame = Pillow.open(BytesIO(data[:8] + b"".join(png)), formats=["PNG"])
    frame.load()
    orientation = _orientation(frame)
    if (width, height) == size:
        return _to_rgb(frame, orientation)
    canvas = Pillow.new("RGBA", size)
    canvas.paste(_to_8bit(frame).convert("RGBA"), (left, top))
    return _to_rgb(canvas, orientation)


def _decode(data: bytes, image_format: str, max_side: int, max_pixels: int) -> Image:
    from PIL import Image

    # 上限はヘッダの縦横で先に見る（下の _check_size）。Pillow 自身の警告・例外には頼らない。
    Image.MAX_IMAGE_PIXELS = None
    try:
        image = Image.open(BytesIO(data), formats=[image_format])
        _check_size(image.size, max_side, max_pixels)
        if getattr(image, "default_image", False):
            return _apng_first_frame(data, image.size)
        image.load()  # GIF・APNG・動く WebP は最初の 1 枚だけを読む。
        # GIF は、コマが宣言より大きいと読んだ後に広がる。
        _check_size(image.size, max_side, max_pixels)
        return _to_rgb(image, _orientation(image))
    except ImageRejectedError:
        raise
    except MemoryError as exc:
        raise ImageRejectedError("image_too_large", "画像の展開に必要なメモリが多すぎます") from exc
    except Exception as exc:  # noqa: BLE001 — 壊れた画像の例外は形式ごとにばらばら
        raise ImageRejectedError("invalid_image", _BROKEN_DETAIL) from exc


def _child_main(argv: list[str]) -> None:
    image_format = argv[0]
    max_side, max_pixels, cpu_seconds, memory_bytes = map(int, argv[1:])
    _limit_resources(cpu_seconds, memory_bytes)
    out = sys.stdout.buffer
    try:
        image = _decode(sys.stdin.buffer.read(), image_format, max_side, max_pixels)
    except ImageRejectedError as exc:
        out.write(json.dumps({"error": exc.error, "detail": exc.detail}).encode() + b"\n")
        return
    out.write(json.dumps({"width": image.width, "height": image.height}).encode() + b"\n")
    out.write(image.tobytes())


if __name__ == "__main__":
    _child_main(sys.argv[1:])
