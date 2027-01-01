"""/embed/image・/embed/image-query のテスト。

画像の展開は本物の子プロセスで行い、モデルだけをフェイクに差し替える（CI 常時実行）。
実モデルの確認は末尾の slow（WORKER_MODEL_TESTS=1）。
"""

import array
import asyncio
import base64
import fcntl
import io
import os
import queue
import signal
import struct
import subprocess
import termios
import threading
import time
import zlib
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor

import anyio.to_thread
import httpx
import pytest
from conftest import TEST_ALLOWED_HOSTS, TEST_WORKER_TOKEN, FakeRegistry
from fastapi import HTTPException
from fastapi.testclient import TestClient
from PIL import Image, PngImagePlugin

from ingestion_worker import image_decode, image_embed, model_registry
from ingestion_worker import parse as parse_mod
from ingestion_worker.main import create_app
from ingestion_worker.model_registry import ModelRegistry, unit_vector
from ingestion_worker.schemas import EmbedImageQueryRequest, EmbedImageRequest
from ingestion_worker.settings import Settings, get_settings

VERSION = "google/embeddinggemma-2@f9972ac2:768d:70t"
RED, BLUE = (255, 0, 0), (0, 0, 255)


@pytest.fixture
def image_env(monkeypatch: pytest.MonkeyPatch):
    monkeypatch.setenv("WORKER_ROLE", "image")
    monkeypatch.setattr(image_embed, "_query_gate", image_embed.QueryGate())
    monkeypatch.setenv("WORKER_AUTH_TOKEN", TEST_WORKER_TOKEN)
    monkeypatch.setenv("SOURCE_URL_ALLOWED_HOSTS", TEST_ALLOWED_HOSTS)
    get_settings.cache_clear()
    yield monkeypatch
    get_settings.cache_clear()


@pytest.fixture
def registry():
    original = model_registry.get_registry()
    fake = FakeRegistry()
    model_registry.set_registry_for_tests(fake)
    yield fake
    model_registry.set_registry_for_tests(original)


@pytest.fixture
def image_client(image_env, registry) -> TestClient:
    return TestClient(create_app(), headers={"Authorization": f"Bearer {TEST_WORKER_TOKEN}"})


def _encode(image: Image.Image, fmt: str, **kwargs) -> bytes:
    out = io.BytesIO()
    image.save(out, format=fmt, **kwargs)
    return out.getvalue()


def _two_tone(size: tuple[int, int] = (80, 40)) -> Image.Image:
    """左半分が赤、右半分が青の画像（向きが分かる）。"""
    image = Image.new("RGB", size, RED)
    image.paste(BLUE, (size[0] // 2, 0, size[0], size[1]))
    return image


def _post(client: TestClient, data: bytes):
    body = {"tenant_id": "a-corp", "content_base64": base64.b64encode(data).decode()}
    return client.post("/embed/image", json=body)


def _error(resp) -> tuple[int, str]:
    return resp.status_code, resp.json()["detail"]["error"]


def _close(actual: tuple[int, ...], expected: tuple[int, ...]) -> bool:
    return all(abs(a - e) < 40 for a, e in zip(actual, expected, strict=True))


def _png_with_header(width: int, height: int) -> bytes:
    """縦横だけを大きく名乗る小さな PNG（展開すると巨大になる）。"""

    def chunk(kind: bytes, body: bytes) -> bytes:
        crc = struct.pack(">I", zlib.crc32(kind + body))
        return struct.pack(">I", len(body)) + kind + body + crc

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    pixels = zlib.compress(b"\0" * 1000)
    return b"\x89PNG\r\n\x1a\n" + b"".join(
        [chunk(b"IHDR", header), chunk(b"IDAT", pixels), chunk(b"IEND", b"")]
    )


# --- 役割の切り替え ---


def test_default_role_has_no_image_endpoint_and_never_loads_the_model(client: TestClient) -> None:
    assert Settings().worker_role == "document"
    assert _post(client, _encode(_two_tone(), "PNG")).status_code == 404
    query = {"tenant_id": "a", "query": "猫"}
    assert client.post("/embed/image-query", json=query).status_code == 404
    assert "image_embed" not in client.get("/healthz").json()["models"]


@pytest.mark.parametrize(
    ("role", "expected"), [("document", {"embedding", "reranker"}), ("image", {"image_embedding"})]
)
def test_warmup_loads_only_the_models_of_the_role(image_env, role: str, expected: set[str]) -> None:
    image_env.setenv("WORKER_ROLE", role)
    get_settings.cache_clear()
    loaded: set[str] = set()

    class Recording(ModelRegistry):
        def embedding(self):
            loaded.add("embedding")

        def reranker(self):
            loaded.add("reranker")

        def image_embedding(self):
            loaded.add("image_embedding")

    Recording().warmup()
    assert loaded == expected


def test_image_role_serves_only_image_endpoints(image_client: TestClient) -> None:
    body = {"tenant_id": "a", "input_type": "query", "texts": ["x"]}
    for path in ("/embed", "/rerank", "/parse", "/edit"):
        assert image_client.post(path, json=body).status_code == 404
    model = image_client.get("/healthz").json()["models"]
    assert model == {"image_embed": {"id": VERSION, "loaded": True}}


def test_image_endpoints_require_the_worker_token(image_client: TestClient) -> None:
    headers = {"Authorization": "Bearer wrong"}
    for path in ("/embed/image", "/embed/image-query"):
        assert image_client.post(path, json={}, headers=headers).status_code == 401


# --- 形式と向き ---


@pytest.mark.parametrize("fmt", ["PNG", "JPEG", "GIF", "WEBP"])
def test_supported_formats_reach_the_model_as_rgb(image_client, registry, fmt: str) -> None:
    resp = _post(image_client, _encode(_two_tone(), fmt))
    assert resp.status_code == 200, resp.text
    assert resp.json() == {
        "vector": [1.0, 0.0],
        "model_version": VERSION,
        "dimension": 2,
    }
    (image,) = registry._image_embedding.images
    assert (image.mode, image.size) == ("RGB", (80, 40))
    assert _close(image.getpixel((10, 20)), RED) and _close(image.getpixel((70, 20)), BLUE)


@pytest.mark.parametrize("orientation", range(1, 9))
def test_exif_orientation_is_applied(image_client, registry, orientation: int) -> None:
    """どの向きで保存した写真も、見たままの向き（左が赤・右が青の横長）でモデルに渡る。"""
    undo = {
        1: None,
        2: Image.Transpose.FLIP_LEFT_RIGHT,
        3: Image.Transpose.ROTATE_180,
        4: Image.Transpose.FLIP_TOP_BOTTOM,
        5: Image.Transpose.TRANSPOSE,
        6: Image.Transpose.ROTATE_90,
        7: Image.Transpose.TRANSVERSE,
        8: Image.Transpose.ROTATE_270,
    }[orientation]
    upright = _two_tone()
    upright.paste((0, 255, 0), (0, 0, 40, 20))  # 左上だけ緑（上下の反転も見分ける）
    stored = upright if undo is None else upright.transpose(undo)
    exif = Image.Exif()
    exif[0x0112] = orientation
    assert _post(image_client, _encode(stored, "JPEG", exif=exif, quality=95)).status_code == 200
    (image,) = registry._image_embedding.images
    assert image.size == (80, 40)
    assert _close(image.getpixel((10, 8)), (0, 255, 0))
    assert _close(image.getpixel((10, 32)), RED)
    assert _close(image.getpixel((70, 20)), BLUE)


def test_broken_exif_does_not_reject_the_image(image_client) -> None:
    data = _encode(_two_tone(), "JPEG", exif=b"Exif\0\0II*\0\xff\xff\xff\xff")
    assert _post(image_client, data).status_code == 200


def test_gif_uses_the_first_frame(image_client, registry) -> None:
    frames = [Image.new("RGB", (20, 20), c) for c in (RED, BLUE)]
    data = _encode(frames[0], "GIF", save_all=True, append_images=frames[1:])
    assert _post(image_client, data).status_code == 200
    assert _close(registry._image_embedding.images[0].getpixel((5, 5)), RED)


@pytest.mark.parametrize("poster", [True, False])
def test_apng_uses_the_first_frame_of_the_animation(image_client, registry, poster: bool) -> None:
    """動きに含まれない静止画（白）が付いていても、動きの 1 枚目（赤）を使う。"""
    frames = [Image.new("RGB", (20, 20), c) for c in ("white", RED, BLUE)][0 if poster else 1 :]
    data = _encode(frames[0], "PNG", save_all=True, append_images=frames[1:], default_image=poster)
    assert _post(image_client, data).status_code == 200
    assert _close(registry._image_embedding.images[0].getpixel((5, 5)), RED)


@pytest.mark.parametrize("poster", ["blue", "green"])
@pytest.mark.parametrize("blend", [PngImagePlugin.Blend.OP_OVER, PngImagePlugin.Blend.OP_SOURCE])
def test_apng_poster_does_not_show_through(image_client, registry, poster: str, blend) -> None:
    """1 枚目の透明・半透明な所は、静止画の色に左右されず、白の上に重なる。"""
    first = Image.new("RGBA", (20, 20))  # 左は透明、中央は半透明の赤、右は赤
    first.paste((*RED, 128), (7, 0, 14, 20))
    first.paste((*RED, 255), (14, 0, 20, 20))
    data = _encode(
        Image.new("RGBA", (20, 20), poster),
        *("PNG",),
        **{"save_all": True, "append_images": [first], "default_image": True, "blend": blend},
    )
    assert _post(image_client, data).status_code == 200
    image = registry._image_embedding.images[0]
    colors = [image.getpixel((x, 10)) for x in (3, 10, 17)]
    assert colors == [(255, 255, 255), (255, 127, 127), RED]


def test_apng_first_frame_smaller_than_the_canvas(image_client, registry) -> None:
    """1 枚目が一部だけを占めるときは、残りを透明（白）として扱う。壊れていれば断る。"""
    apng = bytearray(
        _encode(
            Image.new("RGB", (20, 20), BLUE),
            *("PNG",),
            **{"save_all": True, "default_image": True},
            append_images=[Image.new("RGB", (20, 20), RED)],
        )
    )
    # 1 枚目の fcTL と fdAT を、左上 (5, 5) の 10x10 の赤に差し替える。
    small = zlib.compress(b"".join(b"\0" + bytes(RED) * 10 for _ in range(10)))

    def chunk(kind: bytes, body: bytes) -> bytes:
        return (
            struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
        )

    def build(left: int) -> bytes:
        control = struct.pack(">IIIIIHHBB", 0, 10, 10, left, 5, 1, 10, 0, 1)
        start = apng.index(b"fcTL") - 4
        frame = chunk(b"fcTL", control) + chunk(b"fdAT", struct.pack(">I", 1) + small)
        return bytes(apng[:start]) + frame + chunk(b"IEND", b"")

    assert _post(image_client, build(5)).status_code == 200
    image = registry._image_embedding.images[0]
    assert image.size == (20, 20)
    assert [image.getpixel(p) for p in ((2, 2), (10, 10), (17, 17))] == [
        (255, 255, 255),
        RED,
        (255, 255, 255),
    ]
    assert _error(_post(image_client, build(15))) == (422, "invalid_image")
    assert _error(_post(image_client, build(5)[:-30])) == (422, "invalid_image")


def test_transparent_area_becomes_white(image_client, registry) -> None:
    assert _post(image_client, _encode(Image.new("RGBA", (9, 9)), "PNG")).status_code == 200
    assert registry._image_embedding.images[0].getpixel((4, 4)) == (255, 255, 255)


def test_16bit_transparent_color_becomes_white(image_client, registry) -> None:
    gray = Image.new("I;16", (9, 9), 100)
    gray.putpixel((0, 0), 101)  # 8 bit に縮めると同じ値になる隣の色は、透明にしない。
    assert _post(image_client, _encode(gray, "PNG", transparency=100)).status_code == 200
    image = registry._image_embedding.images[0]
    assert (image.getpixel((4, 4)), image.getpixel((0, 0))) == ((255, 255, 255), (0, 0, 0))


def test_16bit_gray_keeps_its_brightness(image_client, registry) -> None:
    gray = Image.new("I;16", (9, 9), 128 * 256)
    assert _post(image_client, _encode(gray, "PNG")).status_code == 200
    assert _close(registry._image_embedding.images[0].getpixel((4, 4)), (128, 128, 128))


def test_large_photo_is_shrunk_before_the_model(image_client, registry) -> None:
    assert _post(image_client, _encode(_two_tone((4000, 3000)), "JPEG")).status_code == 200
    assert registry._image_embedding.images[0].size == (2048, 1536)


# --- 信用できない入力 ---

_JPEG = _encode(_two_tone((400, 300)), "JPEG")
_PNG = _encode(_two_tone((400, 300)), "PNG")

BAD_IMAGES = {
    "0 バイト": (b"", "empty_image"),
    "HTML": (b"<html><script>alert(1)</script></html>", "unsupported_image_type"),
    "SVG": (b"<svg xmlns='http://www.w3.org/2000/svg'/>", "unsupported_image_type"),
    "PDF": (b"%PDF-1.7\n", "unsupported_image_type"),
    "TIFF": (_encode(_two_tone(), "TIFF"), "unsupported_image_type"),
    "先頭だけ PNG": (b"\x89PNG\r\n\x1a\n" + b"junk" * 50, "invalid_image"),
    "先頭だけ JPEG": (b"\xff\xd8\xff" + b"junk" * 50, "invalid_image"),
    "先頭だけ GIF": (b"GIF89a", "invalid_image"),
    "先頭だけ WebP": (b"RIFF\x10\0\0\0WEBPVP8 junkjunk", "invalid_image"),
    "途中で切れた JPEG": (_JPEG[: len(_JPEG) // 2], "invalid_image"),
    "途中で切れた PNG": (_PNG[: len(_PNG) // 2], "invalid_image"),
    "画素数が多すぎる": (_png_with_header(19_000, 19_000), "image_too_large"),
    "1 辺が長すぎる": (_png_with_header(20_001, 1), "image_too_large"),
}


@pytest.mark.parametrize("name", BAD_IMAGES)
def test_bad_image_is_a_clear_error_and_the_next_one_works(
    image_client, registry, name: str
) -> None:
    data, expected = BAD_IMAGES[name]
    assert _error(_post(image_client, data)) == (422, expected)
    assert registry._image_embedding.images == []
    assert _post(image_client, _PNG).status_code == 200


def test_too_many_bytes_are_rejected(image_client, image_env) -> None:
    image_env.setenv("MAX_IMAGE_BYTES", "100")
    get_settings.cache_clear()
    assert _error(_post(image_client, _PNG)) == (422, "source_too_large")


@pytest.mark.parametrize("path", ["/embed/image", "/embed/image-query"])
@pytest.mark.parametrize(
    ("token", "size", "status", "max_read"),
    [
        ("wrong", 8192, 401, 0),  # 認証の前に本文を読まない。
        (TEST_WORKER_TOKEN, 30 * 1024 * 1024, 413, 28 * 1024 * 1024),
    ],
)
def test_body_is_guarded_before_it_is_read(
    image_env, registry, path: str, token: str, size: int, status: int, max_read: int
) -> None:
    """Content-Length の無い分割送信でも、認証は受信の前、上限は受信の途中で効く。"""
    chunk = b"x" * 4096 if size < 10**6 else b"x" * (1024 * 1024)
    read, sent = 0, []

    async def receive() -> dict:
        nonlocal read
        read += len(chunk)
        return {"type": "http.request", "body": chunk, "more_body": read < size}

    async def send(message: dict) -> None:
        sent.append(message)

    headers = [
        (b"authorization", f"Bearer {token}".encode()),
        (b"content-type", b"application/json"),
    ]
    scope = {
        **{"type": "http", "asgi": {"version": "3.0"}, "http_version": "1.1", "method": "POST"},
        **{"scheme": "http", "path": path, "raw_path": path.encode(), "query_string": b""},
        **{"headers": headers, "client": ("test", 1), "server": ("worker", 80), "root_path": ""},
    }
    asyncio.run(create_app()(scope, receive, send))
    assert sent[0]["status"] == status
    assert read <= max_read


def test_guard_uses_the_path_without_the_prefix(image_env, registry) -> None:
    """接頭辞付きで配備しても、/healthz は認証なしで、画像の上限は画像用のまま。"""
    client = TestClient(create_app(), root_path="/worker")
    assert client.get("/worker/healthz").status_code == 200
    assert client.post("/worker/embed/image", json={}).status_code == 401
    client.headers["Authorization"] = f"Bearer {TEST_WORKER_TOKEN}"
    data = base64.b64encode(_PNG + b"\0" * 200_000).decode()
    body = {"tenant_id": "a", "content_base64": data}
    assert client.post("/worker/embed/image", json=body).status_code == 200
    query = {"tenant_id": "a", "query": "x" * 70_000}
    assert client.post("/worker/embed/image-query", json=query).status_code == 413


def _image_scope(token: str = TEST_WORKER_TOKEN) -> dict:
    headers = [
        (b"authorization", f"Bearer {token}".encode()),
        (b"content-type", b"application/json"),
    ]
    path = "/embed/image"
    return {
        **{"type": "http", "asgi": {"version": "3.0"}, "http_version": "1.1", "method": "POST"},
        **{"scheme": "http", "path": path, "raw_path": path.encode(), "query_string": b""},
        **{"headers": headers, "client": ("test", 1), "server": ("worker", 80), "root_path": ""},
    }


def test_excess_image_bodies_are_refused_unread(image_env, registry) -> None:
    """画像の本文を 2 件受け取っている間、3 件目は本文を読まずに断る。終われば受け付ける。"""

    async def scenario() -> None:
        app, go_on, waiting = create_app(), asyncio.Event(), []

        async def request(receive) -> int:
            sent = []

            async def send(message: dict) -> None:
                sent.append(message)

            await app(_image_scope(), receive, send)
            return sent[0]["status"]

        async def stuck() -> dict:
            waiting.append(1)
            await go_on.wait()
            return {"type": "http.request", "body": b"{}", "more_body": False}

        async def never() -> dict:
            raise AssertionError("本文を読んでいる")

        first = [asyncio.create_task(request(stuck)) for _ in range(2)]
        async with asyncio.timeout(20):
            while len(waiting) < 2:
                await asyncio.sleep(0.01)
        assert await request(never) == 503
        go_on.set()
        assert [await t for t in first] == [422, 422]
        assert await request(stuck) == 422

    asyncio.run(scenario())


def test_sender_that_stops_is_dropped(image_env, registry) -> None:
    image_env.setenv("IMAGE_STEP_TIMEOUT_SECONDS", "0.05")
    get_settings.cache_clear()
    sent = []

    async def receive() -> dict:
        await asyncio.Event().wait()
        raise AssertionError

    async def send(message: dict) -> None:
        sent.append(message)

    asyncio.run(create_app()(_image_scope(), receive, send))
    assert sent[0]["status"] == 408


def test_declared_length_over_the_limit_is_refused(image_client) -> None:
    body = {"tenant_id": "a", "query": "x" * 70_000}
    assert _error(image_client.post("/embed/image-query", json=body)) == (413, "request_too_large")


def test_largest_allowed_image_passes_the_guard(image_client) -> None:
    data = _PNG + b"\0" * (20 * 1024 * 1024 - len(_PNG))
    assert _post(image_client, data).status_code == 200


class _Raw(httpx.AsyncByteStream):
    async def __aiter__(self):
        yield b"this is not gzip"


SIGNED = "http://minio:9000/x?X-Amz-Signature=secret"


@pytest.mark.parametrize(
    ("reply", "expected"),
    [
        (500, 503),
        (503, 503),
        (429, 503),
        (403, 503),
        (404, 422),
        (httpx.ConnectError("x"), 503),
        ("broken", 503),
    ],
)
def test_source_outage_is_retryable_but_missing_file_is_not(
    image_client, monkeypatch, caplog, reply, expected: int
) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        if isinstance(reply, Exception):
            raise reply
        if reply == "broken":  # 名乗っている圧縮と中身が違う。
            return httpx.Response(200, headers={"Content-Encoding": "gzip"}, content=_Raw())
        return httpx.Response(reply)

    original = parse_mod._download
    transport = httpx.MockTransport(handler)
    monkeypatch.setattr(
        parse_mod, "_download", lambda url, limit: original(url, limit=limit, transport=transport)
    )
    caplog.set_level("INFO")
    resp = image_client.post("/embed/image", json={"tenant_id": "a", "source_url": SIGNED})
    assert _error(resp) == (expected, "source_fetch_failed")
    # 署名付きの URL を、応答にもログにも残さない。
    assert "secret" not in resp.text + caplog.text
    assert ("retry-after" in resp.headers) == (expected == 503)


@pytest.mark.parametrize("broken", [False, True])
def test_source_outage_keeps_the_parse_contract(client, monkeypatch, broken: bool) -> None:
    """/parse は、取得元の障害も従来どおり 422 で返す。"""

    def handler(_request: httpx.Request) -> httpx.Response:
        if broken:
            return httpx.Response(200, headers={"Content-Encoding": "gzip"}, content=_Raw())
        return httpx.Response(503)

    original = parse_mod._download
    transport = httpx.MockTransport(handler)
    monkeypatch.setattr(
        parse_mod, "_download", lambda url, limit: original(url, limit=limit, transport=transport)
    )
    body = {"tenant_id": "a", "source_url": SIGNED}
    resp = client.post("/parse", json={**body, "content_type": "text/plain", "file_name": "a.txt"})
    assert _error(resp) == (422, "source_fetch_failed")
    assert "secret" not in resp.text


def test_validation_error_does_not_echo_the_url(image_client) -> None:
    body = {"tenant_id": "a", "source_url": SIGNED, "content_base64": "AA=="}
    resp = image_client.post("/embed/image", json=body)
    assert resp.status_code == 422
    assert "どちらか一方" in resp.text and "secret" not in resp.text


def test_image_url_must_be_on_the_allow_list(image_client) -> None:
    body = {"tenant_id": "a", "source_url": "http://qdrant:6333/collections"}
    resp = image_client.post("/embed/image", json=body)
    assert _error(resp) == (422, "source_url_not_allowed")


def test_image_url_is_downloaded_with_the_image_limit(image_client, monkeypatch) -> None:
    limits: list[int] = []

    async def fake_download(_url: str, *, limit: int) -> bytes:
        limits.append(limit)
        return _PNG

    monkeypatch.setattr(parse_mod, "_download", fake_download)
    body = {"tenant_id": "a", "source_url": "http://minio:9000/x"}
    assert image_client.post("/embed/image", json=body).status_code == 200
    assert limits == [20 * 1024 * 1024]


def _many_scans_jpeg(size: tuple[int, int], repeat: int) -> bytes:
    """最後の走査を何度も繰り返したプログレッシブ JPEG（小さいのに展開の CPU だけが増える）。"""
    data = _encode(Image.new("L", size, 90), "JPEG", progressive=True)
    last_scan = data[data.rindex(b"\xff\xda") : -2]
    return data[:-2] + last_scan * repeat + data[-2:]


@pytest.mark.parametrize(
    ("override", "data", "expected"),
    [
        (
            {"IMAGE_DECODE_CPU_SECONDS": "1"},
            _many_scans_jpeg((7000, 7000), 200),
            "image_decode_timeout",
        ),
        (
            {"IMAGE_DECODE_MEMORY_BYTES": str(150 * 1024 * 1024)},
            _encode(Image.new("RGB", (7000, 7000)), "PNG"),
            "image_too_large",
        ),
    ],
    ids=["cpu", "memory"],
)
def test_decoder_limits_stop_only_that_image(
    image_client, image_env, override: dict, data: bytes, expected: str
) -> None:
    for key, value in override.items():
        image_env.setenv(key, value)
    get_settings.cache_clear()
    assert len(data) < 5 * 1024 * 1024
    assert _error(_post(image_client, data)) == (422, expected)
    assert _post(image_client, _PNG).status_code == 200


def _replace_child(monkeypatch, script: str) -> None:
    """展開の子プロセスを、別の振る舞いをする Python に差し替える。"""
    original = subprocess.Popen

    def replaced(args, **kwargs):
        return original([args[0], "-c", f"import os, signal; {script}"], **kwargs)

    monkeypatch.setattr(subprocess, "Popen", replaced)


def _wait_until(condition: Callable[[], object], what: str) -> None:
    deadline = time.monotonic() + 20
    while not condition():
        assert time.monotonic() < deadline, f"{what}にならない"
        time.sleep(0.01)


def _unread_bytes(pipe) -> int:
    size = array.array("i", [0])
    fcntl.ioctl(pipe, termios.FIONREAD, size)
    return size[0]


@pytest.mark.parametrize("state", ["silent", "full_pipe", "grandchild"])
def test_timed_out_child_is_killed_and_the_slot_returns(
    image_client, image_env, tmp_path, state: str
) -> None:
    """子が狙った状態に入ったことを確かめてから時間切れにし、後始末が終わって枠が戻ることを見る。

    - silent: 何も出力せずに止まっている
    - full_pipe: 出力が読まれないままパイプ（64 KiB）に詰まっている
    - grandchild: 孫プロセスが出力の口を握っている（子を kill しても、口は閉じない）
    """
    ready = tmp_path / "ready"
    report = f"open({str(ready)!r} + '.tmp', 'w').write(str(os.getpid()))"
    report += f"; os.rename({str(ready)!r} + '.tmp', {str(ready)!r})"
    script = {
        "silent": f"{report}; signal.pause()",
        "full_pipe": "os.write(1, b'y' * 10**6)",
        "grandchild": f"os.fork() and signal.pause(); signal.alarm(120); {report}; signal.pause()",
    }[state]
    children: list[subprocess.Popen] = []

    class Child(subprocess.Popen):
        def __init__(self, args, **kwargs) -> None:
            super().__init__([args[0], "-c", f"import os, signal; {script}"], **kwargs)
            children.append(self)

        def communicate(self, input=None, timeout=None):
            # ここから時間を計り始めるので、子の起動が遅くても状態に入る前に時間切れにならない。
            if state == "full_pipe":
                _wait_until(lambda: _unread_bytes(self.stdout) >= 65536, "パイプが一杯")
                raise subprocess.TimeoutExpired(self.args, timeout)
            _wait_until(ready.exists, "子の準備ができた状態")
            return super().communicate(input, timeout)

    image_env.setenv("IMAGE_STEP_TIMEOUT_SECONDS", "0.2")
    get_settings.cache_clear()
    replies: queue.Queue = queue.Queue()
    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(subprocess, "Popen", Child)
        request = threading.Thread(
            target=lambda: replies.put(_post(image_client, _PNG)), daemon=True
        )
        request.start()
        try:
            # 後始末が止まったときに、テストごと固まらないよう期限を切って待つ。
            reply = replies.get(timeout=40)
        except queue.Empty:
            pytest.fail("時間切れの後始末が終わらない")
        finally:
            if state == "grandchild" and ready.exists():
                os.kill(int(ready.read_text()), signal.SIGKILL)
    assert _error(reply) == (503, "image_decode_stalled")
    assert [c.returncode for c in children] == [-signal.SIGKILL]
    image_env.delenv("IMAGE_STEP_TIMEOUT_SECONDS")
    get_settings.cache_clear()
    assert _post(image_client, _PNG).status_code == 200


@pytest.mark.parametrize(
    ("script", "expected"),
    [
        ("os.kill(os.getpid(), signal.SIGKILL)", (503, "image_decoder_failed")),
        ("raise ImportError", (503, "image_decoder_failed")),
        ("os.kill(os.getpid(), signal.SIGSEGV)", (422, "invalid_image")),
    ],
)
def test_abnormal_exit_blames_the_image_only_for_crashes(
    image_client, monkeypatch, script: str, expected: tuple[int, str]
) -> None:
    _replace_child(monkeypatch, script)
    assert _error(_post(image_client, _PNG)) == expected


def test_wall_clock_timeout_is_retryable(image_client, image_env) -> None:
    image_env.setenv("IMAGE_STEP_TIMEOUT_SECONDS", "0.001")
    get_settings.cache_clear()
    resp = _post(image_client, _PNG)
    assert _error(resp) == (503, "image_decode_stalled")
    assert resp.headers["retry-after"] == "5"


def test_child_gets_neither_the_token_nor_the_parent_environment(image_env, monkeypatch) -> None:
    seen: dict = {}
    original = subprocess.Popen

    def spy(*args, **kwargs):
        seen.update(kwargs["env"])
        return original(*args, **kwargs)

    monkeypatch.setattr(subprocess, "Popen", spy)
    limits = image_decode.DecodeLimits(1000, 10**6, 5, 10**9, 30)
    image_decode.decode_image(_PNG, limits)
    assert set(seen) == {"PATH"}


def test_second_image_is_refused_while_one_is_running(image_client, registry) -> None:
    started, release = threading.Event(), threading.Event()

    class Slow:
        def encode_image(self, _image) -> list[float]:
            started.set()
            assert release.wait(20)
            return [1.0]

        def encode_text(self, _text: str) -> list[float]:
            return [1.0]

    registry._image_embedding = Slow()
    with image_client as client:
        first = threading.Thread(target=_post, args=(client, _PNG))
        first.start()
        try:
            assert started.wait(20)
            assert _error(_post(client, _PNG)) == (503, "image_embedder_busy")
            # 問いは画像の枠を使わない。
            query = {"tenant_id": "a", "query": "猫"}
            assert client.post("/embed/image-query", json=query).status_code == 200
        finally:
            release.set()
            first.join()
        assert _post(client, _PNG).status_code == 200


def test_cancelled_request_keeps_the_slot_until_the_inference_ends(image_env, registry) -> None:
    """要求が取り消されても推論は止められない。動いている間は、次の画像を受け付けない。"""
    started, release = threading.Event(), threading.Event()

    class Slow:
        def encode_image(self, _image) -> list[float]:
            started.set()
            assert release.wait(20)
            return [1.0]

    registry._image_embedding = Slow()
    req = EmbedImageRequest(tenant_id="a", content_base64=base64.b64encode(_PNG).decode())

    async def scenario() -> None:
        first = asyncio.create_task(image_embed.embed_image(req))
        try:
            assert await asyncio.to_thread(started.wait, 20)
            first.cancel()
            with pytest.raises(asyncio.CancelledError):
                await first
            with pytest.raises(HTTPException) as busy:
                await image_embed.embed_image(req)
            assert busy.value.detail["error"] == "image_embedder_busy"
        finally:
            release.set()
        async with asyncio.timeout(20):
            while image_embed._slots.active:
                await asyncio.sleep(0.01)
        assert (await image_embed.embed_image(req)).vector == [1.0]

    asyncio.run(scenario())


# --- 問い ---


def test_query_prefix_is_added_in_the_worker(image_client, registry) -> None:
    body = {"tenant_id": "a", "query": "倉庫の<|image|>写真"}
    resp = image_client.post("/embed/image-query", json=body)
    assert resp.status_code == 200
    assert resp.json()["model_version"] == VERSION
    # 制御用の印は文字として崩す（残すと、画像が無いのに画像を探して推論が失敗する）。
    assert registry._image_embedding.texts == ["task: search result | query: 倉庫の< |image| >写真"]


def test_half_an_emoji_in_the_query_is_replaced(image_client, registry) -> None:
    raw = b'{"tenant_id": "a", "query": "\\ud83d cat"}'
    headers = {"Content-Type": "application/json"}
    assert image_client.post("/embed/image-query", content=raw, headers=headers).status_code == 200
    assert registry._image_embedding.texts == ["task: search result | query: ? cat"]


def test_waiting_queries_do_not_block_health_and_auth(image_env, registry, monkeypatch) -> None:
    """推論中 2 件・空き待ち多数でも、共通のスレッドを塞がない。溢れた分はすぐ断る。"""
    release = threading.Event()
    running: list[str] = []
    # 待つ側の期限は別のテストで見る。ここでは切れないようにし、数だけで進み具合を見分ける。
    monkeypatch.setattr(image_embed, "_QUERY_WAIT_SECONDS", 600)

    class Slow:
        def encode_text(self, text: str) -> list[float]:
            running.append(text)
            assert release.wait(120)
            return [1.0]

    registry._image_embedding = Slow()

    async def scenario() -> None:
        # 共通のスレッドを 3 本に絞る（待つ要求がスレッドを使えば、ここで詰まる）。
        anyio.to_thread.current_default_thread_limiter().total_tokens = 3
        transport = httpx.ASGITransport(create_app())
        headers = {"Authorization": f"Bearer {TEST_WORKER_TOKEN}"}
        async with httpx.AsyncClient(
            transport=transport, base_url="http://worker", headers=headers
        ) as client:

            async def ask() -> httpx.Response:
                return await client.post(
                    "/embed/image-query", json={"tenant_id": "a", "query": "x"}
                )

            tasks = [asyncio.create_task(ask()) for _ in range(30)]
            try:
                # 2 件が推論、16 件が待ち、残りの 12 件はすぐ 503。
                async with asyncio.timeout(60):
                    while (len(running), image_embed._query_gate._waiting) != (2, 16) or (
                        sum(t.done() for t in tasks) != 12
                    ):
                        await asyncio.sleep(0.01)
                    assert (await client.get("/healthz")).status_code == 200
            finally:
                release.set()
            replies = [await t for t in tasks]
            assert len([r for r in replies if r.status_code == 200]) == 18
            refused = [r for r in replies if r.status_code != 200]
            assert {_error(r) for r in refused} == {(503, "image_embedder_busy")}

    asyncio.run(scenario())


def test_query_gives_up_waiting_after_a_while(image_env, registry, monkeypatch) -> None:
    monkeypatch.setattr(image_embed, "_QUERY_WAIT_SECONDS", 0.01)

    async def scenario() -> None:
        for _ in range(image_embed._MAX_CONCURRENT_QUERIES):
            await image_embed._query_gate.acquire()
        req = EmbedImageQueryRequest(tenant_id="a", query="猫")
        with pytest.raises(HTTPException) as busy:
            await image_embed.embed_image_query(req)
        assert busy.value.status_code == 503
        image_embed._query_gate.release()
        assert (await image_embed.embed_image_query(req)).vector == [0.0, 1.0]

    asyncio.run(scenario())


def test_unloadable_model_is_a_clear_retryable_error(image_client, registry, monkeypatch) -> None:
    def fail():
        raise OSError("not found")

    monkeypatch.setattr(registry, "image_embedding", fail)
    query = image_client.post("/embed/image-query", json={"tenant_id": "a", "query": "猫"})
    for resp in (query, _post(image_client, _PNG)):
        assert _error(resp) == (503, "image_model_unavailable")


@pytest.mark.parametrize("body", [{"query": "猫"}, {"tenant_id": "a", "query": ""}])
def test_query_requires_tenant_and_text(image_client, body: dict) -> None:
    assert image_client.post("/embed/image-query", json=body).status_code == 422


def test_too_long_query_is_rejected(image_client) -> None:
    body = {"tenant_id": "a", "query": "猫" * 1001}
    assert image_client.post("/embed/image-query", json=body).status_code == 422


# --- 版の名前とベクタの長さ ---


def test_version_changes_with_dimension_and_tokens() -> None:
    base = Settings().image_embed_version
    assert Settings(image_embed_dimension=256).image_embed_version != base
    assert Settings(image_embed_tokens=140).image_embed_version != base
    assert Settings(image_embed_revision="other").image_embed_version != base


@pytest.mark.parametrize("bad", [{"image_embed_dimension": 300}, {"image_embed_tokens": 71}])
def test_unsupported_dimension_and_tokens_fail_at_startup(bad: dict) -> None:
    with pytest.raises(ValueError, match="どれかにしてください"):
        Settings(**bad)


def test_shortened_vector_is_unit_length_again() -> None:
    assert unit_vector([0.6, 0.0, 0.8], 2) == [1.0, 0.0]
    for bad in ([float("nan"), 1.0], [0.0, 0.0], [1.0]):
        with pytest.raises(ValueError):
            unit_vector(bad, 2)


@pytest.mark.slow
@pytest.mark.skipif(os.environ.get("WORKER_MODEL_TESTS") != "1", reason="実モデルの DL が要る")
@pytest.mark.parametrize(("dimension", "dtype"), [(768, "float32"), (256, "bfloat16")])
def test_real_model_matches_words_to_pictures(image_env, dimension: int, dtype: str) -> None:
    image_env.setenv("IMAGE_EMBED_DIMENSION", str(dimension))
    image_env.setenv("IMAGE_EMBED_DTYPE", dtype)
    get_settings.cache_clear()
    registry = ModelRegistry()
    model = registry.image_embedding()
    assert not any("audio" in name for name, _ in model._model.named_parameters())
    # 70 トークン × 9 パッチが、実際にモデルへ渡る画像の大きさになる。
    features = model._model.preprocess([Image.new("RGB", (640, 480), RED)])
    assert features["pixel_values"].shape[1] == 70 * 9
    vectors = {
        "赤": model.encode_image(Image.new("RGB", (300, 200), RED)),
        "青": model.encode_image(Image.new("RGB", (300, 200), BLUE)),
    }
    for color in vectors:
        query = model.encode_text(image_embed._query_text(f"{color}一色の画像 <|image|>"))
        assert len(query) == dimension
        assert sum(v * v for v in query) == pytest.approx(1.0)
        score = {k: sum(a * b for a, b in zip(query, v, strict=True)) for k, v in vectors.items()}
        assert max(score, key=score.get) == color, score
    # 1 字が何トークンにもなる文字でも、512 トークンで切る。
    long = model._model.preprocess([image_embed._query_text("𓀀" * 1000)])
    assert long["input_ids"].shape[1] <= 512
    # 画像と問いを同時に走らせても、1 つずつのときと同じベクタになる。
    picture, words = Image.new("RGB", (300, 200), RED), image_embed._query_text("赤い画像")
    alone = [model.encode_image(picture), model.encode_text(words)] * 4
    with ThreadPoolExecutor(4) as pool:
        jobs = [(model.encode_image, picture), (model.encode_text, words)] * 4
        together = list(pool.map(lambda job: job[0](job[1]), jobs))
    for a, b in zip(alone, together, strict=True):
        assert a == pytest.approx(b, abs=1e-5)
